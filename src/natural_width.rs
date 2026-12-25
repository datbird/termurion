//! Complex-script words drawn at their natural width (iTerm2's `naturalWidthComplexScripts`:
//! `ColumnGeometry`, `NaturalWidthLayout`, `ComplexShapingDetector`).
//!
//! A Devanagari glyph can be two thirds of a cell to more than one and a half cells wide, so
//! drawing each cluster at the start of its own cell leaves gaps in a word's headline and makes
//! narrow letters collide. With the setting on, each complex-script word is drawn as the shaper
//! lays it out, starting at the word's first cell, and the row carries a table of column edges
//! (`ColumnGeometry`) that the backgrounds, the selection, the cursor and the mouse all go
//! through. Every other column stays one cell wide, and a word that cannot be laid out this way
//! stays on the grid.
//!
//! The renderer shapes the words (`render::Renderer::resolve_natural`) into a table shared with
//! the scene (`Words`): a word the table does not have yet is queued and drawn on the grid until
//! the next frame.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// The Advanced setting's key (iTerm2's `naturalWidthComplexScripts`, off by default).
pub const KEY: &str = "NaturalWidthComplexScripts";

/// The first code point whose script shapes across cells: everything below it (ASCII, Latin,
/// Greek, Cyrillic, Hebrew, Arabic) is ruled out with one comparison.
const FIRST: char = '\u{900}';

/// Within this distance a word fits its cells.
const TOLERANCE: f32 = 0.01;

/// A cursor is never narrower than this fraction of the cells it covers.
const MIN_CURSOR_FRACTION: f32 = 0.5;

/// The most words the table keeps, and the most bytes their keys and groups take, before it
/// starts over (a key can be a row-long word).
const MAX_WORDS: usize = 8192;
const MAX_WORD_BYTES: usize = 1 << 20;

/// The most panes whose last drawn layouts are kept before the list starts over.
const MAX_DRAWN: usize = 256;

fn in_table(table: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    let i = table.partition_point(|&(_, hi)| hi < c);
    table.get(i).is_some_and(|&(lo, _)| lo <= c)
}

/// A character of a script whose shaping joins letters in different cells (iTerm2's
/// `iTermCodePointNeedsCrossCellShaping`: scripts with a virama or an invisible stacker, or whose
/// letters join cursively, minus the right-to-left ones the bidi path shapes).
pub fn needs_cross_cell_shaping(c: char) -> bool {
    c >= FIRST && in_table(CROSS_CELL, c)
}

/// A spacing combining mark (General Category Mc): it takes a cell of its own but is drawn with
/// the base before it.
pub fn is_spacing_mark(c: char) -> bool {
    c >= FIRST && in_table(SPACING_MARKS, c)
}

/// Where each column of one row is drawn, for a row whose columns are not all one cell wide.
/// Applied after bidi reordering (a natural-width row has no reordering): it maps a visual
/// column to an x position measured from the row's first column.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnGeometry {
    /// The left edge of each column, then the right edge of the last: width + 1 edges.
    edges: Vec<f32>,
    cell: f32,
}

impl ColumnGeometry {
    /// None unless the edges start at 0, end at the grid's right edge and never decrease: a row
    /// that would get anything else is drawn the ordinary way.
    pub fn new(mut edges: Vec<f32>, cell: f32) -> Option<ColumnGeometry> {
        if edges.len() < 2 || !(cell > 0.0) {
            return None;
        }
        let end = (edges.len() - 1) as f32 * cell;
        if edges[0] != 0.0 || (edges[edges.len() - 1] - end).abs() >= 0.001 || edges.iter().any(|e| !e.is_finite()) {
            return None;
        }
        // Exactly the grid's right edge, so columns past the table continue on the grid.
        let last = edges.len() - 1;
        edges[last] = end;
        if edges.windows(2).any(|w| w[1] < w[0]) {
            return None;
        }
        Some(ColumnGeometry { edges, cell })
    }

    /// The columns the table covers.
    pub fn width(&self) -> usize {
        self.edges.len() - 1
    }

    /// A column's left edge. Columns past either end continue at one cell each.
    pub fn x(&self, col: usize) -> f32 {
        let last = self.edges.len() - 1;
        if col > last {
            return self.edges[last] + (col - last) as f32 * self.cell;
        }
        self.edges[col]
    }

    /// The width of `count` columns from `col`.
    pub fn span(&self, col: usize, count: usize) -> f32 {
        self.x(col + count) - self.x(col)
    }

    /// The column drawn at `x` (from the row's left edge), and where in it as a fraction of its
    /// width (0 to 1). Outside the table every column is one cell wide; a zero-width column is
    /// never the answer inside it.
    pub fn hit(&self, x: f32) -> (usize, f32) {
        let last = self.edges.len() - 1;
        if !x.is_finite() || x < 0.0 {
            return (0, 0.0);
        }
        if x >= self.edges[last] {
            let past = (x - self.edges[last]) / self.cell;
            return (last + past as usize, past.fract());
        }
        // The last column whose left edge is at or before x.
        let col = self.edges[..last].partition_point(|&e| e <= x).saturating_sub(1);
        let w = self.edges[col + 1] - self.edges[col];
        (col, if w > 0.0 { (x - self.edges[col]) / w } else { 0.0 })
    }
}

