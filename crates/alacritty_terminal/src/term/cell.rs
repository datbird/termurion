use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bitflags::bitflags;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::grid::{self, GridCell};
use crate::index::Column;
use crate::vte::ansi::{Color, Hyperlink as VteHyperlink, NamedColor};

/// Termurion patch: the most zero-width characters (combining marks) one cell keeps.
pub const MAX_ZEROWIDTH: usize = 16;

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
    pub struct Flags: u32 {
        const INVERSE                   = 0b0000_0000_0000_0000_0000_0001;
        const BOLD                      = 0b0000_0000_0000_0000_0000_0010;
        const ITALIC                    = 0b0000_0000_0000_0000_0000_0100;
        const BOLD_ITALIC               = 0b0000_0000_0000_0000_0000_0110;
        const UNDERLINE                 = 0b0000_0000_0000_0000_0000_1000;
        const WRAPLINE                  = 0b0000_0000_0000_0000_0001_0000;
        const WIDE_CHAR                 = 0b0000_0000_0000_0000_0010_0000;
        const WIDE_CHAR_SPACER          = 0b0000_0000_0000_0000_0100_0000;
        const DIM                       = 0b0000_0000_0000_0000_1000_0000;
        const DIM_BOLD                  = 0b0000_0000_0000_0000_1000_0010;
        const HIDDEN                    = 0b0000_0000_0000_0001_0000_0000;
        const STRIKEOUT                 = 0b0000_0000_0000_0010_0000_0000;
        const LEADING_WIDE_CHAR_SPACER  = 0b0000_0000_0000_0100_0000_0000;
        const DOUBLE_UNDERLINE          = 0b0000_0000_0000_1000_0000_0000;
        const UNDERCURL                 = 0b0000_0000_0001_0000_0000_0000;
        const DOTTED_UNDERLINE          = 0b0000_0000_0010_0000_0000_0000;
        const DASHED_UNDERLINE          = 0b0000_0000_0100_0000_0000_0000;
        // Termurion patch: SGR 5 and 6 (blinking text).
        const BLINK                     = 0b0000_0000_1000_0000_0000_0000;
        // Termurion patch: SGR 53 (overline).
        const OVERLINE                  = 0b0000_0001_0000_0000_0000_0000;
        // Termurion patch: DECSCA / SPA character protection.
        const PROTECTED                 = 0b0000_0010_0000_0000_0000_0000;
        // Termurion patch: cell holds a printed or filled character (DEC STD 070 occupied).
        const OCCUPIED                  = 0b0000_0100_0000_0000_0000_0000;
        const ALL_UNDERLINES            = Self::UNDERLINE.bits() | Self::DOUBLE_UNDERLINE.bits()
                                        | Self::UNDERCURL.bits() | Self::DOTTED_UNDERLINE.bits()
                                        | Self::DASHED_UNDERLINE.bits();
    }
}

/// Counter for hyperlinks without explicit ID.
static HYPERLINK_ID_SUFFIX: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Hyperlink {
    inner: Arc<HyperlinkInner>,
}

