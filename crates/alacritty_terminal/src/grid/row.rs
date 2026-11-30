//! Defines the Row type which makes up lines in the grid.

use std::cmp::{max, min};
use std::ops::{Index, IndexMut, Range, RangeFrom, RangeFull, RangeTo, RangeToInclusive};
use std::{ptr, slice};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::grid::GridCell;
use crate::index::Column;
use crate::term::cell::ResetDiscriminant;

/// A row in the grid.
#[derive(Default, Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Row<T> {
    inner: Vec<T>,

    /// Maximum number of occupied entries.
    ///
    /// This is the upper bound on the number of elements in the row, which have been modified
    /// since the last reset. All cells after this point are guaranteed to be equal.
    pub(crate) occ: usize,

    /// Termurion patch: an application mark id on this row (0 for none). It moves with the row
    /// through scrolling and reflow, and a reset clears it.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) mark: u32,

    /// Termurion patch: a second mark id (manual marks), so a row can hold both kinds.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) manual: u32,

    /// Termurion patch: when the row was last written (Unix seconds, 0 for never).
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) time: u32,

    /// Termurion patch: the fold this row stands for (0 for none).
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) fold: u32,

    /// Termurion patch: the annotation that starts on this row (0 for none).
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) note: u32,

    /// Termurion patch: the OSC 1337 block this row belongs to (0 for none).
    pub(crate) block: u32,

    /// Termurion patch: the key of the OSC 1337 buttons on this row (0 for none).
    pub(crate) button: u32,

    /// Termurion patch: the porthole this row is part of (0 for none).
    pub(crate) porthole: u32,

    /// Termurion patch: the row came from the alternate screen's history.
    pub(crate) alt: bool,

    /// Termurion patch: right-to-left text was written to this row in implicit BDSM mode.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) rtl: bool,

    /// Termurion patch: SCP base direction on this row (0 Default, 1 LTR, 2 RTL).
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) bidi_dir: u8,
}

impl<T: PartialEq> PartialEq for Row<T> {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl<T> Row<T> {
    /// Termurion patch 44: asks an x86-64 CPU to start loading the cells a reset of this row
    /// writes (the occupied span) and the last cell it reads, so the reset does not wait on
    /// memory. Elsewhere it does nothing: on aarch64 the same hint made a flood 9% slower.
    #[inline]
    pub fn prefetch(&self) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            let start = self.inner.as_ptr() as *const i8;
            let bytes = self.occ.min(self.inner.len()) * std::mem::size_of::<T>();
            let mut at = 0;
            while at < bytes {
                // A hint only: it never faults, and `wrapping_add` stays inside `inner`.
                #[allow(unused_unsafe)]
                unsafe {
                    _mm_prefetch::<_MM_HINT_T0>(start.wrapping_add(at))
                };
                at += 64;
            }
            // The steps start unaligned, so they can stop one line short of the span's end.
            if bytes > 0 {
                #[allow(unused_unsafe)]
                unsafe {
                    _mm_prefetch::<_MM_HINT_T0>(start.wrapping_add(bytes - 1))
                };
            }
            if let Some(last) = self.inner.last() {
                #[allow(unused_unsafe)]
                unsafe {
                    _mm_prefetch::<_MM_HINT_T0>(last as *const T as *const i8)
                };
            }
        }
    }
}

impl<T: Default> Row<T> {
    /// Create a new terminal row.
    ///
    /// Ideally the `template` should be `Copy` in all performance sensitive scenarios.
    pub fn new(columns: usize) -> Row<T> {
        debug_assert!(columns >= 1);

        let mut inner: Vec<T> = Vec::with_capacity(columns);

        // This is a slightly optimized version of `std::vec::Vec::resize`.
        unsafe {
            let mut ptr = inner.as_mut_ptr();

            for _ in 1..columns {
                ptr::write(ptr, T::default());
                ptr = ptr.offset(1);
            }
            ptr::write(ptr, T::default());

            inner.set_len(columns);
        }

        Row { inner, occ: 0, mark: 0, manual: 0, time: 0, fold: 0, note: 0, block: 0, button: 0, porthole: 0, alt: false, rtl: false, bidi_dir: 0 }
    }