/// One cell of a row as the layout reads it, in display order.
#[derive(Clone, Copy, Debug)]
pub struct NCell<'a> {
    pub text: &'a str,
    /// A space (or an empty cell): a word wider than its cells may take its room.
    pub blank: bool,
    /// Drawn in the profile's own fonts on one cell: not wide, not a Special Font Config entry's,
    /// not a picture.
    pub plain: bool,
    pub bold: bool,
    pub italic: bool,
    /// The ligature level the cell's text is shaped at.
    pub level: u8,
}

impl NCell<'_> {
    fn first(&self) -> Option<char> {
        self.text.chars().next()
    }

    /// The cell holds a character from a script whose shaping spans cells (its first code point,
    /// the base letter, decides).
    fn needs_shaping(&self) -> bool {
        self.plain && self.first().is_some_and(needs_cross_cell_shaping)
    }

    fn spacing_mark(&self) -> bool {
        self.plain && self.first().is_some_and(is_spacing_mark)
    }
}

/// Whether a cell whose text starts with `c` needs shaping across cells, upstream's row trigger
/// (`ComplexShapingDetector.cellNeedsShaping`): one comparison rules out everything below
/// U+0900, and only the rest is looked up, so CJK and emoji rows do no layout work.
pub fn may_start_word(c: char) -> bool {
    needs_cross_cell_shaping(c)
}

/// Whether any cell of the row needs shaping across cells.
pub fn may_need_layout(cells: &[NCell]) -> bool {
    cells.iter().any(|c| c.first().is_some_and(may_start_word))
}

/// The complex-script words of a row: each starts at a cell needing shaping and goes on while
/// each cell must be shaped with the one before it (both need shaping, or it is a spacing mark).
/// A space, punctuation or another script ends a word.
pub fn word_ranges(cells: &[NCell]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cells.len() {
        if !cells[i].needs_shaping() {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut before = true;
        while j < cells.len() {
            let needs = cells[j].needs_shaping();
            if !(cells[j].spacing_mark() || (needs && before)) {
                break;
            }
            before = needs;
            j += 1;
        }
        out.push(i..j);
        i = j;
    }
    out
}

/// What shapes a word: the face, its text, how the text splits into cells (byte lengths) and its
/// font attributes. Colors are not part of it: a word draws the same in any color.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WordKey {
    pub face: u16,
    pub text: String,
    pub cuts: Vec<u16>,
    pub bold: bool,
    pub italic: bool,
    pub level: u8,
}

/// One glyph group of a shaped word: the cell it is anchored at (its lowest character's), its
/// left edge (the leftmost glyph with an advance) and its right extent, in pixels from the
/// word's origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Group {
    pub cell: usize,
    pub baseline: f32,
    pub extent: f32,
}

/// The glyph groups of a shaped word from its glyphs: (byte offset of the glyph's cluster, x,
/// advance). Glyphs whose cluster starts in the same cell are one group. None when a glyph lies
/// outside the text.
pub fn groups_of(glyphs: impl IntoIterator<Item = (usize, f32, f32)>, cuts: &[u16]) -> Option<Vec<Group>> {
    let mut starts = Vec::with_capacity(cuts.len());
    let mut at = 0usize;
    for &c in cuts {
        starts.push(at);
        at += usize::from(c);
    }
    let mut groups: Vec<Group> = Vec::new();
    // Per cell: the leftmost x of a glyph with an advance, else of any glyph, and the extent.
    let mut acc: HashMap<usize, (Option<f32>, f32, f32)> = HashMap::new();
    for (start, x, w) in glyphs {
        if start >= at {
            return None;
        }
        let cell = starts.partition_point(|&s| s <= start) - 1;
        let e = acc.entry(cell).or_insert((None, f32::INFINITY, f32::NEG_INFINITY));
        if w > 0.0 {
            e.0 = Some(e.0.map_or(x, |b: f32| b.min(x)));
        }
        e.1 = e.1.min(x);
        e.2 = e.2.max(x + w);
    }
    for (cell, (adv, any, extent)) in acc {
        groups.push(Group { cell, baseline: adv.unwrap_or(any), extent });
    }
    groups.sort_by_key(|g| g.cell);
    Some(groups)
}

/// The shaped-word table one renderer shares with the scenes it draws.
#[derive(Default)]
pub struct Words {
    map: RwLock<HashMap<WordKey, Option<Arc<Vec<Group>>>>>,
    /// The bytes `map`'s keys and groups take.
    bytes: AtomicU64,
    misses: Mutex<HashSet<WordKey>>,
    /// Counts every change to `map`, so rows built before a word was shaped are built again.
    epoch: AtomicU64,
    /// Each pane's row layouts as last drawn, by its text origin and cell width: the mouse reads
    /// these, so it can never disagree with the screen.
    drawn: Mutex<HashMap<DrawnKey, Arc<Vec<Option<Arc<RowLayout>>>>>>,
}

/// A pane as `drawn` knows it: its text origin and cell width (bits).
type DrawnKey = (u32, u32, u32);

fn drawn_key(origin: (f32, f32), cell: f32) -> DrawnKey {
    (origin.0.to_bits(), origin.1.to_bits(), cell.to_bits())
}