impl Hyperlink {
    pub fn new<T: ToString>(id: Option<T>, uri: String) -> Self {
        let inner = Arc::new(HyperlinkInner::new(id, uri));
        Self { inner }
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    pub fn uri(&self) -> &str {
        &self.inner.uri
    }
}

impl From<VteHyperlink> for Hyperlink {
    fn from(value: VteHyperlink) -> Self {
        Self::new(value.id, value.uri)
    }
}

impl From<Hyperlink> for VteHyperlink {
    fn from(val: Hyperlink) -> Self {
        VteHyperlink { id: Some(val.id().to_owned()), uri: val.uri().to_owned() }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
struct HyperlinkInner {
    /// Identifier for the given hyperlink.
    id: String,

    /// Resource identifier of the hyperlink.
    uri: String,
}

impl HyperlinkInner {
    pub fn new<T: ToString>(id: Option<T>, uri: String) -> Self {
        let id = match id {
            Some(id) => id.to_string(),
            None => {
                let mut id = HYPERLINK_ID_SUFFIX.fetch_add(1, Ordering::Relaxed).to_string();
                id.push_str("_alacritty");
                id
            },
        };

        Self { id, uri }
    }
}

/// Trait for determining if a reset should be performed.
pub trait ResetDiscriminant<T> {
    /// Value based on which equality for the reset will be determined.
    fn discriminant(&self) -> T;
}

impl<T: Copy> ResetDiscriminant<T> for T {
    fn discriminant(&self) -> T {
        *self
    }
}

impl ResetDiscriminant<(Color, Option<Color>)> for Cell {
    #[inline]
    fn discriminant(&self) -> (Color, Option<Color>) {
        (self.bg, self.dark_bg())
    }
}

/// Dynamically allocated cell content.
///
/// This storage is reserved for cell attributes which are rarely set. This allows reducing the
/// allocation required ahead of time for every cell, with some additional overhead when the extra
/// storage is actually required.
#[derive(Default, Debug, Clone, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CellExtra {
    zerowidth: Vec<char>,
    underline_color: Option<Color>,
    hyperlink: Option<Hyperlink>,
    /// Termurion patch: the inline image tile this cell shows.
    image: Option<Tile>,
    /// Termurion patch: dark-mode variants for dual-mode SGR colors (`38:12/13`, `48:12/13`, `58:12/13`).
    #[cfg_attr(feature = "serde", serde(default))]
    dark_fg: Option<Color>,
    #[cfg_attr(feature = "serde", serde(default))]
    dark_bg: Option<Color>,
    #[cfg_attr(feature = "serde", serde(default))]
    dark_underline_color: Option<Color>,
}

impl CellExtra {
    #[inline]
    fn is_empty(&self) -> bool {
        self.zerowidth.is_empty()
            && self.underline_color.is_none()
            && self.hyperlink.is_none()
            && self.image.is_none()
            && self.dark_fg.is_none()
            && self.dark_bg.is_none()
            && self.dark_underline_color.is_none()
    }
}

/// Termurion patch: which image a cell shows, and the cell's column and row in it.
#[derive(Default, Debug, Clone, Copy, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Tile {
    pub image: u32,
    pub x: u16,
    pub y: u16,
}

/// Content and attributes of a single cell in the terminal grid.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Cell {
    pub c: char,
    pub fg: Color,
    pub bg: Color,
    pub flags: Flags,
    pub extra: Option<Arc<CellExtra>>,
}

impl Default for Cell {
    #[inline]
    fn default() -> Cell {
        Cell {
            c: ' ',
            bg: Color::Named(NamedColor::Background),
            fg: Color::Named(NamedColor::Foreground),
            flags: Flags::empty(),
            extra: None,
        }
    }
}

impl Cell {
    /// Zerowidth characters stored in this cell.
    #[inline]
    pub fn zerowidth(&self) -> Option<&[char]> {
        self.extra.as_ref().map(|extra| extra.zerowidth.as_slice())
    }

    /// Write a new zerowidth character to this cell.
    #[inline]
    pub fn push_zerowidth(&mut self, character: char) {
        // Termurion patch: a cell holds at most `MAX_ZEROWIDTH` marks (13o, patch 23), so REP of a
        // zero-width character, or a stream of them, cannot grow one cell without bound.
        if self.extra.as_ref().is_some_and(|extra| extra.zerowidth.len() >= MAX_ZEROWIDTH) {
            return;
        }
        let extra = self.extra.get_or_insert(Default::default());
        Arc::make_mut(extra).zerowidth.push(character);
    }

    /// Remove all wide char data from a cell.
    #[inline(never)]
    pub fn clear_wide(&mut self) {
        self.flags.remove(Flags::WIDE_CHAR | Flags::OCCUPIED);
        if let Some(extra) = self.extra.as_mut() {
            Arc::make_mut(extra).zerowidth = Vec::new();
        }
        self.c = ' ';
    }

    /// Set underline color on the cell.
    pub fn set_underline_color(&mut self, color: Option<Color>) {
        if color.is_none() {
            if let Some(extra) = self.extra.as_mut() {
                Arc::make_mut(extra).underline_color = None;
                if extra.is_empty() {
                    self.extra = None;
                }
            }
        } else {
            let extra = self.extra.get_or_insert(Default::default());
            Arc::make_mut(extra).underline_color = color;
        }
    }

    /// Underline color stored in this cell.
    #[inline]
    pub fn underline_color(&self) -> Option<Color> {
        self.extra.as_ref()?.underline_color
    }

    /// Set hyperlink.
    pub fn set_hyperlink(&mut self, hyperlink: Option<Hyperlink>) {
        if hyperlink.is_none() {
            if let Some(extra) = self.extra.as_mut() {
                Arc::make_mut(extra).hyperlink = None;
                if extra.is_empty() {
                    self.extra = None;
                }
            }
        } else {
            let extra = self.extra.get_or_insert(Default::default());
            Arc::make_mut(extra).hyperlink = hyperlink;
        }
    }