    /// Increase the number of columns in the row.
    #[inline]
    pub fn grow(&mut self, columns: usize) {
        if self.inner.len() >= columns {
            return;
        }

        self.inner.resize_with(columns, T::default);
    }

    /// Reduce the number of columns in the row.
    ///
    /// This will return all non-empty cells that were removed.
    pub fn shrink(&mut self, columns: usize) -> Option<Vec<T>>
    where
        T: GridCell,
    {
        if self.inner.len() <= columns {
            return None;
        }

        // Split off cells for a new row.
        let mut new_row = self.inner.split_off(columns);
        let index = new_row.iter().rposition(|c| !c.is_empty()).map_or(0, |i| i + 1);
        new_row.truncate(index);

        self.occ = min(self.occ, columns);

        if new_row.is_empty() { None } else { Some(new_row) }
    }

    /// Reset all cells in the row to the `template` cell.
    #[inline]
    pub fn reset<D>(&mut self, template: &T)
    where
        T: ResetDiscriminant<D> + GridCell,
        D: PartialEq,
    {
        debug_assert!(!self.inner.is_empty());

        // Mark all cells as dirty if template cell changed.
        let len = self.inner.len();
        if self.inner[len - 1].discriminant() != template.discriminant() {
            self.occ = len;
        }

        // Termurion patch 43: a reset cell does not depend on what it held, so build one blank
        // and fill the dirty span with it where the cell type can (`GridCell::reset_span`).
        if self.occ > 0 {
            T::reset_span(&mut self.inner[0..self.occ], template);
        }

        self.occ = 0;
        self.mark = 0;
        self.manual = 0;
        self.time = 0;
        self.fold = 0;
        self.note = 0;
        self.block = 0;
        self.button = 0;
        self.porthole = 0;
        self.alt = false;
        self.rtl = false;
        self.bidi_dir = 0;
    }
}

impl<T: Clone> Row<T> {
    /// Termurion patch: create a row filled with `template`.
    pub fn filled(columns: usize, template: &T) -> Row<T> {
        debug_assert!(columns >= 1);
        Row {
            inner: vec![template.clone(); columns],
            occ: 0,
            mark: 0,
            manual: 0,
            time: 0,
            fold: 0,
            note: 0,
            block: 0,
            button: 0,
            porthole: 0,
            alt: false,
            rtl: false,
            bidi_dir: 0,
        }
    }

    /// Termurion patch: increase the number of columns, filling new cells with `template`.
    #[inline]
    pub fn grow_with(&mut self, columns: usize, template: &T)
    where
        T: PartialEq,
    {
        if self.inner.len() >= columns {
            return;
        }
        // Preserve Row's invariant that all cells at >= self.occ equal the last cell.
        if self.inner.last() != Some(template) {
            self.occ = self.inner.len();
        }
        self.inner.resize_with(columns, || template.clone());
    }
}

#[cfg(test)]
impl<T: Default> Row<T> {
    /// The reset as it was before patch 43, the tests' oracle.
    fn reset_per_cell<D>(&mut self, template: &T)
    where
        T: ResetDiscriminant<D> + GridCell,
        D: PartialEq,
    {
        let len = self.inner.len();
        if self.inner[len - 1].discriminant() != template.discriminant() {
            self.occ = len;
        }
        for item in &mut self.inner[0..self.occ] {
            item.reset(template);
        }
        self.occ = 0;
        self.mark = 0;
        self.manual = 0;
        self.time = 0;
        self.fold = 0;
        self.note = 0;
        self.block = 0;
        self.button = 0;
        self.porthole = 0;
        self.alt = false;
        self.rtl = false;
        self.bidi_dir = 0;
    }
}

#[allow(clippy::len_without_is_empty)]
impl<T> Row<T> {
    #[inline]
    pub fn from_vec(vec: Vec<T>, occ: usize) -> Row<T> {
        Row { inner: vec, occ, mark: 0, manual: 0, time: 0, fold: 0, note: 0, block: 0, button: 0, porthole: 0, alt: false, rtl: false, bidi_dir: 0 }
    }

