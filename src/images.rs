//! Inline images: decoded pictures kept by id, which grid cells show a tile of (iTerm2
//! keeps images in the grid the same way, as cells that carry an image number).

use std::collections::HashMap;
use std::sync::Arc;

use alacritty_terminal::term::cell::Tile;

use crate::screen::Screen;

/// One picture (a GIF has several) in RGBA8.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub rgba: Arc<Vec<u8>>,
    pub delay_ms: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width_px: u32,
    pub height_px: u32,
    /// Its size in cells.
    pub cols: usize,
    pub rows: usize,
    pub frames: Vec<Frame>,
    /// The file did not decode; this is the placeholder.
    pub broken: bool,
    /// Fit inside its cells keeping its shape (iTerm2's preserveAspectRatio).
    pub keep_aspect: bool,
    /// Unique across every screen, for the renderer's texture cache (set by `Store::add`).
    pub uid: u64,
    /// The file's name when the program gave one (Inspect shows it).
    pub filename: Option<String>,
    /// Stop Animating holds an animated image on this frame.
    pub paused: Option<usize>,
}

static NEXT_UID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Allocates a unique texture cache id across all inline and kitty images.
pub fn next_uid() -> u64 {
    NEXT_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A decoded file: its size and frames.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<Frame>,
    pub broken: bool,
}

/// Larger pictures are refused: a GPU texture holds at most 8192 pixels a side.
pub const MAX_SIDE: u32 = 8192;
/// A GIF keeps at most this many frames.
pub const MAX_FRAMES: usize = 1_000;
/// iTerm2 keeps an image's row in 8 bits, so an image is at most this many rows tall.
pub const MAX_ROWS: usize = 255;

/// Decodes a PNG, JPEG, GIF (every frame), BMP, WebP, TIFF, or ICO file to RGBA8.
/// All frames of one image together may hold at most this many bytes of pixels.
pub const FRAME_BUDGET: usize = 256 << 20;

/// `decode`, stopping at `budget` bytes of frames (the first frame always counts).
pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    decode_within(bytes, FRAME_BUDGET)
}

pub fn decode_within(bytes: &[u8], budget: usize) -> Result<Decoded, String> {
    decode_within_max_side(bytes, budget, MAX_SIDE)
}