    /// Hyperlink stored in this cell.
    #[inline]
    pub fn hyperlink(&self) -> Option<Hyperlink> {
        self.extra.as_ref()?.hyperlink.clone()
    }

    /// Termurion patch: the image tile this cell shows.
    #[inline]
    pub fn image(&self) -> Option<Tile> {
        self.extra.as_ref()?.image
    }

    /// Termurion patch: shows an image tile in this cell (None removes it).
    pub fn set_image(&mut self, tile: Option<Tile>) {
        if tile.is_none() {
            if let Some(extra) = self.extra.as_mut() {
                Arc::make_mut(extra).image = None;
                if extra.is_empty() {
                    self.extra = None;
                }
            }
        } else {
            let extra = self.extra.get_or_insert(Default::default());
            Arc::make_mut(extra).image = tile;
        }
    }

    /// Termurion patch: dark-mode foreground color for `SGR 38:12` / `38:13`.
    #[inline]
    pub fn dark_fg(&self) -> Option<Color> {
        self.extra.as_ref()?.dark_fg
    }

    /// Termurion patch: sets or clears the dark-mode foreground color.
    pub fn set_dark_fg(&mut self, color: Option<Color>) {
        if color.is_none() {
            if let Some(extra) = self.extra.as_mut() {
                Arc::make_mut(extra).dark_fg = None;
                if extra.is_empty() {
                    self.extra = None;
                }
            }
        } else {
            let extra = self.extra.get_or_insert(Default::default());
            Arc::make_mut(extra).dark_fg = color;
        }
    }

    /// Termurion patch: dark-mode background color for `SGR 48:12` / `48:13`.
    #[inline]
    pub fn dark_bg(&self) -> Option<Color> {
        self.extra.as_ref()?.dark_bg
    }

    /// Termurion patch: sets or clears the dark-mode background color.
    pub fn set_dark_bg(&mut self, color: Option<Color>) {
        if color.is_none() {
            if let Some(extra) = self.extra.as_mut() {
                Arc::make_mut(extra).dark_bg = None;
                if extra.is_empty() {
                    self.extra = None;
                }
            }
        } else {
            let extra = self.extra.get_or_insert(Default::default());
            Arc::make_mut(extra).dark_bg = color;
        }
    }

    /// Termurion patch: dark-mode underline color for `SGR 58:12` / `58:13`.
    #[inline]
    pub fn dark_underline_color(&self) -> Option<Color> {
        self.extra.as_ref()?.dark_underline_color
    }

    /// Termurion patch: sets or clears the dark-mode underline color.
    pub fn set_dark_underline_color(&mut self, color: Option<Color>) {
        if color.is_none() {
            if let Some(extra) = self.extra.as_mut() {
                Arc::make_mut(extra).dark_underline_color = None;
                if extra.is_empty() {
                    self.extra = None;
                }
            }
        } else {
            let extra = self.extra.get_or_insert(Default::default());
            Arc::make_mut(extra).dark_underline_color = color;
        }
    }

    /// Termurion patch: a blank cell carrying only `template`'s background (and its dual-mode
    /// dark variant, if any). Reuses `template.extra`'s `Arc` when it holds nothing else, so
    /// erases, scrolls, and resizes do zero heap allocations per cell.
    #[inline]
    pub fn blank_from(template: &Self) -> Self {
        let extra = match &template.extra {
            None => None,
            Some(e) if e.dark_bg.is_none() => None,
            Some(e)
                if e.zerowidth.is_empty()
                    && e.underline_color.is_none()
                    && e.hyperlink.is_none()
                    && e.image.is_none()
                    && e.dark_fg.is_none()
                    && e.dark_underline_color.is_none() =>
            {
                Some(Arc::clone(e))
            },
            Some(e) => Some(Arc::new(CellExtra { dark_bg: e.dark_bg, ..CellExtra::default() })),
        };
        Cell { bg: template.bg, extra, ..Cell::default() }
    }

    /// Termurion patch: whether a cell was never written or was erased (DEC STD 070 unoccupied).
    #[inline]
    pub fn is_unoccupied(&self) -> bool {
        !self.flags.contains(Flags::OCCUPIED)
            && self.c == ' '
            && self.extra.as_ref().is_none_or(|e| e.zerowidth.is_empty() && e.image.is_none())
    }