    /// Termurion patch: the mark id on this row, 0 for none.
    #[inline]
    pub fn mark(&self) -> u32 {
        self.mark
    }

    /// Termurion patch: puts a mark id on this row (0 removes it).
    #[inline]
    pub fn set_mark(&mut self, mark: u32) {
        self.mark = mark;
    }

    /// Termurion patch: the manual mark id on this row, 0 for none.
    #[inline]
    pub fn manual(&self) -> u32 {
        self.manual
    }

    /// Termurion patch: puts a manual mark id on this row (0 removes it).
    #[inline]
    pub fn set_manual(&mut self, mark: u32) {
        self.manual = mark;
    }

    /// Termurion patch: when the row was last written.
    #[inline]
    pub fn time(&self) -> u32 {
        self.time
    }

    #[inline]
    pub fn set_time(&mut self, time: u32) {
        self.time = time;
    }

    /// Termurion patch: the OSC 1337 block this row belongs to.
    #[inline]
    pub fn block(&self) -> u32 {
        self.block
    }

    /// Termurion patch: tags the row with an OSC 1337 block (a folded block's summary row).
    #[inline]
    pub fn set_block(&mut self, block: u32) {
        self.block = block;
    }

    /// Termurion patch: the key of the OSC 1337 buttons on this row.
    #[inline]
    pub fn button(&self) -> u32 {
        self.button
    }

    #[inline]
    pub fn set_button(&mut self, key: u32) {
        self.button = key;
    }

    /// Termurion patch: the porthole this row is part of.
    #[inline]
    pub fn porthole(&self) -> u32 {
        self.porthole
    }

    #[inline]
    pub fn set_porthole(&mut self, id: u32) {
        self.porthole = id;
    }

    /// Termurion patch: whether the row came from the alternate screen's history.
    #[inline]
    pub fn alt(&self) -> bool {
        self.alt
    }

    #[inline]
    pub fn set_alt(&mut self, alt: bool) {
        self.alt = alt;
    }

    /// Termurion patch: whether right-to-left text was written to this row in implicit BDSM mode.
    #[inline]
    pub fn rtl(&self) -> bool {
        self.rtl
    }

    #[inline]
    pub fn set_rtl(&mut self, rtl: bool) {
        self.rtl = rtl;
    }

    /// Termurion patch: SCP base direction on this row (0 Default, 1 LTR, 2 RTL).
    #[inline]
    pub fn bidi_dir(&self) -> u8 {
        self.bidi_dir
    }

    #[inline]
    pub fn set_bidi_dir(&mut self, dir: u8) {
        self.bidi_dir = dir;
    }

    /// Termurion patch: the fold this row stands for.
    #[inline]
    pub fn fold(&self) -> u32 {
        self.fold
    }

    #[inline]
    pub fn set_fold(&mut self, fold: u32) {
        self.fold = fold;
    }

    /// Termurion patch: the annotation that starts on this row.
    #[inline]
    pub fn note(&self) -> u32 {
        self.note
    }

    #[inline]
    pub fn set_note(&mut self, note: u32) {
        self.note = note;
    }