/// What one table entry costs, roughly.
fn entry_bytes(key: &WordKey, groups: &Option<Vec<Group>>) -> u64 {
    let groups = groups.as_ref().map_or(0, |g| g.len() * std::mem::size_of::<Group>());
    (std::mem::size_of::<WordKey>() + key.text.len() + key.cuts.len() * 2 + groups) as u64
}

/// What the table knows of a word.
pub enum Lookup {
    Shaped(Arc<Vec<Group>>),
    /// It was shaped and cannot be laid out (a right-to-left glyph, nothing drawn).
    Unshapable,
    Unknown,
}

impl Words {
    pub fn get(&self, key: &WordKey) -> Lookup {
        match self.map.read().ok().and_then(|m| m.get(key).cloned()) {
            Some(Some(g)) => Lookup::Shaped(g),
            Some(None) => Lookup::Unshapable,
            None => Lookup::Unknown,
        }
    }

    /// Asks the renderer to shape `key` before the next frame.
    pub fn queue(&self, key: WordKey) {
        if let Ok(mut m) = self.misses.lock() {
            m.insert(key);
        }
    }

    pub fn take_misses(&self) -> Vec<WordKey> {
        self.misses.lock().map(|mut m| m.drain().collect()).unwrap_or_default()
    }

    pub fn insert(&self, key: WordKey, groups: Option<Vec<Group>>) {
        let cost = entry_bytes(&key, &groups);
        if let Ok(mut m) = self.map.write() {
            if m.len() >= MAX_WORDS || self.bytes.load(Ordering::Relaxed) + cost > MAX_WORD_BYTES as u64 {
                m.clear();
                self.bytes.store(0, Ordering::Relaxed);
            }
            if m.insert(key, groups.map(Arc::new)).is_none() {
                self.bytes.fetch_add(cost, Ordering::Relaxed);
            }
        }
        self.epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// The bytes the table's words take now.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Records the row layouts a pane at `origin` was just drawn with (by viewport row). A pane
    /// with none on screen leaves no entry.
    pub fn record_drawn(&self, origin: (f32, f32), cell: f32, rows: Vec<Option<Arc<RowLayout>>>) {
        let key = drawn_key(origin, cell);
        let any = rows.iter().any(Option::is_some);
        if let Ok(mut m) = self.drawn.lock() {
            if !any {
                m.remove(&key);
                return;
            }
            if m.len() >= MAX_DRAWN && !m.contains_key(&key) {
                m.clear();
            }
            m.insert(key, Arc::new(rows));
        }
    }

    /// The layout viewport row `row` of the pane at `origin` was last drawn with; None when it
    /// was drawn on the grid.
    pub fn drawn(&self, origin: (f32, f32), cell: f32, row: usize) -> Option<Arc<RowLayout>> {
        let rows = self.drawn.lock().ok()?.get(&drawn_key(origin, cell)).cloned()?;
        rows.get(row).cloned().flatten()
    }

    /// Forgets every word (the fonts changed).
    pub fn clear(&self) {
        if let Ok(mut m) = self.map.write() {
            m.clear();
        }
        self.bytes.store(0, Ordering::Relaxed);
        if let Ok(mut m) = self.misses.lock() {
            m.clear();
        }
        if let Ok(mut m) = self.drawn.lock() {
            m.clear();
        }
        self.epoch.fetch_add(1, Ordering::Relaxed);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    pub fn len(&self) -> usize {
        self.map.read().map_or(0, |m| m.len())
    }
}

/// The table as the scene's draw settings carry it. Equal while it is the same table; its text
/// says how often the table changed, so a row built before a word was shaped is built again.
#[derive(Clone)]
pub struct Natural(pub Arc<Words>);

impl PartialEq for Natural {
    fn eq(&self, other: &Natural) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Natural {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Natural({})", self.0.epoch())
    }
}

/// One word of a row laid out at natural width: its cells, what it is shaped by, and the x of
/// its first glyph group, which draws at the word's first cell.
#[derive(Clone, Debug, PartialEq)]
pub struct Laid {
    pub cells: Range<usize>,
    pub key: WordKey,
    pub first: f32,
}

/// A row laid out at natural width: its column edges, its words and which columns are blank.
#[derive(Clone, Debug, PartialEq)]
pub struct RowLayout {
    pub geometry: ColumnGeometry,
    pub words: Vec<Laid>,
    pub blank: Vec<bool>,
}

impl RowLayout {
    /// The word starting at `col`.
    pub fn word_at(&self, col: usize) -> Option<&Laid> {
        self.words.iter().find(|w| w.cells.start == col)
    }

    /// The left and right edges of a cursor on `count` columns from `col` (iTerm2's
    /// `cursorEdges`): what is drawn in its columns, but on blank columns a word took room
    /// from, as wide as its cells up to the next column that is not blank, and never narrower
    /// than half its cells.
    pub fn cursor_edges(&self, col: usize, count: usize) -> (f32, f32) {
        let g = &self.geometry;
        let end = col + count;
        let (mut left, mut right) = (g.x(col), g.x(end));
        let full = count as f32 * g.cell;
        let blank = |i: usize| self.blank.get(i).copied().unwrap_or(true);
        if right - left < full && (col..end).all(blank) {
            let mut next = end;
            while next < self.blank.len() && blank(next) {
                next += 1;
            }
            right = right.max((left + full).min(g.x(next)));
        }
        let minimum = full * MIN_CURSOR_FRACTION;
        if right - left < minimum {
            left = right - minimum;
            if left < 0.0 {
                left = 0.0;
                right = minimum;
            }
        }
        (left, right)
    }
}

/// The column of a laid-out row drawn at `x` (from the pane's text origin), clamped to the
/// row's `cols`, and where in it (0 to 1; past the right edge it is the last column's right
/// half, as on the grid). This is how every pointer cell is found on a natural-width row.
pub fn pointer(layout: &RowLayout, x: f32, cols: usize) -> (usize, f32) {
    let (col, frac) = layout.geometry.hit(x);
    if cols == 0 {
        return (0, 0.0);
    }
    if col >= cols {
        return (cols - 1, 1.0);
    }
    (col, frac)
}

/// The key a word of `cells` is shaped by, or None when its cells differ in font attributes
/// (each part would be shaped apart, so it stays on the grid).
pub fn word_key(cells: &[NCell], face: u16) -> Option<WordKey> {
    let first = cells.first()?;
    if cells.iter().any(|c| c.bold != first.bold || c.italic != first.italic || c.level != first.level) {
        return None;
    }
    let mut cuts = Vec::with_capacity(cells.len());
    for c in cells {
        cuts.push(u16::try_from(c.text.len()).ok()?);
    }
    Some(WordKey { face, text: cells.iter().map(|c| c.text).collect(), cuts, bold: first.bold, italic: first.italic, level: first.level })
}

/// The row's natural-width layout, or None when no word on it changes. Words the table has
/// not shaped yet are queued when `queue` is set, and stay on the grid until it has.
pub fn row_layout(cells: &[NCell], cell: f32, face: u16, words: &Words, queue: bool) -> Option<RowLayout> {
    if !(cell > 0.0) || !may_need_layout(cells) {
        return None;
    }
    let ranges = word_ranges(cells);
    if ranges.is_empty() {
        return None;
    }
    let mut edges: Vec<f32> = (0..=cells.len()).map(|c| c as f32 * cell).collect();
    let mut laid = Vec::new();
    for word in ranges {
        let Some(key) = word_key(&cells[word.clone()], face) else { continue };
        let groups = match words.get(&key) {
            Lookup::Shaped(g) => g,
            Lookup::Unshapable => continue,
            Lookup::Unknown => {
                if queue {
                    words.queue(key);
                }
                continue;
            }
        };
        if let Some(first) = lay_out(&word, cells, cell, &groups, &mut edges) {
            laid.push(Laid { cells: word, key, first });
        }
    }
    if laid.is_empty() {
        return None;
    }
    let geometry = ColumnGeometry::new(edges, cell)?;
    Some(RowLayout { geometry, words: laid, blank: cells.iter().map(|c| c.blank).collect() })
}

/// Sets the edges of the word's columns, and of any blank columns after it that it needs, from
/// its glyph groups (cells relative to the word). Returns the first group's x, or None, leaving
/// the edges alone, when the word cannot be laid out.
fn lay_out(word: &Range<usize>, cells: &[NCell], cell: f32, groups: &[Group], edges: &mut [f32]) -> Option<f32> {
    let (start, end) = (word.start, word.end);
    let groups: Vec<&Group> = groups.iter().filter(|g| g.cell < end - start).collect();
    let first = groups.first().filter(|g| g.cell == 0)?;
    let offsets: Vec<f32> = groups.iter().map(|g| g.baseline - first.baseline).collect();
    let natural = groups.iter().map(|g| g.extent).fold(f32::NEG_INFINITY, f32::max) - first.baseline;
    if offsets.windows(2).any(|w| w[1] <= w[0]) || !(natural > 0.0) {
        return None;
    }
    // A word wider than its cells takes blank cells after it.
    let mut used = end - start;
    while natural > used as f32 * cell + TOLERANCE && start + used < cells.len() && cells[start + used].blank {
        used += 1;
    }
    if natural > used as f32 * cell + TOLERANCE {
        return None;
    }
    let origin = start as f32 * cell;
    let word_end = natural.min(used as f32 * cell);
    for (i, g) in groups.iter().enumerate() {
        // The columns from this group's cell to the next group's share its width evenly: the
        // cells of a conjunct, or a pre-base vowel sign's cell, which the shaper draws as one.
        let from = start + g.cell;
        let to = groups.get(i + 1).map_or(end, |n| start + n.cell);
        let (left, right) = (offsets[i], offsets.get(i + 1).copied().unwrap_or(word_end));
        let count = to - from;
        for j in 0..count {
            edges[from + j] = origin + left + (right - left) * j as f32 / count as f32;
        }
    }
    if used > end - start {
        // Borrowed blank cells share whatever room is left after the word.
        let borrowed = used - (end - start);
        let (l, r) = (origin + word_end, (start + used) as f32 * cell);
        for j in 0..borrowed {
            edges[end + j] = l + (r - l) * j as f32 / borrowed as f32;
        }
    }
    // Otherwise edges[end] stays at the cell boundary: the spare room is the last column's.
    Some(first.baseline)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(texts: &[&'static str]) -> Vec<NCell<'static>> {
        texts.iter().map(|t| NCell { text: t, blank: *t == " ", plain: true, bold: false, italic: false, level: 0 }).collect()
    }

    #[test]
    fn the_tables_follow_iterm2() {
        assert!(needs_cross_cell_shaping('\u{915}') && needs_cross_cell_shaping('\u{93e}'));
        assert!(!needs_cross_cell_shaping('a') && !needs_cross_cell_shaping('\u{5d0}') && !needs_cross_cell_shaping('\u{4e00}'));
        assert!(is_spacing_mark('\u{93e}') && is_spacing_mark('\u{93f}') && !is_spacing_mark('\u{94d}') && !is_spacing_mark('\u{915}'));
        assert!(CROSS_CELL.windows(2).all(|w| w[0].1 < w[1].0) && SPACING_MARKS.windows(2).all(|w| w[0].1 < w[1].0));
        // Upstream's row trigger: CJK, emoji, Hebrew and Arabic rows do no layout work.
        for c in ['\u{4e00}', '\u{1f600}', '\u{5d0}', '\u{627}', '\u{3042}'] {
            assert!(!may_start_word(c), "{c:?}");
        }
        assert!(may_start_word('\u{915}') && may_start_word('\u{1780}'));
    }

    #[test]
    fn the_word_table_is_capped_in_bytes() {
        let words = Words::default();
        let long = "\u{915}".repeat(2000);
        for i in 0..2000u16 {
            let key = WordKey { face: i, text: long.clone(), cuts: vec![3; 2000], bold: false, italic: false, level: 0 };
            words.insert(key, Some(vec![Group { cell: 0, baseline: 0.0, extent: 1.0 }]));
            assert!(words.bytes() <= MAX_WORD_BYTES as u64, "{} bytes after {i}", words.bytes());
        }
        assert!(words.len() < 2000, "old words were dropped");
    }

    #[test]
    fn the_mouse_reads_the_last_drawn_layouts() {
        let row = cells(&["\u{915}", "\u{93e}"]);
        let words = Words::default();
        words.insert(word_key(&row, 0).unwrap(), Some(vec![Group { cell: 0, baseline: 0.0, extent: 15.0 }]));
        let l = Arc::new(row_layout(&row, 10.0, 0, &words, false).unwrap());
        words.record_drawn((5.0, 7.0), 10.0, vec![None, Some(l.clone())]);
        assert_eq!(words.drawn((5.0, 7.0), 10.0, 1).as_deref(), Some(&*l));
        assert!(words.drawn((5.0, 7.0), 10.0, 0).is_none() && words.drawn((5.0, 7.0), 11.0, 1).is_none() && words.drawn((0.0, 7.0), 10.0, 1).is_none());
        // Drawn again with nothing laid out, the pane is on the grid for the mouse too.
        words.record_drawn((5.0, 7.0), 10.0, vec![None, None]);
        assert!(words.drawn((5.0, 7.0), 10.0, 1).is_none());
        // Past the right edge: the last column's right half.
        assert_eq!(pointer(&l, 25.0, 2), (1, 1.0));
    }

    #[test]
    fn geometry_rejects_what_iterm2_rejects() {
        assert!(ColumnGeometry::new(vec![0.0, 10.0, 20.0], 10.0).is_some());
        assert!(ColumnGeometry::new(vec![1.0, 10.0, 20.0], 10.0).is_none(), "must start at 0");
        assert!(ColumnGeometry::new(vec![0.0, 10.0, 21.0], 10.0).is_none(), "must end on the grid");
        assert!(ColumnGeometry::new(vec![0.0, 15.0, 12.0, 30.0], 10.0).is_none(), "must not decrease");
        assert!(ColumnGeometry::new(vec![0.0, 10.0], 0.0).is_none());
        let g = ColumnGeometry::new(vec![0.0, 6.0, 6.0, 30.0], 10.0).unwrap();
        assert_eq!((g.x(0), g.x(3), g.x(5)), (0.0, 30.0, 50.0));
        assert_eq!(g.hit(5.0).0, 0);
        assert_eq!(g.hit(6.0).0, 2, "a zero-width column is skipped");
        assert_eq!(g.hit(35.0).0, 3);
        assert_eq!(g.hit(-3.0).0, 0);
    }

    #[test]
    fn words_follow_the_detector() {
        // क् य ा (क्या), a space, कि न ो would be cells; ASCII is never a word.
        let row = cells(&["\u{915}\u{94d}", "\u{92f}", "\u{93e}", " ", "a", "\u{915}", "\u{93f}"]);
        assert_eq!(word_ranges(&row), vec![0..3, 5..7]);
        // A spacing mark after a base outside the scripts still goes with it.
        let row = cells(&["\u{a0}", "\u{93e}"]);
        assert_eq!(word_ranges(&row), vec![1..2]);
    }

    #[test]
    fn a_word_borrows_blank_cells_and_leaves_the_rest_on_the_grid() {
        let row = cells(&["\u{915}", "\u{93f}", "\u{928}", " ", " ", "a"]);
        let words = Words::default();
        let key = word_key(&row[0..3], 0).unwrap();
        // One group for कि (cells 0 and 1), one for न; 35 px for three 10 px cells.
        words.insert(key, Some(vec![Group { cell: 0, baseline: 0.0, extent: 18.0 }, Group { cell: 2, baseline: 18.0, extent: 35.0 }]));
        let l = row_layout(&row, 10.0, 0, &words, true).unwrap();
        let e: Vec<f32> = (0..=6).map(|c| l.geometry.x(c)).collect();
        assert_eq!(e, vec![0.0, 9.0, 18.0, 35.0, 40.0, 50.0, 60.0]);
        // A cursor on the borrowed blank is a cell wide, up to the next letter.
        assert_eq!(l.cursor_edges(3, 1), (35.0, 45.0));
    }

    #[test]
    fn an_unknown_word_is_queued_and_stays_on_the_grid() {
        let row = cells(&["\u{915}", "\u{93e}"]);
        let words = Words::default();
        assert!(row_layout(&row, 10.0, 0, &words, true).is_none());
        assert_eq!(words.take_misses().len(), 1);
        assert!(row_layout(&row, 10.0, 0, &words, false).is_none());
        assert!(words.take_misses().is_empty(), "a hit test does not queue");
    }
}

// iTerm2's generated tables (`iTermCharacterSets.m`, Unicode 17.0.0), merged into ranges.
const CROSS_CELL: &[(u32, u32)] = &[
    (0x900, 0x950), (0x955, 0x963), (0x966, 0x983), (0x985, 0x98C), (0x98F, 0x990), (0x993, 0x9A8), (0x9AA, 0x9B0), (0x9B2, 0x9B2),
    (0x9B6, 0x9B9), (0x9BC, 0x9C4), (0x9C7, 0x9C8), (0x9CB, 0x9CE), (0x9D7, 0x9D7), (0x9DC, 0x9DD), (0x9DF, 0x9E3), (0x9E6, 0x9FE),
    (0xA01, 0xA03), (0xA05, 0xA0A), (0xA0F, 0xA10), (0xA13, 0xA28), (0xA2A, 0xA30), (0xA32, 0xA33), (0xA35, 0xA36), (0xA38, 0xA39),
    (0xA3C, 0xA3C), (0xA3E, 0xA42), (0xA47, 0xA48), (0xA4B, 0xA4D), (0xA51, 0xA51), (0xA59, 0xA5C), (0xA5E, 0xA5E), (0xA66, 0xA76),
    (0xA81, 0xA83), (0xA85, 0xA8D), (0xA8F, 0xA91), (0xA93, 0xAA8), (0xAAA, 0xAB0), (0xAB2, 0xAB3), (0xAB5, 0xAB9), (0xABC, 0xAC5),
    (0xAC7, 0xAC9), (0xACB, 0xACD), (0xAD0, 0xAD0), (0xAE0, 0xAE3), (0xAE6, 0xAF1), (0xAF9, 0xAFF), (0xB01, 0xB03), (0xB05, 0xB0C),
    (0xB0F, 0xB10), (0xB13, 0xB28), (0xB2A, 0xB30), (0xB32, 0xB33), (0xB35, 0xB39), (0xB3C, 0xB44), (0xB47, 0xB48), (0xB4B, 0xB4D),
    (0xB55, 0xB57), (0xB5C, 0xB5D), (0xB5F, 0xB63), (0xB66, 0xB77), (0xB82, 0xB83), (0xB85, 0xB8A), (0xB8E, 0xB90), (0xB92, 0xB95),
    (0xB99, 0xB9A), (0xB9C, 0xB9C), (0xB9E, 0xB9F), (0xBA3, 0xBA4), (0xBA8, 0xBAA), (0xBAE, 0xBB9), (0xBBE, 0xBC2), (0xBC6, 0xBC8),
    (0xBCA, 0xBCD), (0xBD0, 0xBD0), (0xBD7, 0xBD7), (0xBE6, 0xBFA), (0xC00, 0xC0C), (0xC0E, 0xC10), (0xC12, 0xC28), (0xC2A, 0xC39),
    (0xC3C, 0xC44), (0xC46, 0xC48), (0xC4A, 0xC4D), (0xC55, 0xC56), (0xC58, 0xC5A), (0xC5C, 0xC5D), (0xC60, 0xC63), (0xC66, 0xC6F),
    (0xC77, 0xC8C), (0xC8E, 0xC90), (0xC92, 0xCA8), (0xCAA, 0xCB3), (0xCB5, 0xCB9), (0xCBC, 0xCC4), (0xCC6, 0xCC8), (0xCCA, 0xCCD),
    (0xCD5, 0xCD6), (0xCDC, 0xCDE), (0xCE0, 0xCE3), (0xCE6, 0xCEF), (0xCF1, 0xCF3), (0xD00, 0xD0C), (0xD0E, 0xD10), (0xD12, 0xD44),
    (0xD46, 0xD48), (0xD4A, 0xD4F), (0xD54, 0xD63), (0xD66, 0xD7F), (0xD81, 0xD83), (0xD85, 0xD96), (0xD9A, 0xDB1), (0xDB3, 0xDBB),
    (0xDBD, 0xDBD), (0xDC0, 0xDC6), (0xDCA, 0xDCA), (0xDCF, 0xDD4), (0xDD6, 0xDD6), (0xDD8, 0xDDF), (0xDE6, 0xDEF), (0xDF2, 0xDF4),
    (0x1000, 0x109F), (0x1780, 0x17DD), (0x17E0, 0x17E9), (0x17F0, 0x17F9), (0x1800, 0x1801), (0x1804, 0x1804), (0x1806, 0x1819), (0x1820, 0x1878),
    (0x1880, 0x18AA), (0x19E0, 0x19FF), (0x1A20, 0x1A5E), (0x1A60, 0x1A7C), (0x1A7F, 0x1A89), (0x1A90, 0x1A99), (0x1AA0, 0x1AAD), (0x1B00, 0x1B4C),
    (0x1B4E, 0x1BBF), (0x1CC0, 0x1CC7), (0xA800, 0xA82C), (0xA840, 0xA877), (0xA880, 0xA8C5), (0xA8CE, 0xA8D9), (0xA8E0, 0xA8FF), (0xA980, 0xA9CD),
    (0xA9D0, 0xA9D9), (0xA9DE, 0xA9FE), (0xAA60, 0xAA7F), (0xAAE0, 0xAAF6), (0xABC0, 0xABED), (0xABF0, 0xABF9), (0x11000, 0x1104D), (0x11052, 0x11075),
    (0x1107F, 0x110C2), (0x110CD, 0x110CD), (0x11100, 0x11134), (0x11136, 0x11147), (0x11180, 0x111DF), (0x111E1, 0x111F4), (0x11200, 0x11211), (0x11213, 0x11241),
    (0x11300, 0x11303), (0x11305, 0x1130C), (0x1130F, 0x11310), (0x11313, 0x11328), (0x1132A, 0x11330), (0x11332, 0x11333), (0x11335, 0x11339), (0x1133C, 0x11344),
    (0x11347, 0x11348), (0x1134B, 0x1134D), (0x11350, 0x11350), (0x11357, 0x11357), (0x1135D, 0x11363), (0x11366, 0x1136C), (0x11370, 0x11374), (0x11380, 0x11389),
    (0x1138B, 0x1138B), (0x1138E, 0x1138E), (0x11390, 0x113B5), (0x113B7, 0x113C0), (0x113C2, 0x113C2), (0x113C5, 0x113C5), (0x113C7, 0x113CA), (0x113CC, 0x113D5),
    (0x113D7, 0x113D8), (0x113E1, 0x113E2), (0x11400, 0x1145B), (0x1145D, 0x11461), (0x11480, 0x114C7), (0x114D0, 0x114D9), (0x11580, 0x115B5), (0x115B8, 0x115DD),
    (0x11600, 0x11644), (0x11650, 0x11659), (0x11660, 0x1166C), (0x11680, 0x116B9), (0x116C0, 0x116C9), (0x116D0, 0x116E3), (0x11800, 0x1183B), (0x11900, 0x11906),
    (0x11909, 0x11909), (0x1190C, 0x11913), (0x11915, 0x11916), (0x11918, 0x11935), (0x11937, 0x11938), (0x1193B, 0x11946), (0x11950, 0x11959), (0x119A0, 0x119A7),
    (0x119AA, 0x119D7), (0x119DA, 0x119E4), (0x11A00, 0x11A47), (0x11A50, 0x11AA2), (0x11B00, 0x11B09), (0x11B60, 0x11B67), (0x11C00, 0x11C08), (0x11C0A, 0x11C36),
    (0x11C38, 0x11C45), (0x11C50, 0x11C6C), (0x11D00, 0x11D06), (0x11D08, 0x11D09), (0x11D0B, 0x11D36), (0x11D3A, 0x11D3A), (0x11D3C, 0x11D3D), (0x11D3F, 0x11D47),
    (0x11D50, 0x11D59), (0x11D60, 0x11D65), (0x11D67, 0x11D68), (0x11D6A, 0x11D8E), (0x11D90, 0x11D91), (0x11D93, 0x11D98), (0x11DA0, 0x11DA9), (0x11F00, 0x11F10),
    (0x11F12, 0x11F3A), (0x11F3E, 0x11F5A), (0x11FC0, 0x11FF1), (0x11FFF, 0x11FFF),
];
const SPACING_MARKS: &[(u32, u32)] = &[
    (0x903, 0x903), (0x93B, 0x93B), (0x93E, 0x940), (0x949, 0x94C), (0x94E, 0x94F), (0x982, 0x983), (0x9BE, 0x9C0), (0x9C7, 0x9C8),
    (0x9CB, 0x9CC), (0x9D7, 0x9D7), (0xA03, 0xA03), (0xA3E, 0xA40), (0xA83, 0xA83), (0xABE, 0xAC0), (0xAC9, 0xAC9), (0xACB, 0xACC),
    (0xB02, 0xB03), (0xB3E, 0xB3E), (0xB40, 0xB40), (0xB47, 0xB48), (0xB4B, 0xB4C), (0xB57, 0xB57), (0xBBE, 0xBBF), (0xBC1, 0xBC2),
    (0xBC6, 0xBC8), (0xBCA, 0xBCC), (0xBD7, 0xBD7), (0xC01, 0xC03), (0xC41, 0xC44), (0xC82, 0xC83), (0xCBE, 0xCBE), (0xCC0, 0xCC4),
    (0xCC7, 0xCC8), (0xCCA, 0xCCB), (0xCD5, 0xCD6), (0xCF3, 0xCF3), (0xD02, 0xD03), (0xD3E, 0xD40), (0xD46, 0xD48), (0xD4A, 0xD4C),
    (0xD57, 0xD57), (0xD82, 0xD83), (0xDCF, 0xDD1), (0xDD8, 0xDDF), (0xDF2, 0xDF3), (0xF3E, 0xF3F), (0xF7F, 0xF7F), (0x102B, 0x102C),
    (0x1031, 0x1031), (0x1038, 0x1038), (0x103B, 0x103C), (0x1056, 0x1057), (0x1062, 0x1064), (0x1067, 0x106D), (0x1083, 0x1084), (0x1087, 0x108C),
    (0x108F, 0x108F), (0x109A, 0x109C), (0x1715, 0x1715), (0x1734, 0x1734), (0x17B6, 0x17B6), (0x17BE, 0x17C5), (0x17C7, 0x17C8), (0x1923, 0x1926),
    (0x1929, 0x192B), (0x1930, 0x1931), (0x1933, 0x1938), (0x1A19, 0x1A1A), (0x1A55, 0x1A55), (0x1A57, 0x1A57), (0x1A61, 0x1A61), (0x1A63, 0x1A64),
    (0x1A6D, 0x1A72), (0x1B04, 0x1B04), (0x1B35, 0x1B35), (0x1B3B, 0x1B3B), (0x1B3D, 0x1B41), (0x1B43, 0x1B44), (0x1B82, 0x1B82), (0x1BA1, 0x1BA1),
    (0x1BA6, 0x1BA7), (0x1BAA, 0x1BAA), (0x1BE7, 0x1BE7), (0x1BEA, 0x1BEC), (0x1BEE, 0x1BEE), (0x1BF2, 0x1BF3), (0x1C24, 0x1C2B), (0x1C34, 0x1C35),
    (0x1CE1, 0x1CE1), (0x1CF7, 0x1CF7), (0x302E, 0x302F), (0xA823, 0xA824), (0xA827, 0xA827), (0xA880, 0xA881), (0xA8B4, 0xA8C3), (0xA952, 0xA953),
    (0xA983, 0xA983), (0xA9B4, 0xA9B5), (0xA9BA, 0xA9BB), (0xA9BE, 0xA9C0), (0xAA2F, 0xAA30), (0xAA33, 0xAA34), (0xAA4D, 0xAA4D), (0xAA7B, 0xAA7B),
    (0xAA7D, 0xAA7D), (0xAAEB, 0xAAEB), (0xAAEE, 0xAAEF), (0xAAF5, 0xAAF5), (0xABE3, 0xABE4), (0xABE6, 0xABE7), (0xABE9, 0xABEA), (0xABEC, 0xABEC),
    (0x11000, 0x11000), (0x11002, 0x11002), (0x11082, 0x11082), (0x110B0, 0x110B2), (0x110B7, 0x110B8), (0x1112C, 0x1112C), (0x11145, 0x11146), (0x11182, 0x11182),
    (0x111B3, 0x111B5), (0x111BF, 0x111C0), (0x111CE, 0x111CE), (0x1122C, 0x1122E), (0x11232, 0x11233), (0x11235, 0x11235), (0x112E0, 0x112E2), (0x11302, 0x11303),
    (0x1133E, 0x1133F), (0x11341, 0x11344), (0x11347, 0x11348), (0x1134B, 0x1134D), (0x11357, 0x11357), (0x11362, 0x11363), (0x113B8, 0x113BA), (0x113C2, 0x113C2),
    (0x113C5, 0x113C5), (0x113C7, 0x113CA), (0x113CC, 0x113CD), (0x113CF, 0x113CF), (0x11435, 0x11437), (0x11440, 0x11441), (0x11445, 0x11445), (0x114B0, 0x114B2),
    (0x114B9, 0x114B9), (0x114BB, 0x114BE), (0x114C1, 0x114C1), (0x115AF, 0x115B1), (0x115B8, 0x115BB), (0x115BE, 0x115BE), (0x11630, 0x11632), (0x1163B, 0x1163C),
    (0x1163E, 0x1163E), (0x116AC, 0x116AC), (0x116AE, 0x116AF), (0x116B6, 0x116B6), (0x1171E, 0x1171E), (0x11720, 0x11721), (0x11726, 0x11726), (0x1182C, 0x1182E),
    (0x11838, 0x11838), (0x11930, 0x11935), (0x11937, 0x11938), (0x1193D, 0x1193D), (0x11940, 0x11940), (0x11942, 0x11942), (0x119D1, 0x119D3), (0x119DC, 0x119DF),
    (0x119E4, 0x119E4), (0x11A39, 0x11A39), (0x11A57, 0x11A58), (0x11A97, 0x11A97), (0x11B61, 0x11B61), (0x11B65, 0x11B65), (0x11B67, 0x11B67), (0x11C2F, 0x11C2F),
    (0x11C3E, 0x11C3E), (0x11CA9, 0x11CA9), (0x11CB1, 0x11CB1), (0x11CB4, 0x11CB4), (0x11D8A, 0x11D8E), (0x11D93, 0x11D94), (0x11D96, 0x11D96), (0x11EF5, 0x11EF6),
    (0x11F03, 0x11F03), (0x11F34, 0x11F35), (0x11F3E, 0x11F3F), (0x11F41, 0x11F41), (0x1612A, 0x1612C), (0x16F51, 0x16F87), (0x16FF0, 0x16FF1), (0x1D165, 0x1D166),
    (0x1D16D, 0x1D172),
];