    /// Termurion patch: clear the character and non-SGR payload while keeping SGR colors and
    /// flags (used by DECSERA).
    pub fn clear_content_keep_attrs(&mut self) {
        self.c = ' ';
        self.flags.remove(
            Flags::WIDE_CHAR
                | Flags::WIDE_CHAR_SPACER
                | Flags::LEADING_WIDE_CHAR_SPACER
                | Flags::PROTECTED
                | Flags::OCCUPIED,
        );
        if let Some(extra) = self.extra.as_mut() {
            let e = Arc::make_mut(extra);
            e.zerowidth.clear();
            e.image = None;
            e.hyperlink = None;
            if e.is_empty() {
                self.extra = None;
            }
        }
    }
}

impl GridCell for Cell {
    #[inline]
    fn is_empty(&self) -> bool {
        (self.c == ' ' || self.c == '\t')
            && self.bg == Color::Named(NamedColor::Background)
            && self.fg == Color::Named(NamedColor::Foreground)
            && !self.flags.intersects(
                Flags::INVERSE
                    | Flags::ALL_UNDERLINES
                    | Flags::STRIKEOUT
                    | Flags::OVERLINE
                    | Flags::PROTECTED
                    | Flags::WRAPLINE
                    | Flags::WIDE_CHAR_SPACER
                    | Flags::LEADING_WIDE_CHAR_SPACER,
            )
            && self.extra.as_ref().map(|extra| extra.zerowidth.is_empty()) != Some(false)
            // Termurion patch: a cell showing an image tile or dual-mode color is not empty.
            && self.extra.as_ref().is_none_or(|extra| {
                extra.image.is_none() && extra.dark_bg.is_none() && extra.dark_fg.is_none()
            })
    }

    #[inline]
    fn flags(&self) -> &Flags {
        &self.flags
    }

    #[inline]
    fn flags_mut(&mut self) -> &mut Flags {
        &mut self.flags
    }

    #[inline]
    fn blank_from(template: &Self) -> Self {
        Cell::blank_from(template)
    }

    #[inline]
    fn reset(&mut self, template: &Self) {
        *self = Cell::blank_from(template);
    }

    // Termurion patch 43: a reset cell never depends on the old one, so one blank fills the run.
    #[inline]
    fn reset_span(cells: &mut [Self], template: &Self) {
        let blank = Cell::blank_from(template);
        for cell in cells {
            // Only touch extra when either side has extra storage.
            if cell.extra.is_some() || blank.extra.is_some() {
                cell.extra = blank.extra.clone();
            }
            cell.c = blank.c;
            cell.fg = blank.fg;
            cell.bg = blank.bg;
            cell.flags = blank.flags;
        }
    }
}

impl From<Color> for Cell {
    #[inline]
    fn from(color: Color) -> Self {
        Self { bg: color, ..Cell::default() }
    }
}

/// Get the length of occupied cells in a line.
pub trait LineLength {
    /// Calculate the occupied line length.
    fn line_length(&self) -> Column;
}

impl LineLength for grid::Row<Cell> {
    fn line_length(&self) -> Column {
        let mut length = Column(0);

        if self[Column(self.len() - 1)].flags.contains(Flags::WRAPLINE) {
            return Column(self.len());
        }

        for (index, cell) in self[..].iter().rev().enumerate() {
            if cell.c != ' '
                || cell.extra.as_ref().map(|extra| extra.zerowidth.is_empty()) == Some(false)
            {
                length = Column(self.len() - index);
                break;
            }
        }

        length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::mem;

    use crate::grid::Row;
    use crate::index::Column;

    #[test]
    fn cell_size_is_below_cap() {
        // Expected cell size on 64-bit architectures.
        const EXPECTED_CELL_SIZE: usize = 24;

        // Ensure that cell size isn't growing by accident.
        assert!(mem::size_of::<Cell>() <= EXPECTED_CELL_SIZE);
    }

    #[test]
    fn line_length_works() {
        let mut row = Row::<Cell>::new(10);
        row[Column(5)].c = 'a';

        assert_eq!(row.line_length(), Column(6));
    }

    #[test]
    fn line_length_works_with_wrapline() {
        let mut row = Row::<Cell>::new(10);
        row[Column(9)].flags.insert(super::Flags::WRAPLINE);

        assert_eq!(row.line_length(), Column(10));
    }
}