    /// Termurion patch: a row merged into this one by reflow gives up its ids (where this
    /// row has none) and its time (when later).
    #[inline]
    pub(crate) fn absorb_tags(&mut self, other: &Row<T>) {
        for (mine, theirs) in [(&mut self.mark, other.mark), (&mut self.manual, other.manual), (&mut self.fold, other.fold), (&mut self.note, other.note), (&mut self.block, other.block), (&mut self.button, other.button), (&mut self.porthole, other.porthole)] {
            if *mine == 0 {
                *mine = theirs;
            }
        }
        self.time = self.time.max(other.time);
        self.rtl |= other.rtl;
        if self.bidi_dir == 0 {
            self.bidi_dir = other.bidi_dir;
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    pub fn last(&self) -> Option<&T> {
        self.inner.last()
    }

    #[inline]
    pub fn last_mut(&mut self) -> Option<&mut T> {
        self.occ = self.inner.len();
        self.inner.last_mut()
    }

    #[inline]
    pub fn append(&mut self, vec: &mut Vec<T>)
    where
        T: GridCell,
    {
        self.occ += vec.len();
        self.inner.append(vec);
    }

    #[inline]
    pub fn append_front(&mut self, mut vec: Vec<T>) {
        self.occ += vec.len();

        vec.append(&mut self.inner);
        self.inner = vec;
    }

    /// Check if all cells in the row are empty.
    #[inline]
    pub fn is_clear(&self) -> bool
    where
        T: GridCell,
    {
        self.inner.iter().all(GridCell::is_empty)
    }

    #[inline]
    pub fn front_split_off(&mut self, at: usize) -> Vec<T> {
        self.occ = self.occ.saturating_sub(at);

        let mut split = self.inner.split_off(at);
        std::mem::swap(&mut split, &mut self.inner);
        split
    }
}

impl<'a, T> IntoIterator for &'a Row<T> {
    type IntoIter = slice::Iter<'a, T>;
    type Item = &'a T;

    #[inline]
    fn into_iter(self) -> slice::Iter<'a, T> {
        self.inner.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Row<T> {
    type IntoIter = slice::IterMut<'a, T>;
    type Item = &'a mut T;

    #[inline]
    fn into_iter(self) -> slice::IterMut<'a, T> {
        self.occ = self.len();
        self.inner.iter_mut()
    }
}

impl<T> Index<Column> for Row<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: Column) -> &T {
        &self.inner[index.0]
    }
}

impl<T> IndexMut<Column> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: Column) -> &mut T {
        self.occ = max(self.occ, *index + 1);
        &mut self.inner[index.0]
    }
}

impl<T> Index<Range<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: Range<Column>) -> &[T] {
        &self.inner[(index.start.0)..(index.end.0)]
    }
}

impl<T> IndexMut<Range<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: Range<Column>) -> &mut [T] {
        self.occ = max(self.occ, *index.end);
        &mut self.inner[(index.start.0)..(index.end.0)]
    }
}

impl<T> Index<RangeTo<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: RangeTo<Column>) -> &[T] {
        &self.inner[..(index.end.0)]
    }
}

impl<T> IndexMut<RangeTo<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: RangeTo<Column>) -> &mut [T] {
        self.occ = max(self.occ, *index.end);
        &mut self.inner[..(index.end.0)]
    }
}

impl<T> Index<RangeFrom<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: RangeFrom<Column>) -> &[T] {
        &self.inner[(index.start.0)..]
    }
}

impl<T> IndexMut<RangeFrom<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: RangeFrom<Column>) -> &mut [T] {
        self.occ = self.len();
        &mut self.inner[(index.start.0)..]
    }
}

impl<T> Index<RangeFull> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, _: RangeFull) -> &[T] {
        &self.inner[..]
    }
}

impl<T> IndexMut<RangeFull> for Row<T> {
    #[inline]
    fn index_mut(&mut self, _: RangeFull) -> &mut [T] {
        self.occ = self.len();
        &mut self.inner[..]
    }
}

impl<T> Index<RangeToInclusive<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: RangeToInclusive<Column>) -> &[T] {
        &self.inner[..=(index.end.0)]
    }
}

impl<T> IndexMut<RangeToInclusive<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: RangeToInclusive<Column>) -> &mut [T] {
        self.occ = max(self.occ, *index.end + 1);
        &mut self.inner[..=(index.end.0)]
    }
}

#[cfg(test)]
mod bulk_reset_tests {
    use super::*;
    use crate::term::cell::{Cell, Flags, Hyperlink};
    use vte::ansi::{Color, NamedColor, Rgb};

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    const FLAGS: &[Flags] = &[
        Flags::INVERSE, Flags::BOLD, Flags::ITALIC, Flags::UNDERLINE, Flags::WRAPLINE, Flags::WIDE_CHAR,
        Flags::WIDE_CHAR_SPACER, Flags::DIM, Flags::HIDDEN, Flags::STRIKEOUT, Flags::LEADING_WIDE_CHAR_SPACER,
        Flags::DOUBLE_UNDERLINE, Flags::DOTTED_UNDERLINE, Flags::DASHED_UNDERLINE, Flags::UNDERCURL,
    ];