/// `decode_within`, capping image width and height at `max_side` pixels.
pub fn decode_within_max_side(bytes: &[u8], budget: usize, max_side: u32) -> Result<Decoded, String> {
    use image::AnimationDecoder;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(1 << 30);
    let format = image::guess_format(bytes).map_err(|e| e.to_string())?;
    if format == image::ImageFormat::Gif {
        let mut dec = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
        image::ImageDecoder::set_limits(&mut dec, limits).map_err(|e| e.to_string())?;
        let (width, height) = image::ImageDecoder::dimensions(&dec);
        // A small GIF can hold a large canvas many times over: frames stop at the budget.
        let mut frames = Vec::new();
        let mut total = 0usize;
        for f in dec.into_frames().take(MAX_FRAMES) {
            let f = f.map_err(|e| e.to_string())?;
            let (n, d) = f.delay().numer_denom_ms();
            let rgba = f.into_buffer().into_raw();
            total += rgba.len();
            if !frames.is_empty() && total > budget {
                break;
            }
            frames.push(Frame { delay_ms: n / d.max(1), rgba: Arc::new(rgba) });
        }
        if frames.is_empty() {
            return Err("The GIF has no frames.".into());
        }
        return Ok(Decoded { width, height, frames, broken: false });
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?.to_rgba8();
    let (width, height) = img.dimensions();
    Ok(Decoded { width, height, frames: vec![Frame { rgba: Arc::new(img.into_raw()), delay_ms: 0 }], broken: false })
}

/// iTerm2's broken-image placeholder: a grey square with a red cross.
pub fn broken() -> Decoded {
    const N: u32 = 32;
    let mut px = vec![0u8; (N * N * 4) as usize];
    for y in 0..N {
        for x in 0..N {
            let edge = x < 2 || y < 2 || x >= N - 2 || y >= N - 2;
            let cross = (x as i32 - y as i32).abs() <= 1 || (x as i32 + y as i32 - (N as i32 - 1)).abs() <= 1;
            let c: [u8; 4] = if cross { [0xd0, 0x30, 0x30, 0xff] } else if edge { [0x80, 0x80, 0x80, 0xff] } else { [0x40, 0x40, 0x40, 0xff] };
            let i = ((y * N + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&c);
        }
    }
    Decoded { width: N, height: N, frames: vec![Frame { rgba: Arc::new(px), delay_ms: 0 }], broken: true }
}

/// A requested width or height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dim {
    Auto,
    Cells(u32),
    Pixels(u32),
    Percent(u32),
}

/// An image's size in cells, as iTerm2 works it out: pixels become `ceil(px / cell)`,
/// percent is of the grid, auto keeps the shape; too wide for the space left shrinks to
/// the columns left (the height scaled to match); at most MAX_ROWS rows (the width
/// narrowed in proportion).
pub fn size_in_cells(img: (u32, u32), w: Dim, h: Dim, keep_aspect: bool, cell: (f32, f32), grid: (usize, usize), cursor_col: usize) -> (usize, usize) {
    let (cw, ch) = (cell.0.max(1.0) as f64, cell.1.max(1.0) as f64);
    let (iw, ih) = (img.0.max(1) as f64, img.1.max(1) as f64);
    let cells = |d: Dim, total: usize, cell: f64| -> Option<f64> {
        match d {
            Dim::Auto => None,
            Dim::Cells(n) => Some(n as f64),
            Dim::Pixels(n) => Some((n as f64 / cell).ceil()),
            Dim::Percent(p) => Some((total as f64 * p as f64 / 100.0).ceil()),
        }
    };
    let (w, h) = match (cells(w, grid.0, cw), cells(h, grid.1, ch)) {
        (None, None) => ((iw / cw).ceil(), (ih / ch).ceil()),
        (Some(w), None) => (w, if keep_aspect { (w * cw * ih / iw / ch).ceil() } else { (ih / ch).ceil() }),
        (None, Some(h)) => (if keep_aspect { (h * ch * iw / ih / cw).ceil() } else { (iw / cw).ceil() }, h),
        (Some(w), Some(h)) => (w, h),
    };
    let (mut w, mut h) = (w.max(1.0), h.max(1.0));
    let left = grid.0.saturating_sub(cursor_col).max(1) as f64;
    if w > left {
        h = (h * (left / w)).ceil().max(1.0);
        w = left;
    }
    if h > MAX_ROWS as f64 {
        w = (w * (MAX_ROWS as f64 / h)).ceil().max(1.0);
        h = MAX_ROWS as f64;
    }
    (w as usize, h as usize)
}

#[derive(Clone, Debug, Default)]
pub struct Store {
    pub by_id: HashMap<u32, Image>,
    next: u32,
    /// Bytes of pixels in `by_id`, kept as a running total: added by `add`, taken off where
    /// pictures are forgotten, so a placement never walks every picture to learn it.
    bytes: usize,
}

/// Bytes of pixels a picture holds.
fn image_bytes(image: &Image) -> usize {
    image.frames.iter().map(|f| f.rgba.len()).sum()
}

#[cfg(test)]
thread_local! {
    /// How many times the whole store was summed by hand (tests assert it stays zero per put).
    pub(crate) static FULL_SUMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Store {
    pub fn add(&mut self, mut image: Image) -> u32 {
        image.uid = next_uid();
        self.next += 1;
        self.bytes += image_bytes(&image);
        self.by_id.insert(self.next, image);
        self.next
    }

    /// Bytes of pixels held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Forgets every picture whose id is not in `used`.
    fn retain_used(&mut self, used: &std::collections::HashSet<u32>) {
        let mut freed = 0;
        self.by_id.retain(|id, img| {
            let keep = used.contains(id);
            if !keep {
                freed += image_bytes(img);
            }
            keep
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }

    /// The total summed afresh, for tests.
    #[cfg(test)]
    pub(crate) fn fresh_sum(&self) -> usize {
        FULL_SUMS.with(|c| c.set(c.get() + 1));
        self.by_id.values().map(image_bytes).sum()
    }
}

impl Screen {
    /// Writes `image`'s tiles from the cursor (scrolling as needed): iTerm2 leaves the
    /// cursor on the image's last row, moved right by its width; with `move_cursor` off it
    /// goes back where it was.
    pub fn place_image(&mut self, image: Image, move_cursor: bool) -> u32 {
        self.place_image_with(image, move_cursor, false)
    }

    /// `place_image` with optional `stop_before_scroll` (DECSDM on clips at the scroll region
    /// bottom instead of scrolling).
    pub(crate) fn place_image_with(&mut self, image: Image, move_cursor: bool, stop_before_scroll: bool) -> u32 {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::cell::Cell;
        use alacritty_terminal::vte::ansi::Handler;
        let (cols, rows) = (image.cols.max(1), image.rows.clamp(1, 65535));
        // All images together stay under the budget: drop unused ones, else refuse.
        let size: usize = image.frames.iter().map(|f| f.rgba.len()).sum();
        if self.images.bytes() + size > self.limits.images {
            self.prune_images();
            if self.images.bytes() + size > self.limits.images {
                return 0;
            }
        }
        let id = self.images.add(image);
        let stamp = self.term().stamp;
        let start = self.term().grid().cursor.point;
        let columns = self.term().columns();
        let mut scrolled = 0i32;
        let mut overwrote = false;
        let mut covered = Vec::new();
        for y in 0..rows {
            if y > 0 {
                if stop_before_scroll
                    && self.term().grid().cursor.point.line + 1 >= self.term().scroll_region().end
                {
                    break;
                }
                let before = self.term().grid().cursor.point.line;
                self.term_mut().linefeed();
                if self.term().grid().cursor.point.line == before {
                    scrolled += 1;
                }
            }
            let line = self.term().grid().cursor.point.line;
            let grid = self.term_mut().grid_mut();
            grid[line].set_time(stamp);
            for x in 0..cols {
                let col = start.column.0 + x;
                if col >= columns {
                    break;
                }
                let cell = &mut grid[line][Column(col)];
                if let Some(t) = cell.image() {
                    overwrote = true;
                    covered.push(t.image);
                }
                *cell = Cell::default();
                cell.set_image(Some(Tile { image: id, x: x as u16, y: y as u16 }));
            }
        }
        // Showing an image counts as drawn output, so a later cursor move above the command's
        // start does not save the screen into scrollback (iTerm2 60cedbc00).
        self.term_mut().printed = self.term_mut().printed.wrapping_add(1);
        let grid = self.term_mut().grid_mut();
        grid.cursor.input_needs_wrap = false;
        if move_cursor {
            grid.cursor.point.column = Column(start.column.0.saturating_add(cols).min(columns.saturating_sub(1)));
        } else {
            grid.cursor.point = alacritty_terminal::index::Point::new(Line((start.line.0 - scrolled).max(0)), start.column);
        }
        for c in covered {
            self.kitty.note_covered(c);
        }
        if overwrote {
            self.prune_images();
        }
        id
    }

    /// Forgets images no cell shows any more, and the kitty placements that showed them.
    pub fn prune_images(&mut self) {
        self.prune_clearing(None);
    }

    /// `prune_images`, first clearing the tiles of the bitmaps in `gone` from every screen
    /// (the main one while the alternate is up, folded and porthole rows too) in the same pass
    /// that finds what is still shown. Placements that lost their bitmap go, and the relatives
    /// that go with them have their tiles cleared in a further pass.
    pub(crate) fn prune_clearing(&mut self, mut gone: Option<std::collections::HashSet<u32>>) {
        loop {
            self.prune_unused_images(gone.as_ref());
            gone = self.kitty_forget_gone_placements();
            if gone.is_none() {
                break;
            }
        }
    }

    fn prune_unused_images(&mut self, gone: Option<&std::collections::HashSet<u32>>) {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        if self.images.by_id.is_empty() {
            return;
        }
        let mut used = std::collections::HashSet::new();
        fn sweep(row: &mut alacritty_terminal::grid::Row<alacritty_terminal::term::cell::Cell>, gone: &std::collections::HashSet<u32>, used: &mut std::collections::HashSet<u32>) {
            for c in 0..row.len() {
                let cell = &mut row[Column(c)];
                if let Some(t) = cell.image() {
                    if gone.contains(&t.image) {
                        cell.set_image(None);
                    } else {
                        used.insert(t.image);
                    }
                }
            }
        }
        if let Some(gone) = gone {
            // edit_grid marks the rows, so freed tiles leave the screen on the next draw.
            let alt = self.alt_screen();
            {
                let grid = self.edit_grid();
                let top = -(grid.history_size() as i32);
                for l in top..grid.screen_lines() as i32 {
                    sweep(&mut grid[Line(l)], gone, &mut used);
                }
            }
            if alt {
                let grid = self.edit_primary_grid();
                let top = -(grid.history_size() as i32);
                for l in top..grid.screen_lines() as i32 {
                    sweep(&mut grid[Line(l)], gone, &mut used);
                }
            }
            for row in self.folds.values_mut().flatten() {
                sweep(row, gone, &mut used);
            }
            for row in self.portholes.values_mut().flat_map(|p| &mut p.saved) {
                sweep(row, gone, &mut used);
            }
        } else {
            for grid in [self.term().primary_grid(), self.term().grid()] {
                let top = -(grid.history_size() as i32);
                for l in top..grid.screen_lines() as i32 {
                    let row = &grid[Line(l)];
                    for c in 0..grid.columns() {
                        if let Some(t) = row[Column(c)].image() {
                            used.insert(t.image);
                        }
                    }
                }
            }
            // Folded and porthole-covered lines keep their images for when they come back.
            for row in self.folded_rows() {
                for c in 0..row.len() {
                    if let Some(t) = row[Column(c)].image() {
                        used.insert(t.image);
                    }
                }
            }
        }
        self.images.retain_used(&used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};

    fn picture(cols: usize, rows: usize) -> Image {
        Image { width_px: 10, height_px: 10, cols, rows, frames: vec![Frame { rgba: Arc::new(vec![0; 400]), delay_ms: 0 }], broken: false, keep_aspect: true, uid: 0, filename: None, paused: None }
    }

    fn tile(s: &Screen, line: i32, col: usize) -> Option<Tile> {
        s.term().grid()[Line(line)][Column(col)].image()
    }

    #[test]
    fn placing_an_image_writes_tiles_and_moves_the_cursor() {
        let mut s = Screen::new(20, 6);
        s.feed(b"ab");
        let id = s.place_image(picture(3, 2), true);
        assert_eq!(tile(&s, 0, 2), Some(Tile { image: id, x: 0, y: 0 }));
        assert_eq!(tile(&s, 1, 4), Some(Tile { image: id, x: 2, y: 1 }));
        assert_eq!(tile(&s, 0, 5), None);
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (1, 5));
        let mut t = Screen::new(20, 6);
        t.feed(b"ab");
        t.place_image(picture(3, 2), false);
        let c = t.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (0, 2));
    }

    #[test]
    fn an_image_at_the_bottom_scrolls_the_screen() {
        let mut s = Screen::new(20, 3);
        s.feed(b"x\r\ny\r\nz");
        let id = s.place_image(picture(2, 3), true);
        let hist = s.term().grid().history_size() as i32;
        assert_eq!(hist, 2);
        assert_eq!(tile(&s, 0, 1), Some(Tile { image: id, x: 0, y: 0 }));
        assert_eq!(tile(&s, 2, 2), Some(Tile { image: id, x: 1, y: 2 }));
    }

    #[test]
    fn image_cells_copy_as_no_text() {
        let mut s = Screen::new(20, 4);
        s.feed(b"a");
        s.place_image(picture(2, 1), true);
        s.feed(b"b");
        assert_eq!(s.line_text(0), "a  b");
    }

    #[test]
    fn text_over_an_image_erases_its_tiles() {
        let mut s = Screen::new(20, 4);
        s.place_image(picture(3, 1), true);
        s.feed(b"\r\x1b[2K");
        assert_eq!(tile(&s, 0, 1), None);
    }

    #[test]
    fn image_rows_survive_reflow() {
        let mut s = Screen::new(20, 4);
        s.feed(b"0123456789012345");
        let id = s.place_image(picture(3, 1), true);
        s.resize(10, 4);
        s.resize(20, 4);
        let found = (-(s.term().grid().history_size() as i32)..4).any(|l| (0..s.term().columns()).any(|c| tile(&s, l, c) == Some(Tile { image: id, x: 2, y: 0 })));
        assert!(found);
    }

    #[test]
    fn unused_images_are_dropped() {
        let mut s = Screen::with_scrollback(20, 4, 100);
        s.place_image(picture(2, 2), true);
        s.prune_images();
        assert_eq!(s.images.by_id.len(), 1);
        s.clear(false);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        // 2J moves the screen into the scrollback; 3J clears that.
        s.feed(b"\x1b[2J\x1b[3J");
        s.prune_images();
        assert!(s.images.by_id.is_empty());
    }

    #[test]
    fn da1_reports_sixel() {
        let mut s = Screen::new(20, 4);
        let reply = s.feed(b"\x1b[c");
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1b[?64;1;2;4;6;17;18;21;22;52c");
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn gif() -> Vec<u8> {
        use image::codecs::gif::{GifEncoder, Repeat};
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut out);
            enc.set_repeat(Repeat::Infinite).unwrap();
            for c in [0u8, 255] {
                let img = image::RgbaImage::from_pixel(4, 3, image::Rgba([c, 0, 0, 255]));
                let frame = image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(70, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        out
    }

    #[test]
    fn decodes_png_and_gif_frames() {
        let d = decode(&png(3, 2)).unwrap();
        assert_eq!((d.width, d.height, d.frames.len(), d.broken), (3, 2, 1, false));
        assert_eq!(&d.frames[0].rgba[..4], &[10, 20, 30, 255]);
        let g = decode(&gif()).unwrap();
        assert_eq!((g.width, g.height, g.frames.len()), (4, 3, 2));
        assert_eq!(g.frames[0].delay_ms, 70);
        assert_eq!(g.frames[1].rgba[0], 255);
    }

    #[test]
    fn corrupt_bytes_decode_as_broken() {
        assert!(decode(b"not an image").is_err());
        let b = broken();
        assert!(b.broken && b.width > 0 && b.frames[0].rgba.len() == (b.width * b.height * 4) as usize);
        assert!(decode(&png(MAX_SIDE + 1, 1)).is_err(), "too wide");
    }

    #[test]
    fn sizes_follow_iterm2() {
        let (cell, grid) = ((10.0, 20.0), (80, 24));
        let img = (100, 40);
        assert_eq!(size_in_cells(img, Dim::Auto, Dim::Auto, true, cell, grid, 0), (10, 2));
        assert_eq!(size_in_cells(img, Dim::Cells(5), Dim::Auto, true, cell, grid, 0), (5, 1));
        assert_eq!(size_in_cells(img, Dim::Pixels(55), Dim::Auto, true, cell, grid, 0).0, 6);
        assert_eq!(size_in_cells(img, Dim::Percent(50), Dim::Auto, true, cell, grid, 0), (40, 8));
        assert_eq!(size_in_cells(img, Dim::Cells(5), Dim::Auto, false, cell, grid, 0), (5, 2));
        assert_eq!(size_in_cells(img, Dim::Auto, Dim::Cells(4), true, cell, grid, 0), (20, 4));
        assert_eq!(size_in_cells(img, Dim::Cells(7), Dim::Cells(3), true, cell, grid, 0), (7, 3));
        assert_eq!(size_in_cells((0, 0), Dim::Auto, Dim::Auto, true, cell, grid, 0), (1, 1));
    }

    #[test]
    fn wide_images_shrink_to_the_grid() {
        assert_eq!(size_in_cells((2000, 100), Dim::Auto, Dim::Auto, true, (10.0, 20.0), (80, 24), 0), (80, 2));
        assert_eq!(size_in_cells((2000, 100), Dim::Auto, Dim::Auto, true, (10.0, 20.0), (80, 24), 30), (50, 2));
    }

    #[test]
    fn height_caps_at_255() {
        assert_eq!(size_in_cells((10, 100_000), Dim::Auto, Dim::Auto, true, (10.0, 20.0), (80, 24), 0).1, MAX_ROWS);
    }

    #[test]
    fn images_fit_a_gpu_texture() {
        assert!(decode(&png(8193, 1)).is_err(), "wider than 8192 px");
        assert!(decode(&png(8192, 1)).is_ok());
    }

    #[test]
    fn gif_frames_stop_at_the_budget() {
        // Each 4x3 frame is 48 bytes.
        let d = decode_within(&gif(), 60).unwrap();
        assert_eq!(d.frames.len(), 1);
        assert_eq!(decode_within(&gif(), 1000).unwrap().frames.len(), 2);
    }

    #[test]
    fn folded_images_are_kept() {
        let mut s = Screen::with_scrollback(20, 6, 100);
        s.feed(b"a\r\n");
        s.place_image(picture(2, 1), true);
        s.feed(b"\r\nb\r\n$ ");
        let f = s.fold(0, 1).unwrap();
        s.prune_images();
        assert!(s.unfold(f));
        assert_eq!(s.images.by_id.len(), 1);
    }

    #[test]
    fn the_image_store_has_a_budget() {
        let mut s = Screen::new(20, 6);
        s.limits.images = 1000;
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        let big = |n: usize| Image { frames: vec![Frame { rgba: Arc::new(vec![0; n]), delay_ms: 0 }], ..picture(1, 1) };
        assert_ne!(s.place_image(big(600), true), 0);
        assert_eq!(s.place_image(big(600), true), 0, "over the budget while the first still shows");
        s.feed(b"\x1b[2J\x1b[3J");
        assert_ne!(s.place_image(big(600), true), 0, "the first was dropped");
    }

    #[test]
    fn a_too_wide_image_shrinks_to_the_columns_left() {
        // Grid 80, cursor col 60, image 40 cells wide keep-aspect: width 20, height scaled by 20/40.
        assert_eq!(size_in_cells((400, 400), Dim::Cells(40), Dim::Cells(20), true, (10.0, 20.0), (80, 24), 60), (20, 10));
        // Even with preserveAspectRatio=0, shrinking to columns left scales height in proportion.
        assert_eq!(size_in_cells((200, 80), Dim::Cells(20), Dim::Cells(4), false, (10.0, 20.0), (20, 15), 10), (10, 2));
    }

    #[test]
    fn a_tall_image_capped_at_255_rows_narrows_in_proportion() {
        // 1000 rows, wide 100: rows 255, width ceil(100 * 255 / 1000) = 26.
        assert_eq!(size_in_cells((1000, 20_000), Dim::Cells(100), Dim::Cells(1000), true, (10.0, 20.0), (200, 24), 0), (26, MAX_ROWS));
        // Even with preserveAspectRatio=0, capping at 255 narrows width in proportion.
        assert_eq!(size_in_cells((100, 1020), Dim::Cells(10), Dim::Cells(510), false, (10.0, 20.0), (80, 24), 0), (5, MAX_ROWS));
    }

    #[test]
    fn the_byte_total_is_a_running_total_and_a_put_does_not_sum() {
        use crate::screen::Screen;
        let mut s = Screen::with_scrollback(20, 4, 6);
        s.set_cell_px(10, 20);
        let px = vec![5u8; 400];
        let send = |s: &mut Screen, keys: &str, data: &[u8]| {
            use base64::Engine;
            s.feed(format!("\x1b_G{keys};{}\x1b\\", base64::engine::general_purpose::STANDARD.encode(data)).as_bytes());
        };
        send(&mut s, "a=t,f=32,s=10,v=10,i=1,q=2", &px);
        FULL_SUMS.with(|c| c.set(0));
        for _ in 0..300 {
            send(&mut s, "a=p,i=1,c=1,r=1,q=2", b"");
            s.feed(b"\r\n");
        }
        assert_eq!(FULL_SUMS.with(|c| c.get()), 0, "a put sums nothing by hand");
        let check = |s: &Screen, what: &str| assert_eq!(s.images.bytes(), s.images.fresh_sum(), "{what}");
        check(&s, "after puts and scrolling");
        // Drawn over, deleted, scrolled out of the scrollback, then a reset.
        s.feed(b"\x1b[H");
        send(&mut s, "a=p,i=1,c=1,r=1,q=2", b"");
        check(&s, "after drawing over");
        send(&mut s, "a=d,d=a,q=2", b"");
        check(&s, "after delete");
        send(&mut s, "a=p,i=1,c=1,r=1,q=2", b"");
        for _ in 0..40 {
            s.feed(b"x\r\n");
        }
        s.prune_tags();
        check(&s, "after the scrollback trimmed it");
        send(&mut s, "a=p,i=1,c=1,r=1,q=2", b"");
        s.feed(b"\x1bc");
        s.prune_tags();
        check(&s, "after a reset");
        assert_eq!(s.images.bytes(), 0);
    }

    #[test]
    fn an_image_drawn_over_is_released() {
        let mut s = Screen::new(20, 6);
        let first = s.place_image(picture(3, 2), true);
        assert_eq!(s.images.by_id.len(), 1);
        s.feed(b"\x1b[H");
        let second = s.place_image(picture(4, 3), true);
        assert_eq!(s.images.by_id.len(), 1, "first image should be released immediately when drawn over");
        assert!(!s.images.by_id.contains_key(&first));
        assert!(s.images.by_id.contains_key(&second));
    }

    #[test]
    fn inline_images_survive_scrolling_into_history_until_evicted() {
        let mut s = Screen::with_scrollback(20, 4, 6);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        let id = s.place_image(picture(2, 2), true);
        // Burst of output + ED2 pushes the image into history within the 6-line scrollback.
        s.feed(b"\r\na\r\nb\r\nc\r\n\x1b[2J");
        s.prune_tags();
        assert!(s.images.by_id.contains_key(&id), "image in scrollback history must be kept");
        // Now push enough lines to evict it past the 6-line scrollback limit.
        for _ in 0..10 {
            s.feed(b"more\r\n");
        }
        s.prune_tags();
        assert!(!s.images.by_id.contains_key(&id), "image evicted past scrollback must be dropped");
    }
}