    fn busy_cell(rng: &mut Rng, i: usize) -> Cell {
        let mut c = Cell { c: (b'a' + (i % 26) as u8) as char, ..Cell::default() };
        for f in FLAGS {
            if rng.next() % 4 == 0 {
                c.flags |= *f;
            }
        }
        if rng.next() % 3 == 0 {
            c.fg = Color::Spec(Rgb { r: i as u8, g: 2, b: 3 });
        }
        if rng.next() % 3 == 0 {
            c.bg = Color::Indexed(i as u8);
        }
        match rng.next() % 5 {
            0 => c.set_hyperlink(Some(Hyperlink::new(Some("id"), "https://e.x".into()))),
            1 => c.set_underline_color(Some(Color::Indexed(4))),
            2 => c.push_zerowidth('\u{301}'),
            _ => (),
        }
        c
    }

    fn row(rng: &mut Rng, cols: usize, occ: usize) -> Row<Cell> {
        let mut r = Row::<Cell>::new(cols);
        for i in 0..occ {
            r[Column(i)] = busy_cell(rng, i);
        }
        r.occ = occ;
        r.mark = 3;
        r.manual = 4;
        r.time = 5;
        r.fold = 6;
        r.note = 7;
        r.block = 8;
        r.button = 9;
        r.porthole = 10;
        r.alt = true;
        r
    }

    fn templates() -> Vec<Cell> {
        let mut with_extra = Cell { bg: Color::Named(NamedColor::Blue), ..Cell::default() };
        with_extra.set_hyperlink(Some(Hyperlink::new(Some("t"), "https://t.x".into())));
        with_extra.set_underline_color(Some(Color::Indexed(9)));
        let mut dual_bg = Cell { bg: Color::Spec(Rgb { r: 200, g: 0, b: 0 }), ..Cell::default() };
        dual_bg.set_dark_bg(Some(Color::Spec(Rgb { r: 0, g: 200, b: 0 })));
        dual_bg.set_hyperlink(Some(Hyperlink::new(Some("d"), "https://d.x".into())));
        vec![
            Cell::default(),
            Cell { bg: Color::Spec(Rgb { r: 9, g: 8, b: 7 }), flags: Flags::BOLD, ..Cell::default() },
            Cell { fg: Color::Indexed(2), ..Cell::default() },
            with_extra,
            dual_bg,
        ]
    }

    fn same(a: &Row<Cell>, b: &Row<Cell>) {
        assert!(a[Column(0)..] == b[Column(0)..]);
        assert_eq!(
            (a.occ, a.mark, a.manual, a.time, a.fold, a.note, a.block, a.button, a.porthole, a.alt),
            (b.occ, b.mark, b.manual, b.time, b.fold, b.note, b.block, b.button, b.porthole, b.alt)
        );
    }

    #[test]
    fn bulk_reset_matches_cell_reset() {
        let mut rng = Rng(99);
        for template in templates() {
            for occ in [0, 1, 2, 57, 90, 219, 220] {
                for _ in 0..6 {
                    let mut a = row(&mut rng, 220, occ);
                    let mut b = a.clone();
                    a.reset(&template);
                    b.reset_per_cell(&template);
                    same(&a, &b);
                }
            }
        }
    }

    #[test]
    fn bulk_reset_never_reads_past_occ() {
        // Past occ the cells are blank by contract; a marker there must survive when the
        // template's background is the same as the row's last cell.
        let template = Cell::default();
        let mut a = Row::<Cell>::new(20);
        a[Column(15)].c = 'x';
        a.occ = 4;
        a[Column(2)].c = 'y';
        let mut b = a.clone();
        a.reset(&template);
        b.reset_per_cell(&template);
        same(&a, &b);
        assert_eq!(a[Column(15)].c, 'x');
        assert_eq!(a[Column(2)].c, ' ');
    }
}
