//! The kitty graphics protocol: `ESC _ G <keys> ; <base64 payload> ESC \`. iTerm2 carries
//! transmit, display, delete, query and animation; so does Termurion.

use std::collections::HashMap;

use crate::anim_refresh::ANIMATED_IMAGE_TAG;
use crate::kitty_anim::{Animation, Change, ComposeKeys, ControlKeys, DeleteResult, FrameKeys};
use crate::screen::Screen;

/// A parsed command: its keys (one letter each) and its payload (still base64).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    pub keys: HashMap<char, String>,
    pub payload: Vec<u8>,
}

impl Command {
    pub fn char(&self, k: char, default: char) -> char {
        self.keys.get(&k).and_then(|v| v.chars().next()).unwrap_or(default)
    }

    pub fn num(&self, k: char) -> Option<u32> {
        self.keys.get(&k).and_then(|v| v.parse().ok())
    }

    pub fn signed(&self, k: char) -> Option<i32> {
        self.keys.get(&k).and_then(|v| v.parse().ok())
    }
}

/// The longest chain of relative placements kitty accepts: a placement with this many ancestors
/// is refused.
pub const MAX_PARENT_DEPTH: usize = 9;

/// Most direct placements one screen's store keeps (virtual placements have the same cap).
/// kitty sets no number, so a program putting forever without moving would grow without end.
pub const MAX_DIRECT_PLACEMENTS: usize = 4096;

/// Most direct placements of one image.
pub const MAX_PLACEMENTS_PER_IMAGE: usize = 1024;

#[cfg(test)]
thread_local! {
    /// Placements read by `last_on_screen_bottom`, so a test can see a rescan per put.
    static BOTTOM_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Kitty image data kept at most (iTerm2's cache budget); the least recently displayed goes first.
pub const BUDGET: usize = 320 << 20;

#[derive(Clone, Debug)]
struct ImageMeta {
    number: Option<u32>,
    seq: u64,
    uid: u64,
    /// Sent with neither an id nor a number: no later command can name it.
    idless: bool,
    /// Sent as RGB without alpha (`f=24`).
    opaque: bool,
    /// What animation control commands set while the image had no frames.
    control: Option<ControlKeys>,
}

/// The frames of an animated image. Its entry in `Kitty::images` holds the frame it shows.
#[derive(Clone, Debug)]
struct Anim {
    animation: Animation,
    /// The index of the frame shown, which `images` holds unless `stale`.
    shown: usize,
    /// The picture is composed again before the next draw.
    stale: bool,
    /// Counts the pictures shown, so each has a texture key of its own.
    rendition: usize,
    /// Names the root frame's pixels in the save cache.
    save_key: u64,
}

/// A Kitty Unicode placeholder virtual placement (`U=1`).
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualPlacement {
    pub ref_id: u32,
    pub image_id: u32,
    pub placement_id: u32,
    /// Source crop in top-left image pixels: (x, y, width, height).
    pub source: (u32, u32, u32, u32),
    pub cols: usize,
    pub rows: usize,
    pub columns_req: Option<u32>,
    pub rows_req: Option<u32>,
    pub z_index: i32,
}

/// Where a direct kitty placement gets its top-left grid cell.
#[derive(Clone, Debug, PartialEq)]
pub enum PlacementOrigin {
    Absolute { abs_line: i64, col: i32 },
    Relative { parent_ref_id: u32, dx: i32, dy: i32 },
}

/// A direct kitty graphics placement (`a=T` or `a=p` without `U=1`).
#[derive(Clone, Debug, PartialEq)]
pub struct DirectPlacement {
    pub ref_id: u32,
    pub image_id: u32,
    pub placement_id: u32,
    pub image_seq: u64,
    pub z_index: i32,
    /// X and Y pixel offset within the placement's starting cell.
    pub pixel_offset: (u32, u32),
    pub clamped_at_put: bool,
    /// Source crop in top-left image pixels: (x, y, width, height).
    pub source_rect: (u32, u32, u32, u32),
    pub columns: Option<u32>,
    pub rows: Option<u32>,
    pub covered_cols: u32,
    pub covered_rows: u32,
    pub cursor_at_put: (i64, i32),
    pub origin: PlacementOrigin,
    pub rows_clipped_at_region_top: usize,
    pub visible_rows: Option<std::ops::Range<usize>>,
    /// Which screen holds this direct placement (false = primary, true = alternate).
    pub alt_screen: bool,
    /// `Term::alt_epoch` when created on the alternate screen (0 on primary).
    pub alt_epoch: u64,
    /// True once an alternate-screen placement moved into the primary screen's shared history.
    pub in_primary_history: bool,
}

impl DirectPlacement {
    /// First and last absolute lines covered by this placement when its origin is absolute (after clipping).
    pub fn abs_row_bounds(&self) -> Option<(i64, i64)> {
        let PlacementOrigin::Absolute { abs_line, .. } = self.origin else {
            return None;
        };
        let vis_lo = self.visible_rows.as_ref().map_or(0, |r| r.start as i64);
        let vis_hi = self.visible_rows.as_ref().map_or(self.covered_rows.max(1) as i64, |r| r.end as i64);
        Some((abs_line + vis_lo, abs_line + vis_hi.max(vis_lo + 1) - 1))
    }

    /// Shifts this placement's absolute row coordinates by `delta`.
    fn shift_by(&mut self, delta: i64) {
        self.cursor_at_put.0 += delta;
        if let PlacementOrigin::Absolute { abs_line, .. } = &mut self.origin {
            *abs_line += delta;
        }
    }

    /// Clamped X and Y offsets in pixels for `cell` (at most one less than the cell's side).
    pub fn cell_offset(&self, cell: (f32, f32)) -> (f32, f32) {
        (
            (self.pixel_offset.0 as f32).min((cell.0 - 1.0).max(0.0)),
            (self.pixel_offset.1 as f32).min((cell.1 - 1.0).max(0.0)),
        )
    }

    /// Drawn size in pixels at `cell`, matching kitty's `grman_update_layers`.
    pub fn drawn_pixel_size(&self, cell: (f32, f32)) -> (f32, f32) {
        let (ox, oy) = self.cell_offset(cell);
        let sw = self.source_rect.2 as f32;
        let sh = self.source_rect.3 as f32;
        let (w, h) = if let Some(r) = self.rows {
            let h = cell.1 * r as f32 - oy;
            let w = if let Some(c) = self.columns {
                cell.0 * c as f32 - ox
            } else if sh > 0.0 {
                h * sw / sh
            } else {
                0.0
            };
            (w, h)
        } else {
            let w = if let Some(c) = self.columns { cell.0 * c as f32 - ox } else { sw };
            let h = if sw > 0.0 { w * sh / sw } else { 0.0 };
            (w, h)
        };
        (w.max(0.0), h.max(0.0))
    }

    /// Covered `(columns, rows)` from the placement's top-left cell (`7aca7c555`).
    pub fn covered_cells(&self, cell: (f32, f32)) -> (u32, u32) {
        let cell = (cell.0.max(1.0), cell.1.max(1.0));
        let (ox, oy) = self.cell_offset(cell);
        let (ox, oy) = (ox as f64, oy as f64);
        let sw = self.source_rect.2 as f64;
        let sh = self.source_rect.3 as f64;
        let (cw, ch) = (cell.0 as f64, cell.1 as f64);
        let cols = if let Some(c) = self.columns {
            c as f64
        } else if let Some(r) = self.rows {
            if sw > 0.0 && sh > 0.0 {
                let h = (ch * r as f64 - oy).max(0.0);
                let w = h * sw / sh;
                ((ox + w) / cw).ceil()
            } else {
                0.0
            }
        } else if sw > 0.0 && sh > 0.0 {
            ((sw + ox).floor() / cw).ceil()
        } else {
            0.0
        };
        let rows = if let Some(r) = self.rows {
            r as f64
        } else if let Some(c) = self.columns {
            if sw > 0.0 && sh > 0.0 {
                let w = (cw * c as f64 - ox).max(0.0);
                let h = w * sh / sw;
                ((oy + h) / ch).ceil()
            } else {
                0.0
            }
        } else if sw > 0.0 && sh > 0.0 {
            ((sh + oy).floor() / ch).ceil()
        } else {
            0.0
        };
        (cols.clamp(0.0, u32::MAX as f64) as u32, rows.clamp(0.0, u32::MAX as f64) as u32)
    }
}

/// kitty adds at most this many blank lines to scrollback for one tall image put.
const MAX_SCROLLBACK_IMAGE_LINES: usize = 10_000;

/// Cursor movement and scrolling after a kitty image put (`7aca7c555`).
struct KittyCursorMove {
    x: usize,
    y: i32,
    line_feeds: usize,
    image_only_lines: usize,
}

impl KittyCursorMove {
    #[allow(clippy::too_many_arguments)]
    fn compute(
        cursor_x: isize,
        cursor_y: isize,
        dx: isize,
        dy: isize,
        width: isize,
        height: isize,
        scroll_top: isize,
        scroll_bottom: isize,
        origin_mode: bool,
        lines_go_to_scrollback: bool,
        scrollback_capacity: usize,
        has_row_scroll_region: bool,
    ) -> Self {
        let mut x = cursor_x.saturating_add(dx);
        let mut y = cursor_y.saturating_add(dy);
        let clamps_to_region = origin_mode && scroll_top <= y && y <= scroll_bottom;
        if x >= width {
            x = 0;
            y += 1;
        }
        let rows_to_scroll = if y > scroll_bottom { (y - scroll_bottom) as usize } else { 0 };
        let screenful = rows_to_scroll.min(height.max(0) as usize);
        let into_scrollback = if lines_go_to_scrollback {
            (rows_to_scroll - screenful).min(scrollback_capacity).min(MAX_SCROLLBACK_IMAGE_LINES)
        } else {
            0
        };
        let line_feeds = screenful + into_scrollback;
        let image_only_lines = if has_row_scroll_region {
            0
        } else {
            (rows_to_scroll - line_feeds).min(i32::MAX as usize / 2)
        };
        let top = if clamps_to_region { scroll_top } else { 0 };
        let bottom = if clamps_to_region { scroll_bottom } else { height - 1 };
        let x = x.clamp(0, (width - 1).max(0)) as usize;
        let y = y.clamp(top, bottom.max(top)) as i32;
        Self { x, y, line_feeds, image_only_lines }
    }
}

/// In-flight chunked kitty transfer (`m=1`).
#[derive(Clone, Debug)]
pub struct Pending {
    first: Command,
    decoded: Vec<u8>,
    raw_len: usize,
    /// True when a query started this upload or interrupted it with `m=1`.
    query: bool,
    /// True when the first chunk itself was `a=q`.
    started_by_query: bool,
    /// What animation control commands set during the transmission, for the image it makes.
    control: Option<ControlKeys>,
}

/// In-flight chunked animation frame (`a=f` with `m=1`): stored when its last chunk arrives.
#[derive(Clone, Debug)]
pub struct FrameLoad {
    /// The first chunk's command, whose keys describe the frame.
    first: Command,
    frame_number: u32,
    image_seq: u64,
    /// The decoded data so far (counted in the store's `held`), and the most it may be.
    data: Vec<u8>,
    capacity: usize,
}

/// Placements temporarily held off the grid while their lines are folded or inside a porthole.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedPlacements {
    pub first_line: i64,
    pub placements: Vec<DirectPlacement>,
    pub in_primary_history: bool,
}

/// Serializable snapshot of one screen's kitty image store for session restoration.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedStore {
    pub images: Vec<SavedImage>,
    pub direct_placements: Vec<DirectPlacement>,
    pub virtual_placements: Vec<VirtualPlacement>,
    pub next_id: u32,
    pub next_ref_id: u32,
    pub next_seq: u64,
}

/// Compressed pixels, shared between the save cache and a save, so a save copies none.
pub type Zlib = std::sync::Arc<[u8]>;

/// How many compressed bytes one store keeps cached between saves. An image past it is still
/// saved, only compressed again the next time.
pub const SAVE_CACHE_BYTES: usize = 64 << 20;

/// Serializable snapshot of one stored kitty image.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedImage {
    pub id: u32,
    pub number: Option<u32>,
    pub seq: u64,
    pub idless: bool,
    pub width: u32,
    pub height: u32,
    pub pixels_zlib: Zlib,
    pub indexed: Option<(Zlib, bool)>,
}

/// Deserialized kitty graphics state awaiting restoration onto a `Screen`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedGraphics {
    pub primary: Option<SavedStore>,
    pub alternate: Option<SavedStore>,
}

/// Stored kitty images and a transfer in progress.
#[derive(Clone, Debug)]
pub struct Kitty {
    /// By kitty image id: the decoded picture (width, height, RGBA) and its recency stamp.
    pub images: HashMap<u32, (u32, u32, std::sync::Arc<Vec<u8>>, u64)>,
    /// Image number (I) to the newest id Termurion gave it.
    pub numbers: HashMap<u32, u32>,
    /// Placements: kitty image id, placement id, and the placement ref id showing it.
    pub placements: Vec<(u32, u32, u32)>,
    /// Direct placements (`a=T` / `a=p` without `U=1`) with geometry, z-index and pixel offsets.
    pub direct_placements: Vec<DirectPlacement>,
    /// Relative placement parent, as the parent's `ref_id`, keyed by the child's `ref_id`. A child
    /// keeps the placement it was made against, however ids are reused later.
    placement_parents: HashMap<u32, u32>,
    /// Virtual placements (`U=1`) drawn at `U+10EEEE` placeholder cells.
    pub virtual_placements: Vec<VirtualPlacement>,
    /// The first chunk's command and accumulated data while `m=1` chunks arrive.
    pub pending: Option<Pending>,
    /// Pending chunked animation frame (`a=f` with `m=1`) waiting for its final chunk.
    pub frame_load: Option<FrameLoad>,
    /// Images with animation frames, by image id.
    anims: HashMap<u32, Anim>,
    /// Pixel bytes processed, until the screen's meter takes them.
    work: usize,
    meta: HashMap<u32, ImageMeta>,
    /// Bytes of pixels in `images`, kept as a running total.
    held: usize,
    /// How many direct placements each image has.
    placed: HashMap<u32, u32>,
    /// Id-less images with no direct placement: freed when the next transmission starts.
    idless_free: std::collections::HashSet<u32>,
    /// Images whose data a transmission under their id deleted when it started: the number and
    /// sequence they keep if the new data loads. A put names them as unable to load.
    unloaded: HashMap<u32, (Option<u32>, u64)>,
    /// A placement's image id and placement id by its ref id.
    store_pair: HashMap<u32, (u32, u32)>,
    /// The newest placement (ref id) of an image and nonzero placement id: `Some(alt)` for direct,
    /// `None` for virtual.
    by_pair: HashMap<(u32, u32, Option<bool>), u32>,
    /// Images in an indexed color format (`f=8` or `f=16`), kept so palette changes recolor them.
    indexed: HashMap<u32, IndexedPixels>,
    next_id: u32,
    next_ref_id: u32,
    arrivals: u64,
    seq: u64,
    /// Placements held by folds or portholes while their lines are collapsed.
    held_placements: HashMap<u64, SavedPlacements>,
    next_held_id: u64,
    /// Cache/transmission budget (defaults to `BUDGET`; tests may shrink it).
    pub budget: usize,
    /// Compressed pixels from the last session save, by image uid, so a save does not compress
    /// an unchanged image again.
    saved_zlib: SavedZlib,
    /// The most compressed bytes `saved_zlib` keeps (`SAVE_CACHE_BYTES`).
    save_cache_cap: usize,
}

/// Each image's compressed save bytes by its uid (a recolor or new data gets a new uid), or an
/// animation's by its root frame's `save_key`.
#[derive(Debug, Default)]
struct SavedZlib(std::sync::Mutex<HashMap<u64, Zlib>>);

impl Clone for SavedZlib {
    fn clone(&self) -> Self {
        Self(std::sync::Mutex::new(self.0.lock().map(|m| m.clone()).unwrap_or_default()))
    }
}

#[derive(Clone, Debug)]
struct IndexedPixels {
    indices: Vec<u8>,
    width: u32,
    height: u32,
    has_alpha: bool,
    palette: [u8; 768],
}

impl Default for Kitty {
    fn default() -> Self {
        Self {
            images: HashMap::new(),
            numbers: HashMap::new(),
            placements: Vec::new(),
            direct_placements: Vec::new(),
            placement_parents: HashMap::new(),
            virtual_placements: Vec::new(),
            pending: None,
            frame_load: None,
            anims: HashMap::new(),
            work: 0,
            meta: HashMap::new(),
            held: 0,
            placed: HashMap::new(),
            idless_free: Default::default(),
            unloaded: HashMap::new(),
            store_pair: HashMap::new(),
            by_pair: HashMap::new(),
            indexed: HashMap::new(),
            next_id: 0,
            next_ref_id: 0,
            arrivals: 0,
            seq: 0,
            held_placements: HashMap::new(),
            next_held_id: 0,
            budget: BUDGET,
            saved_zlib: SavedZlib::default(),
            save_cache_cap: SAVE_CACHE_BYTES,
        }
    }
}

impl Kitty {
    fn alloc_ref_id(&mut self) -> u32 {
        loop {
            self.next_ref_id = self.next_ref_id.wrapping_add(1).max(1);
            if !self.store_pair.contains_key(&self.next_ref_id) {
                return self.next_ref_id;
            }
        }
    }

    /// Records a direct placement of image `img`.
    fn add_direct_placement(&mut self, pl: DirectPlacement) {
        let (img, pid, ref_id, alt) = (pl.image_id, pl.placement_id, pl.ref_id, pl.alt_screen);
        self.placements.push((img, pid, ref_id));
        self.direct_placements.push(pl);
        *self.placed.entry(img).or_insert(0) += 1;
        self.idless_free.remove(&img);
        self.store_pair.insert(ref_id, (img, pid));
        if pid != 0 {
            self.by_pair.insert((img, pid, Some(alt)), ref_id);
        }
    }

    /// Past a cap, drops the oldest placements (and their children) down to three quarters of it,
    /// so the cost is spread over many puts. Returns true when anything was dropped.
    fn evict_over_caps(&mut self, img: u32) -> bool {
        let keep = |cap: usize| cap * 3 / 4;
        let mut first: Vec<u32> = Vec::new();
        let total = self.direct_placements.len();
        if total > MAX_DIRECT_PLACEMENTS {
            first.extend(self.direct_placements.iter().take(total - keep(MAX_DIRECT_PLACEMENTS)).map(|p| p.ref_id));
        } else if let Some(&n) = self.placed.get(&img)
            && n as usize > MAX_PLACEMENTS_PER_IMAGE
        {
            let drop = n as usize - keep(MAX_PLACEMENTS_PER_IMAGE);
            first.extend(self.direct_placements.iter().filter(|p| p.image_id == img).take(drop).map(|p| p.ref_id));
        }
        let virt = self.virtual_placements.len();
        if virt > MAX_DIRECT_PLACEMENTS {
            first.extend(self.virtual_placements.iter().take(virt - keep(MAX_DIRECT_PLACEMENTS)).map(|v| v.ref_id));
        }
        if first.is_empty() {
            return false;
        }
        let mut imgs = self.remove_with_dependents(first);
        imgs.sort_unstable();
        imgs.dedup();
        self.free_unplaced_idless(imgs);
        true
    }

    /// Records a virtual placement of image `img`.
    fn add_virtual_placement(&mut self, vp: VirtualPlacement) {
        let (img, pid, ref_id) = (vp.image_id, vp.placement_id, vp.ref_id);
        self.virtual_placements.push(vp);
        self.idless_free.remove(&img);
        self.store_pair.insert(ref_id, (img, pid));
        if pid != 0 {
            self.by_pair.insert((img, pid, None), ref_id);
        }
    }

    /// Rebinds every child referencing `old_ref` (both active and held) to `new_ref`.
    fn remap_parent(&mut self, old_ref: u32, new_ref: u32) {
        for parent in self.placement_parents.values_mut() {
            if *parent == old_ref {
                *parent = new_ref;
            }
        }
        for pl in &mut self.direct_placements {
            if let PlacementOrigin::Relative { parent_ref_id, .. } = &mut pl.origin
                && *parent_ref_id == old_ref
            {
                *parent_ref_id = new_ref;
            }
        }
        for saved in self.held_placements.values_mut() {
            for pl in &mut saved.placements {
                if let PlacementOrigin::Relative { parent_ref_id, .. } = &mut pl.origin
                    && *parent_ref_id == old_ref
                {
                    *parent_ref_id = new_ref;
                }
            }
        }
    }

    /// Forgets the placements (direct and virtual) with these ref ids.
    fn remove_placements(&mut self, gone: &std::collections::HashSet<u32>) {
        if gone.is_empty() {
            return;
        }
        let mut freed = Vec::new();
        self.placements.retain(|p| {
            if gone.contains(&p.2) {
                freed.push(p.0);
                false
            } else {
                true
            }
        });
        self.direct_placements.retain(|p| !gone.contains(&p.ref_id));
        self.virtual_placements.retain(|vp| !gone.contains(&vp.ref_id));
        for img in freed {
            if let Some(n) = self.placed.get_mut(&img) {
                *n -= 1;
                if *n == 0 {
                    self.placed.remove(&img);
                    if self.meta.get(&img).is_some_and(|m| m.idless) {
                        self.idless_free.insert(img);
                    }
                }
            }
        }
        self.placement_parents.retain(|child, _| !gone.contains(child));
        self.by_pair.retain(|_, ref_id| !gone.contains(ref_id));
        for ref_id in gone {
            self.store_pair.remove(ref_id);
        }
    }

    /// Frees the stored picture under `id`. Its placements are the caller's business.
    fn free_image(&mut self, id: u32) {
        if let Some(img) = self.images.remove(&id) {
            self.held -= img.2.len();
        }
        self.meta.remove(&id);
        self.idless_free.remove(&id);
        if let Some(idx) = self.indexed.remove(&id) {
            self.held -= idx.indices.len();
        }
        if let Some(a) = self.anims.remove(&id) {
            self.held -= a.animation.bytes();
        }
        self.drop_held_where(|pl| pl.image_id == id);
    }

    /// Abandons a chunked animation frame, and lets go of the bytes it held.
    pub(crate) fn drop_frame_load(&mut self) -> Option<FrameLoad> {
        let load = self.frame_load.take()?;
        self.held -= load.data.len();
        Some(load)
    }

    fn keep_frame_load(&mut self, load: FrameLoad) {
        self.held += load.data.len();
        self.frame_load = Some(load);
    }

    /// Frees images other than `keep` until the store fits its budget, and returns them. Their
    /// placements are the caller's business.
    fn evict_to_budget(&mut self, keep: u32) -> Vec<u32> {
        let mut gone = Vec::new();
        if self.held <= self.budget {
            return gone;
        }
        // As kitty does over its quota, images with no placement go first, even ones with an id.
        let mut free: Vec<(u64, u32)> = self
            .images
            .iter()
            .filter(|(i, _)| **i != keep && !self.has_any_placement(**i))
            .map(|(i, img)| (img.3, *i))
            .collect();
        free.sort_unstable();
        for (_, i) in free {
            self.free_image(i);
            gone.push(i);
        }
        // Then the least recently displayed, oldest first, until the rest fits.
        if self.held > self.budget {
            let mut rest: Vec<(u64, u32)> = self.images.iter().filter(|(i, _)| **i != keep).map(|(i, img)| (img.3, *i)).collect();
            rest.sort_unstable();
            for (_, i) in rest {
                if self.held <= self.budget {
                    break;
                }
                self.free_image(i);
                gone.push(i);
            }
        }
        gone
    }

    /// The number of frames of image `id`, its root frame included.
    fn frame_count(&self, id: u32) -> usize {
        self.anims.get(&id).map_or(1, |a| a.animation.frames().len())
    }

    /// The most image `id`'s frames may hold: they share the budget with its picture, and with
    /// a chunked frame still arriving.
    fn frame_byte_limit(&self, id: u32) -> usize {
        let arriving = self.frame_load.as_ref().map_or(0, |l| l.data.len());
        self.budget.saturating_sub(self.images.get(&id).map_or(0, |i| i.2.len())).saturating_sub(arriving)
    }

    /// Runs `f` on image `id`'s animation, or on a new one made from its picture, which is kept
    /// only when `f` succeeds, so a failed command leaves the image as it was. None when a copy of
    /// the picture has no room.
    fn with_animation(&mut self, id: u32, now: f64, f: impl FnOnce(&mut Animation, usize) -> Result<Change, String>) -> Option<Result<Change, String>> {
        let limit = self.frame_byte_limit(id);
        if let Some(a) = self.anims.get_mut(&id) {
            let before = (a.animation.bytes(), a.animation.frames().len());
            let result = f(&mut a.animation, limit);
            self.held = self.held - before.0 + a.animation.bytes();
            self.work += a.animation.take_work();
            // A new frame changes no picture; anything else may.
            a.stale |= result.is_ok() && a.animation.frames().len() == before.1;
            return Some(result);
        }
        let (w, h, pixels, _) = self.images.get(&id)?;
        // Checked before the copy is made.
        if pixels.len().checked_add(crate::kitty_anim::FRAME_OVERHEAD)? > limit {
            return None;
        }
        let meta = self.meta.get(&id)?;
        let mut animation = Animation::new(pixels.to_vec(), *w, *h, meta.opaque, limit)?;
        if let Some(keys) = meta.control {
            animation.control(&keys, now);
        }
        let result = f(&mut animation, limit);
        // The root frame's copy, and what the command did.
        self.work += pixels.len() + animation.take_work();
        if result.is_ok() {
            self.held += animation.bytes();
            let save_key = crate::images::next_uid();
            let stale = animation.frames().len() == 1;
            self.anims.insert(id, Anim { animation, shown: 0, stale, rendition: 0, save_key });
            if let Some(m) = self.meta.get_mut(&id) {
                m.control = None;
                m.uid |= ANIMATED_IMAGE_TAG;
            }
        }
        Some(result)
    }

    /// Shows image `id`'s current frame from the next draw on.
    fn show_current_frame(&mut self, id: u32) {
        if let Some(a) = self.anims.get_mut(&id) {
            a.shown = a.animation.current();
            a.stale = true;
        }
    }

    /// Composes the pictures that changed, of the images something shows. A frame that cannot be
    /// composed leaves the last picture, as in kitty.
    fn refresh_pictures(&mut self) {
        let due: Vec<u32> = self.anims.iter().filter(|(_, a)| a.stale).map(|(&id, _)| id).filter(|&id| self.has_any_placement(id)).collect();
        for id in due {
            let Some(a) = self.anims.get_mut(&id) else { continue };
            a.stale = false;
            let Some(canvas) = a.animation.canvas(a.shown) else { continue };
            let Some(entry) = self.images.get_mut(&id) else { continue };
            entry.2 = std::sync::Arc::new(canvas.pixels.into_owned());
            a.rendition = a.rendition.wrapping_add(1);
        }
    }

    /// Moves the animations of the drawn images to the frame due at `now`. True when one is to
    /// be drawn anew.
    fn advance(&mut self, drawn: &[u64], now: f64, next: &mut Option<f64>) -> bool {
        let mut changed = false;
        for (id, a) in &mut self.anims {
            if !self.meta.get(id).is_some_and(|m| drawn.binary_search(&m.uid).is_ok()) {
                continue;
            }
            if a.animation.advance(now) && a.animation.current() != a.shown {
                a.shown = a.animation.current();
                a.stale = true;
                changed = true;
            }
            if let Some(due) = a.animation.next_due() {
                *next = Some(next.map_or(due, |n| n.min(due)));
            }
        }
        changed
    }

    /// Clears every stored image, placement, transfer, and held set while keeping the budget.
    pub fn clear_all(&mut self) {
        let budget = self.budget;
        *self = Self { budget, ..Self::default() };
    }

    /// Whether any active, virtual, or fold-held placement currently references `image_id`.
    fn has_any_placement(&self, image_id: u32) -> bool {
        self.placed.contains_key(&image_id)
            || self.virtual_placements.iter().any(|vp| vp.image_id == image_id)
            || self.held_placements.values().any(|s| s.placements.iter().any(|pl| pl.image_id == image_id))
    }

    /// Removes held placements matching `pred` from all live held sets and returns them.
    fn drop_held_where(&mut self, mut pred: impl FnMut(&DirectPlacement) -> bool) -> Vec<DirectPlacement> {
        let mut dropped = Vec::new();
        for saved in self.held_placements.values_mut() {
            let mut kept = Vec::with_capacity(saved.placements.len());
            for pl in saved.placements.drain(..) {
                if pred(&pl) {
                    dropped.push(pl);
                } else {
                    kept.push(pl);
                }
            }
            saved.placements = kept;
        }
        self.held_placements.retain(|_, s| !s.placements.is_empty());
        dropped
    }

    /// Finds `first` and every active placement transitively relative to them.
    fn with_dependents(&self, first: impl IntoIterator<Item = u32>) -> std::collections::HashSet<u32> {
        let mut gone = std::collections::HashSet::new();
        let mut stack: Vec<u32> = first.into_iter().collect();
        if stack.is_empty() {
            return gone;
        }
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&child, &parent) in &self.placement_parents {
            children.entry(parent).or_default().push(child);
        }
        while let Some(sid) = stack.pop() {
            if gone.insert(sid)
                && let Some(kids) = children.get(&sid)
            {
                stack.extend(kids.iter().copied());
            }
        }
        gone
    }

    /// Removes `first` and all dependents from active placements, returning affected image ids.
    fn remove_with_dependents(&mut self, first: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let gone = self.with_dependents(first);
        if gone.is_empty() {
            return Vec::new();
        }
        let mut imgs = Vec::new();
        for rid in &gone {
            if let Some(&(img, _)) = self.store_pair.get(rid) {
                imgs.push(img);
            }
        }
        self.remove_placements(&gone);
        imgs
    }

    /// Frees id-less images among `candidates` that no longer have any active, virtual, or held placement.
    fn free_unplaced_idless(&mut self, candidates: impl IntoIterator<Item = u32>) {
        let mut freed = false;
        for cid in candidates {
            if self.meta.get(&cid).is_some_and(|m| m.idless) && !self.has_any_placement(cid) && self.images.contains_key(&cid) {
                self.free_image(cid);
                freed = true;
            }
        }
        if freed {
            sync_numbers(self);
        }
    }

    /// Frees every stored image left with no active, virtual, or held placement (`ED 2` / `1049h`).
    fn free_all_unplaced(&mut self) {
        let unplaced: Vec<u32> = self.images.keys().copied().filter(|&id| !self.has_any_placement(id)).collect();
        for id in &unplaced {
            self.free_image(*id);
        }
        self.idless_free.clear();
        self.unloaded.clear();
        if !unplaced.is_empty() {
            sync_numbers(self);
        }
    }

    /// Resolves `(top_abs, bot_abs)` for every placement anchored to an `Absolute` root (active or held).
    fn resolved_row_bounds(&self, in_primary_history: Option<bool>) -> HashMap<u32, (i64, i64)> {
        let mut by_ref: HashMap<u32, &DirectPlacement> = HashMap::new();
        for pl in &self.direct_placements {
            by_ref.insert(pl.ref_id, pl);
        }
        for saved in self.held_placements.values() {
            for pl in &saved.placements {
                by_ref.entry(pl.ref_id).or_insert(pl);
            }
        }
        let mut out = HashMap::new();
        for pl in &self.direct_placements {
            if in_primary_history.is_some_and(|h| pl.in_primary_history != h) {
                continue;
            }
            let mut cur = pl;
            let mut dy = 0i64;
            let mut steps = 0usize;
            let root_abs = loop {
                match cur.origin {
                    PlacementOrigin::Absolute { abs_line, .. } => break Some(abs_line),
                    PlacementOrigin::Relative { parent_ref_id, dy: pdy, .. } => {
                        if steps >= MAX_PARENT_DEPTH {
                            break None;
                        }
                        steps += 1;
                        dy += i64::from(pdy);
                        let Some(&parent) = by_ref.get(&parent_ref_id) else { break None };
                        cur = parent;
                    }
                }
            };
            if let Some(base) = root_abs {
                if steps > 0 {
                    dy += cur.rows_clipped_at_region_top as i64;
                }
                let vis_lo = pl.visible_rows.as_ref().map_or(0, |r| r.start as i64);
                let vis_hi = pl.visible_rows.as_ref().map_or(pl.covered_rows.max(1) as i64, |r| r.end as i64);
                let top = base + dy + vis_lo;
                let bot = base + dy + vis_hi.max(vis_lo + 1) - 1;
                out.insert(pl.ref_id, (top, bot));
            }
        }
        out
    }

    /// Deletes non-virtual on-screen placements (`own_bottom >= screen_top`, `!in_primary_history`)
    /// and frees every image left with no placements.
    pub fn clear_on_screen_only(&mut self, screen_top: i64) {
        let refs: Vec<u32> = if screen_top == i64::MIN {
            self.direct_placements
                .iter()
                .filter(|pl| !pl.in_primary_history)
                .map(|pl| pl.ref_id)
                .collect()
        } else {
            let bounds = self.resolved_row_bounds(Some(false));
            self.direct_placements
                .iter()
                .filter(|pl| !pl.in_primary_history && bounds.get(&pl.ref_id).is_some_and(|&(_, bot)| bot >= screen_top))
                .map(|pl| pl.ref_id)
                .collect()
        };
        self.remove_with_dependents(refs);
        self.free_all_unplaced();
    }

    /// Removes non-virtual placements whose bottom row is at or below `line` (`!in_primary_history`)
    /// and frees id-less images left with no placements.
    pub fn remove_placements_ending_at_or_below(&mut self, line: i64) {
        let bounds = self.resolved_row_bounds(Some(false));
        let refs: Vec<u32> = self
            .direct_placements
            .iter()
            .filter(|pl| !pl.in_primary_history && bounds.get(&pl.ref_id).is_some_and(|&(_, bot)| bot >= line))
            .map(|pl| pl.ref_id)
            .collect();
        let imgs = self.remove_with_dependents(refs);
        self.free_unplaced_idless(imgs);
    }

    /// Handles `ED 3` (`ClearMode::Saved`): removes placements wholly in scrollback, shifts surviving
    /// placements up by `history_before`, and clips any straddling placement at the new screen top.
    pub fn clear_scrollback(&mut self, abs_base_before: i64, history_before: i64) {
        if history_before <= 0 {
            return;
        }
        let abs_base_after = abs_base_before - history_before;
        let bounds = self.resolved_row_bounds(Some(false));
        let gone: Vec<u32> = self
            .direct_placements
            .iter()
            .filter(|pl| !pl.in_primary_history && bounds.get(&pl.ref_id).is_some_and(|&(_, bot)| bot < abs_base_before))
            .map(|pl| pl.ref_id)
            .collect();
        let mut imgs = self.remove_with_dependents(gone);
        let mut clipped_away = Vec::new();
        for pl in &mut self.direct_placements {
            if pl.in_primary_history {
                continue;
            }
            pl.shift_by(-history_before);
            if let PlacementOrigin::Absolute { abs_line, .. } = pl.origin
                && abs_line < abs_base_after
            {
                let min_lo = (abs_base_after - abs_line).max(0) as usize;
                let cur_lo = pl.visible_rows.as_ref().map_or(0, |r| r.start);
                let cur_hi = pl.visible_rows.as_ref().map_or(pl.covered_rows as usize, |r| r.end);
                let new_lo = cur_lo.max(min_lo);
                if new_lo >= cur_hi {
                    clipped_away.push(pl.ref_id);
                } else {
                    pl.visible_rows = Some(new_lo..cur_hi);
                }
            }
        }
        if !clipped_away.is_empty() {
            imgs.extend(self.remove_with_dependents(clipped_away));
        }
        for saved in self.held_placements.values_mut() {
            if !saved.in_primary_history && saved.first_line >= abs_base_before {
                saved.first_line -= history_before;
                for pl in &mut saved.placements {
                    pl.shift_by(-history_before);
                }
            }
        }
        self.free_unplaced_idless(imgs);
    }

    /// Removes all alternate-screen placements that had been spliced into primary scrollback (`ED 3` on primary).
    pub fn clear_primary_history_placements(&mut self) {
        let gone: Vec<u32> = self
            .direct_placements
            .iter()
            .filter(|pl| pl.in_primary_history)
            .map(|pl| pl.ref_id)
            .collect();
        let mut imgs = self.remove_with_dependents(gone);
        let held_gone: Vec<u64> = self
            .held_placements
            .iter()
            .filter(|(_, s)| s.in_primary_history)
            .map(|(&id, _)| id)
            .collect();
        for id in held_gone {
            if let Some(s) = self.held_placements.remove(&id) {
                imgs.extend(s.placements.into_iter().map(|p| p.image_id));
            }
        }
        self.free_unplaced_idless(imgs);
    }

    /// Converts alternate-screen placements in `alt_grid`'s history into `in_primary_history`
    /// coordinates when leaving the alternate screen (`ExitedAlt`).
    pub fn move_alt_history_to_primary(&mut self, alt_dropped_before: u64, alt_abs_base_before: i64, primary_abs_base: i64) {
        let shift_by = primary_abs_base - alt_dropped_before as i64;
        let mut moved_refs = std::collections::HashSet::new();
        for pl in &mut self.direct_placements {
            if pl.in_primary_history {
                continue;
            }
            if let PlacementOrigin::Absolute { abs_line, .. } = pl.origin
                && let Some((top, bot)) = pl.abs_row_bounds()
            {
                if top < alt_abs_base_before {
                    if bot >= alt_abs_base_before {
                        let cur_lo = pl.visible_rows.as_ref().map_or(0, |r| r.start);
                        let new_hi = (alt_abs_base_before - abs_line).max(0) as usize;
                        if new_hi <= cur_lo {
                            continue;
                        }
                        pl.visible_rows = Some(cur_lo..new_hi);
                    }
                    pl.in_primary_history = true;
                    pl.shift_by(shift_by);
                    moved_refs.insert(pl.ref_id);
                }
            }
        }
        if !moved_refs.is_empty() {
            // Relative children whose anchor moved into primary history move along.
            let mut changed = true;
            while changed {
                changed = false;
                for pl in &mut self.direct_placements {
                    if pl.in_primary_history {
                        continue;
                    }
                    if let PlacementOrigin::Relative { parent_ref_id, .. } = pl.origin
                        && moved_refs.contains(&parent_ref_id)
                    {
                        pl.in_primary_history = true;
                        pl.shift_by(shift_by);
                        moved_refs.insert(pl.ref_id);
                        changed = true;
                    }
                }
            }
        }
    }

    /// Takes placements starting in `start_abs..end_abs` into a fold/porthole hold set, shifting
    /// placements before `start_abs` by `pad` and placements at or after `end_abs` by `delta + pad`.
    pub fn lines_replaced(
        &mut self,
        start_abs: i64,
        end_abs: i64,
        added: i64,
        pad: i64,
        in_primary_history_only: bool,
    ) -> Option<u64> {
        if end_abs <= start_abs {
            return None;
        }
        let delta = added - (end_abs - start_abs);
        let bounds = self.resolved_row_bounds(in_primary_history_only.then_some(true));
        let mut taken = Vec::new();
        let mut taken_refs = std::collections::HashSet::new();
        for pl in &mut self.direct_placements {
            if in_primary_history_only && !pl.in_primary_history {
                continue;
            }
            let Some(&(first_row, _)) = bounds.get(&pl.ref_id) else { continue };
            if (start_abs..end_abs).contains(&first_row) {
                taken_refs.insert(pl.ref_id);
                taken.push(pl.clone());
            } else if first_row >= end_abs {
                pl.shift_by(delta + pad);
            } else if pad != 0 {
                pl.shift_by(pad);
            }
        }
        for saved in self.held_placements.values_mut() {
            if in_primary_history_only && !saved.in_primary_history {
                continue;
            }
            if saved.first_line >= end_abs {
                saved.first_line += delta + pad;
                for pl in &mut saved.placements {
                    pl.shift_by(delta + pad);
                }
            } else if pad != 0 && saved.first_line < start_abs {
                saved.first_line += pad;
                for pl in &mut saved.placements {
                    pl.shift_by(pad);
                }
            }
        }
        if taken.is_empty() {
            return None;
        }
        // Remove taken placements from active tables without removing external children's
        // `placement_parents` links or freeing images.
        self.placements.retain(|p| !taken_refs.contains(&p.2));
        self.direct_placements.retain(|p| !taken_refs.contains(&p.ref_id));
        for pl in &taken {
            if let Some(n) = self.placed.get_mut(&pl.image_id) {
                *n -= 1;
                if *n == 0 {
                    self.placed.remove(&pl.image_id);
                }
            }
            self.store_pair.remove(&pl.ref_id);
        }
        self.by_pair.retain(|_, rid| !taken_refs.contains(rid));
        self.next_held_id += 1;
        let id = self.next_held_id;
        self.held_placements.insert(
            id,
            SavedPlacements { first_line: start_abs, placements: taken, in_primary_history: in_primary_history_only },
        );
        Some(id)
    }

    /// Restores placements previously held by `lines_replaced` when their lines return at `at_line`.
    pub fn restore_held(&mut self, held_id: u64, at_line: i64, cell_px: (u16, u16)) {
        let Some(saved) = self.held_placements.remove(&held_id) else {
            return;
        };
        let shift_by = at_line - saved.first_line;
        for mut pl in saved.placements {
            if !self.images.contains_key(&pl.image_id) || self.store_pair.contains_key(&pl.ref_id) {
                continue;
            }
            pl.shift_by(shift_by);
            if cell_px.0 > 0 && cell_px.1 > 0 {
                pl.pixel_offset.0 = pl.pixel_offset.0.min(u32::from(cell_px.0) - 1);
                pl.pixel_offset.1 = pl.pixel_offset.1.min(u32::from(cell_px.1) - 1);
                let (cc, cr) = pl.covered_cells((f32::from(cell_px.0), f32::from(cell_px.1)));
                pl.covered_cols = cc;
                pl.covered_rows = cr;
            }
            if let PlacementOrigin::Relative { parent_ref_id, .. } = pl.origin {
                self.placement_parents.insert(pl.ref_id, parent_ref_id);
            }
            self.add_direct_placement(pl);
        }
    }

    /// Permanently discards a held placement set (e.g. when a fold scrolls out of history),
    /// freeing any id-less images left with no placements.
    pub fn release_held(&mut self, held_id: u64) {
        let Some(saved) = self.held_placements.remove(&held_id) else {
            return;
        };
        let imgs: Vec<u32> = saved.placements.into_iter().map(|p| p.image_id).collect();
        self.free_unplaced_idless(imgs);
    }

    /// Last absolute line covered on screen (`>= abs_base`) by a non-virtual, non-relative-to-virtual
    /// placement, or `-1` if none.
    pub fn last_on_screen_bottom(&self, abs_base: i64) -> i64 {
        let mut max_bot = -1i64;
        #[cfg(test)]
        BOTTOM_SCANS.with(|c| c.set(c.get() + self.direct_placements.len()));
        for pl in &self.direct_placements {
            if pl.in_primary_history {
                continue;
            }
            let PlacementOrigin::Absolute { abs_line, .. } = pl.origin else { continue };
            let vis_hi = pl.visible_rows.as_ref().map_or(pl.covered_rows.max(1) as i64, |r| r.end as i64);
            let bot = abs_line + vis_hi - 1;
            if bot >= abs_base {
                max_bot = max_bot.max(bot);
            }
        }
        max_bot
    }

    /// Recomputes cell counts after a cell-size change while keeping placements at their cells.
    pub fn recompute_cell_px(&mut self, cell_px: (u16, u16)) {
        if cell_px.0 == 0 || cell_px.1 == 0 {
            return;
        }
        let cell = (f32::from(cell_px.0), f32::from(cell_px.1));
        for pl in &mut self.direct_placements {
            let (cc, cr) = pl.covered_cells(cell);
            pl.covered_cols = cc;
            pl.covered_rows = cr;
        }
        for vp in &mut self.virtual_placements {
            if let Some((w, h, _, _)) = self.images.get(&vp.image_id) {
                vp.cols = vp.columns_req.map_or_else(|| (*w as usize).div_ceil(cell_px.0 as usize).max(1), |v| v as usize);
                vp.rows = vp.rows_req.map_or_else(|| (*h as usize).div_ceil(cell_px.1 as usize).max(1), |v| v as usize);
            }
        }
    }

    /// Marks `id` as most recently displayed so it outlives older unused images.
    pub fn touch(&mut self, id: u32) {
        if let Some(entry) = self.images.get_mut(&id) {
            self.arrivals += 1;
            entry.3 = self.arrivals;
        }
    }

    /// Returns the newest virtual placement matching `(image_id, placement_id)`.
    pub fn virtual_placement(&self, image_id: u32, placement_id: u32) -> Option<&VirtualPlacement> {
        if placement_id != 0 {
            self.virtual_placements.iter().rev().find(|vp| vp.image_id == image_id && vp.placement_id == placement_id)
        } else {
            self.virtual_placements.iter().rev().find(|vp| vp.image_id == image_id)
        }
    }

    /// Returns `(width, height, rgba, texture key)` for a stored kitty image without altering LRU
    /// order. An animated image keeps its id and counts its pictures.
    pub fn image_entry(&self, id: u32) -> Option<(u32, u32, &std::sync::Arc<Vec<u8>>, (u64, usize))> {
        let img = self.images.get(&id)?;
        let uid = self.meta.get(&id).map_or(0, |m| m.uid);
        Some((img.0, img.1, &img.2, (uid, self.anims.get(&id).map_or(0, |a| a.rendition))))
    }

    /// Resolves a direct placement's top-left cell `(abs_line, col)`, or `None` when unresolvable
    /// or anchored to a virtual placement without visible placeholders.
    fn resolve_direct_cell<'a>(
        &self,
        pl: &'a DirectPlacement,
        by_ref: &HashMap<u32, &'a DirectPlacement>,
        virt_by_ref: &HashMap<u32, &'a VirtualPlacement>,
        anchors: Option<&HashMap<(u32, u32), (i64, i32)>>,
    ) -> Option<(i64, i64)> {
        let mut cur = pl;
        let mut dx = 0i64;
        let mut dy = 0i64;
        let mut steps = 0usize;
        while let PlacementOrigin::Relative { parent_ref_id, dx: pdx, dy: pdy } = cur.origin {
            if steps >= MAX_PARENT_DEPTH {
                return None;
            }
            steps += 1;
            dx += i64::from(pdx);
            dy += i64::from(pdy);
            if let Some(&parent) = by_ref.get(&parent_ref_id) {
                cur = parent;
            } else if let Some(&vp) = virt_by_ref.get(&parent_ref_id) {
                let &(anchor_line, anchor_col) = anchors?.get(&(vp.image_id, vp.placement_id))?;
                return Some((anchor_line + dy, i64::from(anchor_col) + dx));
            } else {
                return None;
            }
        }
        let PlacementOrigin::Absolute { abs_line, col } = cur.origin else {
            return None;
        };
        if steps > 0 {
            dy += cur.rows_clipped_at_region_top as i64;
        }
        Some((abs_line + dy, i64::from(col) + dx))
    }

    /// Emits `ImageQuad`s for drawable direct kitty placements in `(below, under, over)` layer order,
    /// sorted bottom-to-top by `(z_index, image_seq, ref_id)` (`7aca7c555`).
    /// When `history_cutoff_abs` is `Some(top)`, emits only `in_primary_history` placements clipped at `top`.
    pub fn direct_quads(
        &self,
        first_visible_abs_line: i64,
        pane_rect: crate::layout::Rect,
        cell: (f32, f32),
        anchors: &HashMap<(u32, u32), (i64, i32)>,
    ) -> (Vec<crate::scene::ImageQuad>, Vec<crate::scene::ImageQuad>, Vec<crate::scene::ImageQuad>) {
        self.direct_quads_filtered(false, None, first_visible_abs_line, pane_rect, cell, Some(anchors))
    }

    /// Emits `ImageQuad`s for alternate-screen placements in the primary scrollback above `primary_abs_base`.
    pub fn history_direct_quads(
        &self,
        primary_abs_base: i64,
        first_visible_abs_line: i64,
        pane_rect: crate::layout::Rect,
        cell: (f32, f32),
    ) -> (Vec<crate::scene::ImageQuad>, Vec<crate::scene::ImageQuad>, Vec<crate::scene::ImageQuad>) {
        self.direct_quads_filtered(true, Some(primary_abs_base), first_visible_abs_line, pane_rect, cell, None)
    }

    fn direct_quads_filtered(
        &self,
        in_primary_history: bool,
        max_abs_line: Option<i64>,
        first_visible_abs_line: i64,
        pane_rect: crate::layout::Rect,
        cell: (f32, f32),
        anchors: Option<&HashMap<(u32, u32), (i64, i32)>>,
    ) -> (Vec<crate::scene::ImageQuad>, Vec<crate::scene::ImageQuad>, Vec<crate::scene::ImageQuad>) {
        if self.direct_placements.is_empty() || cell.0 <= 0.0 || cell.1 <= 0.0 || pane_rect.w <= 0.0 || pane_rect.h <= 0.0 {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        let by_ref: HashMap<u32, &DirectPlacement> = self
            .direct_placements
            .iter()
            .filter(|p| p.in_primary_history == in_primary_history)
            .map(|p| (p.ref_id, p))
            .collect();
        let virt_by_ref: HashMap<u32, &VirtualPlacement> = self.virtual_placements.iter().map(|v| (v.ref_id, v)).collect();
        let mut sorted: Vec<&DirectPlacement> = self
            .direct_placements
            .iter()
            .filter(|p| p.in_primary_history == in_primary_history)
            .collect();
        sorted.sort_unstable_by_key(|p| (p.z_index, p.image_seq, p.ref_id));
        let (mut below, mut under, mut over) = (Vec::new(), Vec::new(), Vec::new());
        for pl in sorted {
            if pl.source_rect.2 == 0 || pl.source_rect.3 == 0 {
                continue;
            }
            let Some((abs_line, col)) = self.resolve_direct_cell(pl, &by_ref, &virt_by_ref, anchors) else {
                continue;
            };
            let (dw, dh) = pl.drawn_pixel_size(cell);
            if dw <= 0.0 || dh <= 0.0 {
                continue;
            }
            let Some((img_w, img_h, pixels, key)) = self.image_entry(pl.image_id) else {
                continue;
            };
            if img_w == 0 || img_h == 0 {
                continue;
            }
            let (ox, oy) = pl.cell_offset(cell);
            let dest = crate::layout::Rect {
                x: pane_rect.x + col as f32 * cell.0 + ox,
                y: pane_rect.y + (abs_line - first_visible_abs_line) as f32 * cell.1 + oy,
                w: dw,
                h: dh,
            };
            let (sx, sy, sw, sh) = pl.source_rect;
            let (iw, ih) = (img_w as f32, img_h as f32);
            let x_end = sx.saturating_add(sw).min(img_w);
            let y_end = sy.saturating_add(sh).min(img_h);
            let uv = [sx.min(img_w) as f32 / iw, sy.min(img_h) as f32 / ih, x_end as f32 / iw, y_end as f32 / ih];
            let (clip_x0, mut clip_y0) = (pane_rect.x, pane_rect.y);
            let (clip_x1, mut clip_y1) = (pane_rect.x + pane_rect.w, pane_rect.y + pane_rect.h);
            if let Some(max_line) = max_abs_line {
                clip_y1 = clip_y1.min(pane_rect.y + (max_line - first_visible_abs_line) as f32 * cell.1);
            }
            if let Some(vis) = &pl.visible_rows {
                clip_y0 = clip_y0.max(pane_rect.y + (abs_line + vis.start as i64 - first_visible_abs_line) as f32 * cell.1);
                clip_y1 = clip_y1.min(pane_rect.y + (abs_line + vis.end as i64 - first_visible_abs_line) as f32 * cell.1);
            }
            let x0 = dest.x.max(clip_x0);
            let y0 = dest.y.max(clip_y0);
            let x1 = (dest.x + dest.w).min(clip_x1);
            let y1 = (dest.y + dest.h).min(clip_y1);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let rw = dest.w.max(1e-6);
            let rh = dest.h.max(1e-6);
            let clipped_uv = [
                uv[0] + (x0 - dest.x) / rw * (uv[2] - uv[0]),
                uv[1] + (y0 - dest.y) / rh * (uv[3] - uv[1]),
                uv[0] + (x1 - dest.x) / rw * (uv[2] - uv[0]),
                uv[1] + (y1 - dest.y) / rh * (uv[3] - uv[1]),
            ];
            let quad = crate::scene::ImageQuad {
                rect: crate::layout::Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 },
                uv: clipped_uv,
                key,
                pixels: pixels.clone(),
                size: (img_w, img_h),
                repeat: false,
            };
            if pl.z_index < i32::MIN / 2 {
                below.push(quad);
            } else if pl.z_index < 0 {
                under.push(quad);
            } else {
                over.push(quad);
            }
        }
        (below, under, over)
    }

    /// Shifts non-virtual placements ending at or below `screen_top` by `delta` lines (`85c707f07`).
    fn shift_placements(&mut self, in_primary_history: Option<bool>, screen_top: i64, delta: i64) {
        if delta == 0 {
            return;
        }
        let bounds = self.resolved_row_bounds(in_primary_history);
        for pl in &mut self.direct_placements {
            if in_primary_history.is_some_and(|h| pl.in_primary_history != h) {
                continue;
            }
            if bounds.get(&pl.ref_id).is_some_and(|&(_, bot)| bot >= screen_top) {
                pl.shift_by(delta);
            }
        }
        for saved in self.held_placements.values_mut() {
            if in_primary_history.is_some_and(|h| saved.in_primary_history != h) {
                continue;
            }
            if saved.first_line >= screen_top {
                saved.first_line += delta;
                for pl in &mut saved.placements {
                    pl.shift_by(delta);
                }
            }
        }
    }

    /// Shifts every non-virtual placement (and held set) by `delta`, keeping screen-relative positions
    /// across a width change (`608830078`).
    pub fn shift_all_non_virtual(&mut self, in_primary_history: Option<bool>, delta: i64) {
        if delta == 0 {
            return;
        }
        for pl in &mut self.direct_placements {
            if in_primary_history.is_some_and(|h| pl.in_primary_history != h) {
                continue;
            }
            pl.shift_by(delta);
        }
        for saved in self.held_placements.values_mut() {
            if in_primary_history.is_some_and(|h| saved.in_primary_history != h) {
                continue;
            }
            saved.first_line += delta;
            for pl in &mut saved.placements {
                pl.shift_by(delta);
            }
        }
    }

    /// Scrolls absolute placements inside `[region_top, region_bottom]` by `by` (negative scrolls up),
    /// removing dependents and id-less unplaced images for anything scrolled completely out.
    fn scroll_region(&mut self, region_top: i64, region_bottom: i64, by: i64, clips: bool) {
        if by == 0 {
            return;
        }
        let mut removed = Vec::new();
        for pl in &mut self.direct_placements {
            if pl.in_primary_history {
                continue;
            }
            let PlacementOrigin::Absolute { abs_line, .. } = &mut pl.origin else { continue };
            let vis_start = pl.visible_rows.as_ref().map_or(0, |r| r.start as i64);
            let vis_end = pl.visible_rows.as_ref().map_or(pl.covered_rows as i64, |r| r.end as i64);
            if vis_end <= vis_start {
                continue;
            }
            let p_top = *abs_line + vis_start;
            let p_bot = *abs_line + vis_end - 1;
            let overlaps = if clips {
                p_top >= region_top && p_top <= region_bottom
            } else if by > 0 {
                p_bot >= region_top && p_top <= region_bottom
            } else {
                p_bot >= region_top
            };
            if !overlaps {
                continue;
            }
            let highest_bottom = if clips || by > 0 { region_bottom } else { i64::MAX };
            let new_abs = *abs_line + by;
            let new_top = (p_top + by).max(region_top);
            let new_bot = (p_bot + by).min(highest_bottom);
            if new_top > new_bot {
                removed.push(pl.ref_id);
                continue;
            }
            *abs_line = new_abs;
            pl.cursor_at_put.0 += by;
            let lo = (new_top - new_abs).max(0) as usize;
            let hi = (new_bot - new_abs + 1).max(0) as usize;
            if clips && lo > 0 {
                pl.rows_clipped_at_region_top = lo;
            }
            if lo > 0 || hi < pl.covered_rows as usize {
                pl.visible_rows = Some(lo..hi);
            }
        }
        if !removed.is_empty() {
            let imgs = self.remove_with_dependents(removed);
            self.free_unplaced_idless(imgs);
        }
    }

    /// Encodes this store for session restoration relative to `line_offset`.
    pub fn encode_store(&self, line_offset: i64, keeps_unplaced_with_ids: bool) -> Option<SavedStore> {
        self.encode_store_with(line_offset, None, keeps_unplaced_with_ids)
    }

    /// Encodes this store using the sorted list of kept primary absolute lines from `sgr_restorable`.
    pub(crate) fn encode_store_mapped(&self, kept_abs: &[i64], fallback_offset: i64, keeps_unplaced_with_ids: bool) -> Option<SavedStore> {
        self.encode_store_with(fallback_offset, Some(kept_abs), keeps_unplaced_with_ids)
    }

    fn encode_store_with(&self, line_offset: i64, map_abs: Option<&[i64]>, keeps_unplaced_with_ids: bool) -> Option<SavedStore> {
        use std::io::Write;
        if self.images.is_empty() {
            return None;
        }
        let kept = map_abs.filter(|s| !s.is_empty());
        let first_kept = kept.map_or(line_offset, |s| s[0]);
        let map_line = |old_abs: i64| -> i64 {
            match kept {
                None => old_abs - line_offset,
                Some(s) => {
                    if old_abs < s[0] {
                        old_abs - s[0]
                    } else {
                        match s.binary_search(&old_abs) {
                            Ok(idx) => idx as i64,
                            Err(idx) => {
                                if idx == s.len() {
                                    idx as i64 + (old_abs - (*s.last().unwrap() + 1))
                                } else {
                                    idx as i64
                                }
                            }
                        }
                    }
                }
            }
        };
        let mut candidates: HashMap<u32, DirectPlacement> = HashMap::new();
        for pl in &self.direct_placements {
            if !self.images.contains_key(&pl.image_id) {
                continue;
            }
            if pl.abs_row_bounds().is_some_and(|(_, bot)| bot < first_kept) {
                continue;
            }
            candidates.insert(pl.ref_id, pl.clone());
        }
        let virt_refs: std::collections::HashSet<u32> = self
            .virtual_placements
            .iter()
            .filter(|vp| self.images.contains_key(&vp.image_id))
            .map(|vp| vp.ref_id)
            .collect();
        let parents_resolve = |pl: &DirectPlacement| -> bool {
            let mut cur = pl;
            let mut steps = 0usize;
            while let PlacementOrigin::Relative { parent_ref_id, .. } = cur.origin {
                if steps >= MAX_PARENT_DEPTH {
                    return false;
                }
                steps += 1;
                if let Some(p) = candidates.get(&parent_ref_id) {
                    cur = p;
                } else if virt_refs.contains(&parent_ref_id) {
                    return true;
                } else {
                    return false;
                }
            }
            true
        };
        let mut direct_placements = Vec::new();
        for pl in &self.direct_placements {
            if candidates.contains_key(&pl.ref_id) && parents_resolve(pl) {
                let mut saved = pl.clone();
                if let PlacementOrigin::Absolute { abs_line, .. } = pl.origin {
                    saved.shift_by(map_line(abs_line) - abs_line);
                } else {
                    saved.shift_by(map_line(pl.cursor_at_put.0) - pl.cursor_at_put.0);
                }
                direct_placements.push(saved);
            }
        }
        let virtual_placements: Vec<VirtualPlacement> = self
            .virtual_placements
            .iter()
            .filter(|vp| self.images.contains_key(&vp.image_id))
            .cloned()
            .collect();
        let mut used_images: std::collections::HashSet<u32> = direct_placements.iter().map(|p| p.image_id).collect();
        used_images.extend(virtual_placements.iter().map(|v| v.image_id));

        let mut images = Vec::new();
        let mut cache = self.saved_zlib.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh: HashMap<u64, Zlib> = HashMap::new();
        let mut fresh_bytes = 0usize;
        // In arrival order, so over the cap the same images stay cached from save to save.
        let mut order: Vec<u32> = self.images.keys().copied().collect();
        order.sort_by_key(|id| self.meta.get(id).map_or(u64::MAX, |m| m.seq));
        for id in order {
            let Some(&(width, height, ref rgba, _)) = self.images.get(&id) else { continue };
            let Some(meta) = self.meta.get(&id) else { continue };
            let keep = used_images.contains(&id) || (keeps_unplaced_with_ids && !meta.idless);
            if !keep {
                continue;
            }
            let idx = self.indexed.get(&id);
            // Only the root frame of an animation is saved.
            let anim = self.anims.get(&id);
            let key = anim.map_or(meta.uid, |a| a.save_key);
            let z = match cache.remove(&key) {
                Some(z) => z,
                None => {
                    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                    let root = anim.and_then(|a| a.animation.canvas(0));
                    let pixels = root.as_ref().map_or(&rgba[..], |c| &c.pixels[..]);
                    if enc.write_all(idx.map_or(pixels, |i| &i.indices[..])).is_err() {
                        continue;
                    }
                    let Ok(z) = enc.finish() else { continue };
                    Zlib::from(z)
                }
            };
            // Cached only within the cap, so a store of large photos does not keep a second
            // copy of them all between saves.
            if fresh_bytes + z.len() <= self.save_cache_cap {
                fresh_bytes += z.len();
                fresh.insert(key, z.clone());
            }
            let (pixels_zlib, indexed) = match idx {
                Some(i) => (Zlib::from(Vec::new()), Some((z, i.has_alpha))),
                None => (z, None),
            };
            images.push(SavedImage {
                id,
                number: meta.number,
                seq: meta.seq,
                idless: meta.idless,
                width,
                height,
                pixels_zlib,
                indexed,
            });
        }
        // Only what this save used stays cached.
        *cache = fresh;
        drop(cache);
        if images.is_empty() {
            return None;
        }
        images.sort_by_key(|img| img.seq);
        let saved_ids: std::collections::HashSet<u32> = images.iter().map(|i| i.id).collect();
        direct_placements.retain(|p| saved_ids.contains(&p.image_id));
        let virtual_placements: Vec<VirtualPlacement> = virtual_placements.into_iter().filter(|v| saved_ids.contains(&v.image_id)).collect();
        Some(SavedStore {
            images,
            direct_placements,
            virtual_placements,
            next_id: self.next_id,
            next_ref_id: self.next_ref_id,
            next_seq: self.seq,
        })
    }

    /// Restores a previously encoded store at `line_offset` using `cell_px`, `palette`, and `budget`.
    pub fn restore_store(saved: SavedStore, line_offset: i64, cell_px: (u16, u16), palette: &[u8; 768], budget: usize) -> Self {
        use std::io::Read;
        let mut k = Self { budget, ..Self::default() };
        k.next_id = saved.next_id;
        k.next_ref_id = saved.next_ref_id;
        k.seq = saved.next_seq;
        let mut seen_ids = std::collections::HashSet::new();
        for simg in saved.images {
            if simg.id == 0 || !seen_ids.insert(simg.id) {
                continue;
            }
            if simg.width == 0 || simg.height == 0 || simg.width > MAX_SIDE || simg.height > MAX_SIDE {
                continue;
            }
            let Some(pixels) = (simg.width as usize).checked_mul(simg.height as usize) else {
                continue;
            };
            let Some(rgba_bytes) = pixels.checked_mul(4) else {
                continue;
            };
            if rgba_bytes > k.budget || k.held.saturating_add(rgba_bytes) > k.budget {
                continue;
            }
            let (rgba, indexed) = if let Some((z, has_alpha)) = simg.indexed {
                let mut raw = Vec::new();
                let need = pixels * if has_alpha { 2 } else { 1 };
                if flate2::read::ZlibDecoder::new(&z[..]).take(need as u64 + 1).read_to_end(&mut raw).is_err() || raw.len() != need {
                    continue;
                }
                let rgba = indexed_to_rgba(&raw, pixels, has_alpha, palette);
                (rgba, Some(IndexedPixels { indices: raw, width: simg.width, height: simg.height, has_alpha, palette: *palette }))
            } else {
                let mut rgba = Vec::new();
                if flate2::read::ZlibDecoder::new(&simg.pixels_zlib[..]).take(rgba_bytes as u64 + 1).read_to_end(&mut rgba).is_err() || rgba.len() != rgba_bytes {
                    continue;
                }
                (rgba, None)
            };
            let index_bytes = indexed.as_ref().map_or(0, |i| i.indices.len());
            if k.held.saturating_add(rgba.len() + index_bytes) > k.budget {
                continue;
            }
            k.arrivals += 1;
            k.held += rgba.len() + index_bytes;
            k.images.insert(simg.id, (simg.width, simg.height, std::sync::Arc::new(rgba), k.arrivals));
            if let Some(idx) = indexed {
                k.indexed.insert(simg.id, idx);
            }
            k.seq = k.seq.max(simg.seq);
            k.meta.insert(simg.id, ImageMeta { number: simg.number, seq: simg.seq, uid: crate::images::next_uid(), idless: simg.idless, opaque: false, control: None });
        }
        let valid_rect = |(sx, sy, sw, sh): (u32, u32, u32, u32), img_w: u32, img_h: u32| -> bool {
            sx.checked_add(sw).is_some_and(|e| e <= img_w) && sy.checked_add(sh).is_some_and(|e| e <= img_h)
        };
        let mut used_refs = std::collections::HashSet::new();
        let mut max_ref = 0u32;
        for vp in saved.virtual_placements {
            if vp.ref_id == 0 || vp.cols == 0 || vp.rows == 0 {
                continue;
            }
            let Some(&(img_w, img_h, _, _)) = k.images.get(&vp.image_id) else {
                continue;
            };
            if !valid_rect(vp.source, img_w, img_h) || !used_refs.insert(vp.ref_id) {
                continue;
            }
            max_ref = max_ref.max(vp.ref_id);
            k.add_virtual_placement(vp);
        }
        let mut direct_candidates = Vec::new();
        let mut parents: HashMap<u32, Option<u32>> = HashMap::new();
        for pl in saved.direct_placements {
            if pl.ref_id == 0 || parents.contains_key(&pl.ref_id) || used_refs.contains(&pl.ref_id) {
                continue;
            }
            let Some(&(img_w, img_h, _, _)) = k.images.get(&pl.image_id) else {
                continue;
            };
            if !valid_rect(pl.source_rect, img_w, img_h) {
                continue;
            }
            if pl.visible_rows.as_ref().is_some_and(|r| r.start >= r.end) {
                continue;
            }
            let parent = match pl.origin {
                PlacementOrigin::Relative { parent_ref_id, .. } => Some(parent_ref_id),
                PlacementOrigin::Absolute { .. } => None,
            };
            parents.insert(pl.ref_id, parent);
            direct_candidates.push(pl);
        }
        let virt_refs: std::collections::HashSet<u32> = k.virtual_placements.iter().map(|v| v.ref_id).collect();
        for mut pl in direct_candidates {
            let mut cur_id = pl.ref_id;
            let mut steps = 0usize;
            let mut ok = true;
            while let Some(Some(parent_ref_id)) = parents.get(&cur_id).copied() {
                if steps >= MAX_PARENT_DEPTH {
                    ok = false;
                    break;
                }
                steps += 1;
                if parents.contains_key(&parent_ref_id) {
                    cur_id = parent_ref_id;
                } else if virt_refs.contains(&parent_ref_id) {
                    break;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok || !used_refs.insert(pl.ref_id) {
                continue;
            }
            pl.shift_by(line_offset);
            if cell_px.0 > 0 && cell_px.1 > 0 {
                pl.pixel_offset.0 = pl.pixel_offset.0.min(u32::from(cell_px.0) - 1);
                pl.pixel_offset.1 = pl.pixel_offset.1.min(u32::from(cell_px.1) - 1);
                let (cc, cr) = pl.covered_cells((f32::from(cell_px.0), f32::from(cell_px.1)));
                pl.covered_cols = cc;
                pl.covered_rows = cr;
                if pl.visible_rows.as_ref().is_some_and(|r| r.start >= r.end.min(cr as usize)) {
                    continue;
                }
            }
            if let PlacementOrigin::Relative { parent_ref_id, .. } = pl.origin {
                k.placement_parents.insert(pl.ref_id, parent_ref_id);
            }
            max_ref = max_ref.max(pl.ref_id);
            k.add_direct_placement(pl);
        }
        k.next_ref_id = k.next_ref_id.max(max_ref);
        sync_numbers(&mut k);
        k
    }
}

pub fn parse(body: &[u8]) -> Result<Command, String> {
    let text = String::from_utf8_lossy(body);
    let (keys, payload) = text.split_once(';').unwrap_or((&text, ""));
    let mut cmd = Command { keys: HashMap::new(), payload: payload.as_bytes().to_vec() };
    for part in keys.split(',').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').ok_or_else(|| format!("Bad key {part:?}"))?;
        let mut chars = k.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => {
                // kitty reads s and v as 32-bit unsigned ints and drops the command on overflow.
                if matches!(c, 's' | 'v') && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) && v.parse::<u32>().is_err() {
                    return Err(format!("Bad {c} {v:?}"));
                }
                cmd.keys.insert(c, v.to_string());
            }
            _ => return Err(format!("Bad key {k:?}")),
        }
    }
    if let Some(q) = cmd.keys.get(&'q') && q.parse::<u32>().is_err() {
        return Err(format!("Bad q {q:?}"));
    }
    if let Some(e) = cmd.keys.get(&'e')
        && !(e.len() == 1 && e.as_bytes()[0].is_ascii_alphabetic())
    {
        return Err(format!("Bad e {e:?}"));
    }
    Ok(cmd)
}

/// Pixels a kitty image may have on a side (kitty allows up to 10,000).
const MAX_SIDE: u32 = 10_000;
/// Largest PNG `S` value kitty accepts.
const MAX_PNG_DATA_SIZE: u32 = 400_000_000;
/// Longest file, temporary file, or shared memory name in decoded bytes.
const MAX_MEDIUM_NAME_LEN: usize = 2048;
/// A file or inflated payload may be at most the kitty cache budget (`500c4799b`).
const MAX_BYTES: u64 = BUDGET as u64;

fn b64_val(b: u8) -> u8 {
    match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => 0xFF,
    }
}

/// Decodes the base64 prefix up to the first byte outside `[A-Za-z0-9+/]`, matching kitty's
/// `base64_decode8` / iTerm2's `KittyBase64::decodedPrefix`.
fn decoded_prefix(data: &[u8]) -> Vec<u8> {
    let len = data.iter().position(|&b| b64_val(b) == 0xFF).unwrap_or(data.len());
    let whole = len / 4;
    let rem = len % 4;
    let out_len = whole * 3 + rem.saturating_sub(1);
    if out_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(out_len);
    for chunk in data[..whole * 4].chunks_exact(4) {
        let (a, b, c, d) = (b64_val(chunk[0]), b64_val(chunk[1]), b64_val(chunk[2]), b64_val(chunk[3]));
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
    }
    if rem >= 2 {
        let i = whole * 4;
        let (a, b) = (b64_val(data[i]), b64_val(data[i + 1]));
        out.push((a << 2) | (b >> 4));
        if rem == 3 {
            let c = b64_val(data[i + 2]);
            out.push((b << 4) | (c >> 2));
        }
    }
    out
}

/// Every refusal of a file gets this one answer, so answers never tell whether a file
/// exists.
fn bad_file() -> String {
    "EBADF:Failed to read image file".into()
}

/// Folders t=f never reads from, with everything inside them, as lowercase components from the
/// root (iTerm2's list, `KittyImageController.swift`). The Linux system trees (/proc, /sys, /dev)
/// (and /root, /run) are Termurion's own addition for the same reason; /System and the keychains are the Mac's.
#[cfg(unix)]
const DENIED_TREES: &[&[&str]] = &[
    &["dev"],
    &["etc"],
    &["var", "db"],
    &["var", "root"],
    #[cfg(target_os = "linux")]
    &["proc"],
    #[cfg(target_os = "linux")]
    &["sys"],
    // Linux's counterparts of /var/root and /var/db: root's home and the runtime secrets (not /run/media, below).
    #[cfg(target_os = "linux")]
    &["root"],
    #[cfg(target_os = "linux")]
    &["run"],
    #[cfg(target_os = "macos")]
    &["system"],
    #[cfg(target_os = "macos")]
    &["library", "keychains"],
];

/// Whether a t=f path, already resolved, lies in a system folder that is never read. Compares
/// whole components, ignoring case and "." (a Mac's disk is case-blind), and reads /private/etc,
/// /private/var and /private/tmp as /etc, /var and /tmp, which are links to them. Any .ssh folder
/// is refused too. Windows has its own rules, below.
#[cfg(unix)]
fn denied_path(path: &std::path::Path) -> bool {
    use std::path::Component;
    // Only for a path that is already resolved: this drops ".." instead of following it, so a caller
    // that skipped the canonical path would be told "/tmp/../etc" is "/tmp/etc".
    debug_assert!(!path.components().any(|c| c == Component::ParentDir), "denied_path wants a resolved path");
    let mut parts: Vec<String> = path.components().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_string_lossy().to_lowercase()) } else { None }).collect();
    if parts.len() > 1 && parts[0] == "private" && matches!(parts[1].as_str(), "etc" | "var" | "tmp") {
        parts.remove(0);
    }
    // /run holds secrets, but removable drives mount under /run/media/<user>/ and may show pictures.
    let removable_drive = parts.len() > 2 && parts[0] == "run" && parts[1] == "media";
    (DENIED_TREES.iter().any(|t| parts.len() >= t.len() && parts.iter().zip(t.iter()).all(|(a, b)| a == b)) && !removable_drive) || parts.iter().any(|p| p == ".ssh")
}

/// Whether `path` is the Windows config folder (`<SystemRoot>\System32\config`, where the SAM and
/// SECURITY hives live) or inside it. Plain text compare, so it runs the same on every OS: slashes
/// either way, a `\\?\` prefix, case and a trailing slash do not matter.
#[allow(dead_code)] // used on Windows and by the tests
fn in_windows_config(path: &str, system_root: &str) -> bool {
    let plain = |t: &str| t.replace('/', "\\").trim_start_matches("\\\\?\\").trim_end_matches('\\').to_lowercase();
    let folder = format!("{}\\system32\\config", plain(system_root));
    let p = plain(path);
    p == folder || p.strip_prefix(&folder).is_some_and(|rest| rest.starts_with('\\'))
}

/// Whether any component of a Windows-style path is `.ssh` (iTerm2 refuses it on every OS).
#[allow(dead_code)] // used on Windows and by the tests
fn has_ssh_component(path: &str) -> bool {
    path.split(['/', '\\']).any(|c| c.eq_ignore_ascii_case(".ssh"))
}

#[cfg(not(unix))]
fn denied_path(path: &std::path::Path) -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let text = path.to_string_lossy();
    in_windows_config(&text, &root) || has_ssh_component(&text)
}

/// The path an open file really is, where the system can say (a swapped folder cannot fool it).
#[cfg(target_os = "linux")]
fn opened_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    crate::localfs::read_link(&crate::localfs::LocalPath::judge(format!("/proc/self/fd/{}", f.as_raw_fd()))?)
}

#[cfg(target_os = "macos")]
fn opened_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let mut buf = [0u8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } != 0 {
        return None;
    }
    let len = buf.iter().position(|b| *b == 0)?;
    Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn opened_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    crate::localfs::final_path(f)
}

/// What an opened handle's own path must satisfy.
enum Rule<'a> {
    /// Not in a system folder.
    System,
    /// Inside this (canonical) temp folder, named with kitty's marker.
    Temporary(&'a std::path::Path),
}

/// Whether the path an open file reports passes `rule`. None (the system cannot say) fails.
fn handle_allowed(opened: Option<&std::path::Path>, rule: &Rule) -> bool {
    let Some(path) = opened else { return false };
    match rule {
        Rule::System => !denied_path(path),
        Rule::Temporary(tmp) => path.starts_with(tmp) && path.file_name().is_some_and(|n| n.to_string_lossy().contains("tty-graphics-protocol")),
    }
}

/// What part of a file to read, as kitty's `read_img_file` chooses it.
struct ReadSpec {
    /// `O`: where to start.
    offset: u64,
    /// `S`: how many bytes; 0 means the rest of the file.
    size: u64,
    /// The most the image can use (the data budget, or width x height x bytes for plain pixels).
    usable: u64,
    /// The data budget: a file named by t=f larger than this is refused.
    budget: u64,
}

impl ReadSpec {
    /// The whole file up to the transmission budget.
    fn whole(budget: u64) -> ReadSpec {
        ReadSpec { offset: 0, size: 0, usable: budget, budget }
    }

    /// How many bytes to read from a file of `len` bytes: S, or all that follows the offset, but no
    /// more than the image can use. The buffer is bounded before anything is read.
    fn count(&self, len: u64) -> u64 {
        let available = len.saturating_sub(self.offset);
        (if self.size != 0 { self.size } else { available }).min(self.usable).min(available)
    }
}

/// Test hooks: called with the checked path just before it is opened, and just after it is open and
/// known to be a file, so a test can change the file system at that moment. Never set in production.
#[cfg(test)]
thread_local! {
    static WILL_OPEN: std::cell::RefCell<Option<Box<dyn Fn(&std::path::Path)>>> = const { std::cell::RefCell::new(None) };
    static DID_OPEN: std::cell::RefCell<Option<Box<dyn Fn(&std::path::Path)>>> = const { std::cell::RefCell::new(None) };
}

fn will_open(_path: &std::path::Path) {
    #[cfg(test)]
    WILL_OPEN.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(_path);
        }
    });
}

fn did_open(_path: &std::path::Path) {
    #[cfg(test)]
    DID_OPEN.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(_path);
        }
    });
}

/// Opens a judged file once and reads that handle, as kitty's `read_img_file` does: the name was
/// looked at just before (`pre`: a regular file, not a link), the handle must be that same file
/// (volume and file id) and a regular file, and the part chosen by `spec` is read (a read
/// that stops short is just short data). For a file the handle's own path is checked again (a
/// temporary file must still be in the temp folder, named with the marker; a handle that cannot name
/// its path is refused), and `named` (the path as given) must still lead to the file that was
/// opened, so a folder swapped for a link or another folder after the name was checked cannot
/// reach anything else. A file named by t=f must begin with the PNG signature, read from the same
/// handle, and only then is its size held to the budget; a temporary file is
/// read up to the bound and deleted once it is known to be the right file, whether or not its data
/// turns out to be usable. Never waits on a pipe.
fn read_open(path: &crate::localfs::LocalPath, rule: &Rule, spec: &ReadSpec, named: &crate::localfs::LocalPath) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let pre = crate::localfs::lstat(path).ok()?;
    if !pre.is_file || pre.is_link {
        return None;
    }
    // No id (a system that cannot say) refuses: the same file cannot be told from another.
    let pre_id = crate::localfs::file_id(path, false)?;
    will_open(path.path());
    let mut file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            crate::localfs::open_custom(path, |o| {
                o.read(true).custom_flags(libc::O_NONBLOCK);
            })
        }
        #[cfg(not(unix))]
        {
            crate::localfs::open(path)
        }
    }
    .ok()?;
    let meta = crate::localfs::file_stat(&file).ok()?;
    if !meta.is_file || crate::localfs::file_id_of(&file) != Some(pre_id) {
        return None;
    }
    if !handle_allowed(opened_path(&file).as_deref(), rule) {
        return None;
    }
    // A temporary file is consumed once it is known to be the right one.
    let remove = matches!(rule, Rule::Temporary(_));
    did_open(path.path());
    let result = (|| {
        if matches!(rule, Rule::System) {
            // The name must still resolve to an allowed path that is the file that was opened.
            let again = crate::localfs::canonicalize(named)?;
            if denied_path(again.path()) || crate::localfs::file_id(&again, true) != Some(pre_id) {
                return None;
            }
            // Only a PNG is read, and the signature comes before the size, so a file that is not
            // one gets the same answer whatever its size (iTerm2 0ba18b4ac).
            let mut head = [0u8; PNG_SIGNATURE.len()];
            if file.read_exact(&mut head).is_err() || head != PNG_SIGNATURE {
                crate::rlog!("readFileMedium: the file is not a PNG");
                return None;
            }
            if meta.len > spec.budget {
                crate::rlog!("readFileMedium: the file is {} bytes, more than {}", meta.len, spec.budget);
                return None;
            }
        }
        let count = spec.count(meta.len);
        file.seek(SeekFrom::Start(spec.offset)).ok()?;
        let mut bytes = Vec::new();
        file.by_ref().take(count).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    })();
    drop(file);
    if remove {
        let _ = crate::localfs::remove_file(path);
    }
    result
}

/// A file a program asked Termurion to read: only a regular local file (no share, device, or
/// folder); a temporary file (`t=t`) only in the temp folder with kitty's marker in its
/// name, deleted after reading.
fn read_file(raw: &[u8], temporary: bool) -> Option<Vec<u8>> {
    read_media(raw, temporary, &ReadSpec::whole(MAX_BYTES))
}

fn read_media(raw: &[u8], temporary: bool, spec: &ReadSpec) -> Option<Vec<u8>> {
    let path = std::str::from_utf8(raw).ok()?;
    // A relative name would be resolved against Termurion's own working folder, which a program
    // cannot know (iTerm2 aff305c48). Refused before anything on disk is looked at.
    if !temporary && !std::path::Path::new(path).is_absolute() {
        crate::rlog!("readFileMedium: the path is not absolute");
        return None;
    }
    // The one judge (network and device paths, mapped and SUBST drives, links to shares).
    let path = crate::localfs::LocalPath::judge(path)?;
    let meta = crate::localfs::stat(&path).ok()?;
    if !meta.is_file {
        return None;
    }
    if temporary {
        let tmp = crate::localfs::canonicalize(&crate::localfs::LocalPath::judge(std::env::temp_dir())?)?;
        let real = crate::localfs::canonicalize(&path)?;
        let named = real.path().file_name()?.to_string_lossy().contains("tty-graphics-protocol");
        if !real.path().starts_with(tmp.path()) || !named {
            return None;
        }
        return read_open(&real, &Rule::Temporary(tmp.path()), spec, &path);
    }
    // Resolved first, so a link into a system folder is refused as the folder is.
    let real = crate::localfs::canonicalize(&path)?;
    if denied_path(real.path()) {
        return None;
    }
    read_open(&real, &Rule::System, spec, &path)
}

/// The eight bytes every PNG file begins with.
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// Whether a file transmission (t=f) asks for a whole, uncompressed PNG file: f=100, no o, and no
/// O or S. The other forms would let a program learn any file's size or show its bytes as pixels
/// (iTerm2 0ba18b4ac).
fn file_keys_allowed(cmd: &Command) -> bool {
    cmd.num('f') == Some(100) && !cmd.keys.contains_key(&'o') && cmd.num('O').unwrap_or(0) == 0 && cmd.num('S').unwrap_or(0) == 0
}

const DATA_TOO_LARGE: &str = "ENOSPC:Image data exceeds the storage quota";
const CHUNK_DATA_TOO_LARGE: &str = "EFBIG:Too much data";
const BOTH_ID_AND_NUM: &str = "EINVAL:Must not specify both image id and image number";
const FREED_IMAGE_CHUNK_ERROR: &str = "EILSEQ:More payload loading refers to non-existent image";
const NO_ROOM_NEW_FRAME: &str = "ENOSPC:Cache size exceeded cannot add new frames";
const PNG_TOO_LARGE: &str = "ENOMEM:PNG image is too large";
const TRUNCATED_PNG: &str = "EBADPNG:PNG data is truncated: not enough bytes to satisfy read request";
const NOT_ENOUGH_IMAGE_DATA: &str = "EBADPNG:Not enough image data";

fn nonzero_id(cmd: &Command) -> Option<u32> {
    cmd.num('i').filter(|&v| v != 0)
}

fn nonzero_num(cmd: &Command) -> Option<u32> {
    cmd.num('I').filter(|&v| v != 0)
}

fn resolved_frame_number(r: u32) -> u32 {
    if r == 1 { 1 } else { 2 }
}

/// The frame number an `a=f` with `r` goes to in an image of `frames` frames.
fn frame_number_in(r: u32, frames: usize) -> u32 {
    let new = u32::try_from(frames).unwrap_or(u32::MAX).saturating_add(1);
    if r == 0 || r > new { new } else { r }
}

fn control_keys(cmd: &Command) -> ControlKeys {
    ControlKeys {
        state: cmd.num('s'),
        loops: cmd.num('v'),
        current: cmd.num('c'),
        gap_frame: cmd.num('r'),
        gap: cmd.signed('z').map(i64::from),
    }
}

/// Upstream's `combined`: what to keep of the control keys for an image with no frames yet.
fn combined(earlier: Option<ControlKeys>, later: ControlKeys) -> ControlKeys {
    let earlier = earlier.unwrap_or_default();
    let sets_state = later.state.is_some_and(|s| (1..=3).contains(&s));
    let sets_root_gap = later.gap_frame == Some(1) && later.gap.is_some_and(|z| z != 0);
    ControlKeys {
        state: if sets_state { later.state } else { earlier.state },
        loops: later.loops.filter(|&v| v != 0).or(earlier.loops),
        current: None,
        gap_frame: if sets_root_gap { Some(1) } else { earlier.gap_frame },
        gap: if sets_root_gap { later.gap } else { earlier.gap },
    }
}

fn is_known_delete_letter(d: char) -> bool {
    matches!(
        d.to_ascii_lowercase(),
        'a' | 'c' | 'f' | 'i' | 'n' | 'p' | 'q' | 'r' | 'x' | 'y' | 'z'
    )
}

fn merge_chunk_q(first: &mut Command, chunk: &Command) {
    if chunk.num('q').is_some_and(|v| v != 0)
        && let Some(q) = chunk.keys.get(&'q')
    {
        first.keys.insert('q', q.clone());
    }
}

fn apply_final_chunk_keys(first: &mut Command, final_cmd: &Command) {
    if first.char('a', 't') == 't' && final_cmd.char('a', 't') == 'T' {
        first.keys.insert('a', "T".to_string());
        for k in ['c', 'r', 'x', 'y', 'w', 'h', 'p', 'C', 'U', 'P', 'Q'] {
            if let Some(v) = final_cmd.keys.get(&k) {
                first.keys.insert(k, v.clone());
            }
        }
    }
    merge_chunk_q(first, final_cmd);
}

enum FeatureRule {
    Flag(char, &'static str),
    Format(&'static [u32]),
    Unsigned(char, u32),
    One(char),
    Signed(char),
}

// Keys echoed in a feature query reply (`a=q` with `e=<action>`), in kitty's order.
// `t=s` (shared memory) is omitted because Termurion refuses `t=s` with EINVAL.
const TRANSMISSION_FEATURE_RULES: &[FeatureRule] = &[
    FeatureRule::Flag('t', "dft"),
    FeatureRule::Flag('o', "z"),
    FeatureRule::Format(&[8, 16, 24, 32, 100]),
    FeatureRule::Unsigned('s', MAX_SIDE),
    FeatureRule::Unsigned('v', MAX_SIDE),
    FeatureRule::Unsigned('S', u32::MAX),
    FeatureRule::Unsigned('O', u32::MAX),
];

const PLACEMENT_FEATURE_RULES: &[FeatureRule] = &[
    FeatureRule::Unsigned('p', u32::MAX),
    FeatureRule::Unsigned('x', u32::MAX),
    FeatureRule::Unsigned('y', u32::MAX),
    FeatureRule::Unsigned('w', u32::MAX),
    FeatureRule::Unsigned('h', u32::MAX),
    FeatureRule::Unsigned('X', u32::MAX),
    FeatureRule::Unsigned('Y', u32::MAX),
    FeatureRule::Unsigned('c', u32::MAX),
    FeatureRule::Unsigned('r', u32::MAX),
    FeatureRule::One('C'),
    FeatureRule::One('U'),
    FeatureRule::Signed('z'),
    FeatureRule::Unsigned('P', u32::MAX),
    FeatureRule::Unsigned('Q', u32::MAX),
    FeatureRule::Signed('H'),
    FeatureRule::Signed('V'),
];

const DELETION_FEATURE_RULES: &[FeatureRule] = &[
    FeatureRule::Flag('d', "aAiInNpPqQrRxXyYzZcCfF"),
    FeatureRule::Unsigned('p', u32::MAX),
    FeatureRule::Unsigned('x', u32::MAX),
    FeatureRule::Unsigned('y', u32::MAX),
    FeatureRule::Signed('z'),
];

// `t=s` is left out, and N (kitty's usage hint) has no effect here.
const FRAME_FEATURE_RULES: &[FeatureRule] = &[
    FeatureRule::Flag('t', "dft"),
    FeatureRule::Flag('o', "z"),
    FeatureRule::Format(&[24, 32, 100]),
    FeatureRule::Unsigned('s', MAX_SIDE),
    FeatureRule::Unsigned('v', MAX_SIDE),
    FeatureRule::Unsigned('S', u32::MAX),
    FeatureRule::Unsigned('O', u32::MAX),
    FeatureRule::Unsigned('x', u32::MAX),
    FeatureRule::Unsigned('y', u32::MAX),
    FeatureRule::Unsigned('c', u32::MAX),
    FeatureRule::Unsigned('r', u32::MAX),
    FeatureRule::Signed('z'),
    FeatureRule::One('X'),
    FeatureRule::Unsigned('Y', u32::MAX),
];

const CONTROL_FEATURE_RULES: &[FeatureRule] = &[
    // kitty echoes s only when it names a state.
    FeatureRule::Unsigned('s', 3),
    FeatureRule::Unsigned('v', u32::MAX),
    FeatureRule::Unsigned('r', u32::MAX),
    FeatureRule::Unsigned('c', u32::MAX),
    FeatureRule::Signed('z'),
];

const COMPOSITION_FEATURE_RULES: &[FeatureRule] = &[
    FeatureRule::Unsigned('r', u32::MAX),
    FeatureRule::Unsigned('c', u32::MAX),
    FeatureRule::Unsigned('x', u32::MAX),
    FeatureRule::Unsigned('y', u32::MAX),
    FeatureRule::Unsigned('w', u32::MAX),
    FeatureRule::Unsigned('h', u32::MAX),
    FeatureRule::Unsigned('X', u32::MAX),
    FeatureRule::Unsigned('Y', u32::MAX),
    FeatureRule::One('C'),
];

fn feature_reported_keys(cmd: &Command) -> String {
    let action = cmd.keys.get(&'e').and_then(|v| (v.len() == 1).then(|| v.as_bytes()[0] as char));
    let rules: Box<dyn Iterator<Item = &FeatureRule>> = match action {
        Some('t' | 'q') => Box::new(TRANSMISSION_FEATURE_RULES.iter()),
        Some('T') => Box::new(TRANSMISSION_FEATURE_RULES.iter().chain(PLACEMENT_FEATURE_RULES.iter())),
        Some('p') => Box::new(PLACEMENT_FEATURE_RULES.iter()),
        Some('d') => Box::new(DELETION_FEATURE_RULES.iter()),
        Some('f') => Box::new(FRAME_FEATURE_RULES.iter()),
        Some('a') => Box::new(CONTROL_FEATURE_RULES.iter()),
        Some('c') => Box::new(COMPOSITION_FEATURE_RULES.iter()),
        _ => return String::new(),
    };
    let mut out = format!(",e={}", action.unwrap());
    for rule in rules {
        match *rule {
            FeatureRule::Flag(k, allowed) => {
                if let Some(v) = cmd.keys.get(&k)
                    && v.len() == 1
                    && allowed.contains(v.as_bytes()[0] as char)
                {
                    out.push_str(&format!(",{k}={v}"));
                }
            }
            FeatureRule::Format(fmts) => {
                if let Some(f) = cmd.num('f')
                    && fmts.contains(&f)
                {
                    out.push_str(&format!(",f={f}"));
                }
            }
            FeatureRule::Unsigned(k, limit) => {
                if let Some(v) = cmd.num(k)
                    && v != 0
                    && v <= limit
                {
                    out.push_str(&format!(",{k}={v}"));
                }
            }
            FeatureRule::One(k) => {
                if cmd.num(k) == Some(1) {
                    out.push_str(&format!(",{k}=1"));
                }
            }
            FeatureRule::Signed(k) => {
                if let Some(v) = cmd.signed(k)
                    && v != 0
                {
                    out.push_str(&format!(",{k}={v}"));
                }
            }
        }
    }
    out
}

fn raw_bpp(format: u32) -> Option<usize> {
    match format {
        8 => Some(1),
        16 => Some(2),
        24 => Some(3),
        32 => Some(4),
        _ => None,
    }
}

fn format_error(cmd: &Command) -> Option<String> {
    let f = cmd.num('f').unwrap_or(32);
    match f {
        8 | 16 | 24 | 32 => {
            let (w, h) = (cmd.num('s').unwrap_or(0), cmd.num('v').unwrap_or(0));
            if w > MAX_SIDE || h > MAX_SIDE {
                Some("EINVAL:Image too large, width or height greater than 10000".into())
            } else if w == 0 || h == 0 {
                Some("EINVAL:Zero width/height not allowed".into())
            } else {
                None
            }
        }
        100 => {
            if cmd.num('S').unwrap_or(0) > MAX_PNG_DATA_SIZE {
                Some("EINVAL:PNG data size too large".into())
            } else {
                None
            }
        }
        _ => Some(format!("EINVAL:Unknown image format: {f}")),
    }
}

fn direct_data_capacity(cmd: &Command) -> Option<usize> {
    let bpp = raw_bpp(cmd.num('f').unwrap_or(32))?;
    let (w, h) = (cmd.num('s').unwrap_or(0) as usize, cmd.num('v').unwrap_or(0) as usize);
    let slack = if cmd.char('o', ' ') == 'z' { 1024 } else { 10 };
    w.checked_mul(h)?.checked_mul(bpp)?.checked_add(slack)
}

fn frame_load_start_error(cmd: &Command) -> Option<String> {
    let (w, h) = (cmd.num('s').unwrap_or(0), cmd.num('v').unwrap_or(0));
    if w > MAX_SIDE || h > MAX_SIDE {
        return Some("EINVAL:Image too large, width or height greater than 10000".into());
    }
    let f = cmd.num('f').unwrap_or(0);
    match f {
        0 | 24 | 32 => (w == 0 || h == 0).then(|| "EINVAL:Zero width/height not allowed".into()),
        100 => (cmd.num('S').unwrap_or(0) > MAX_PNG_DATA_SIZE).then(|| "EINVAL:PNG data size too large".into()),
        _ => Some(format!("EINVAL:Unknown image format: {f}")),
    }
}

fn frame_data_capacity(cmd: &Command, budget: usize) -> usize {
    let bpp = match cmd.num('f').unwrap_or(0) {
        24 => 3usize,
        0 | 32 => 4usize,
        _ => return budget,
    };
    let (w, h) = (cmd.num('s').unwrap_or(0) as usize, cmd.num('v').unwrap_or(0) as usize);
    let slack = if cmd.char('o', ' ') == 'z' { 1024 } else { 10 };
    w.checked_mul(h).and_then(|p| p.checked_mul(bpp)).and_then(|n| n.checked_add(slack)).map_or(budget, |n| n.min(budget))
}

fn sync_numbers(k: &mut Kitty) {
    k.numbers.clear();
    let mut best: HashMap<u32, (u64, u32)> = HashMap::new();
    for (&id, m) in &k.meta {
        if let Some(num) = m.number
            && k.images.contains_key(&id)
            && best.get(&num).is_none_or(|&(seq, _)| m.seq > seq)
        {
            best.insert(num, (m.seq, id));
        }
    }
    for (num, (_, id)) in best {
        k.numbers.insert(num, id);
    }
}

/// Removes direct placements whose rows scrolled past `dropped()` or whose parent chain broke.
fn forget_gone_in(k: &mut Kitty, alt_screen_store: bool, alt_now: bool, primary_oldest_abs: i64, alt_oldest_abs: i64) {
    if k.direct_placements.is_empty() {
        return;
    }
    let by_ref: HashMap<u32, &DirectPlacement> = k.direct_placements.iter().map(|p| (p.ref_id, p)).collect();
    let held_by_ref: HashMap<u32, &DirectPlacement> = k
        .held_placements
        .values()
        .flat_map(|s| s.placements.iter())
        .map(|p| (p.ref_id, p))
        .collect();
    let virt_by_ref: HashMap<u32, &VirtualPlacement> = k.virtual_placements.iter().map(|v| (v.ref_id, v)).collect();
    let mut dropped_refs = Vec::new();
    for pl in &k.direct_placements {
        if alt_screen_store && !pl.in_primary_history && !alt_now {
            dropped_refs.push(pl.ref_id);
            continue;
        }
        let oldest = if !alt_screen_store || pl.in_primary_history {
            primary_oldest_abs
        } else {
            alt_oldest_abs
        };
        match pl.origin {
            PlacementOrigin::Absolute { abs_line, .. } => {
                let vis_end = pl.visible_rows.as_ref().map_or(pl.covered_rows.max(1) as i64, |r| r.end as i64);
                let bottom_line = abs_line + vis_end - 1;
                if bottom_line < oldest {
                    dropped_refs.push(pl.ref_id);
                }
            }
            PlacementOrigin::Relative { .. } => {
                let mut cur = pl;
                let mut steps = 0usize;
                let mut ok = true;
                while let PlacementOrigin::Relative { parent_ref_id, .. } = cur.origin {
                    if steps >= MAX_PARENT_DEPTH {
                        ok = false;
                        break;
                    }
                    steps += 1;
                    if let Some(&parent) = by_ref.get(&parent_ref_id).or_else(|| held_by_ref.get(&parent_ref_id)) {
                        if parent.in_primary_history != pl.in_primary_history {
                            ok = false;
                            break;
                        }
                        cur = parent;
                    } else if virt_by_ref.contains_key(&parent_ref_id) {
                        break;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    dropped_refs.push(pl.ref_id);
                }
            }
        }
    }
    if dropped_refs.is_empty() {
        return;
    }
    let imgs = k.remove_with_dependents(dropped_refs);
    k.free_unplaced_idless(imgs);
}

fn png_is_too_large(bytes: &[u8]) -> bool {
    if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    w > MAX_SIDE || h > MAX_SIDE
}

fn png_inflated_image_size(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 29 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
    let bit_depth = bytes[24] as usize;
    let channels = match bytes[25] {
        0 | 3 => 1usize,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    if w == 0 || h == 0 || w > MAX_SIDE as usize || h > MAX_SIDE as usize || !matches!(bit_depth, 1 | 2 | 4 | 8 | 16) {
        return None;
    }
    let bpp = channels * bit_depth;
    let scan_lines = |pw: usize, ph: usize| -> Option<usize> {
        if pw == 0 || ph == 0 {
            return Some(0);
        }
        let row = 1usize.checked_add((pw.checked_mul(bpp)? + 7) / 8)?;
        ph.checked_mul(row)
    };
    if bytes[28] != 1 {
        return scan_lines(w, h);
    }
    let passes = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];
    let mut total = 0usize;
    for (fc, fr, cs, rs) in passes {
        let pw = (w.saturating_sub(fc) + cs - 1) / cs;
        let ph = (h.saturating_sub(fr) + rs - 1) / rs;
        total = total.checked_add(scan_lines(pw, ph)?)?;
    }
    Some(total)
}

enum ImageDataReading {
    Stops(usize),
    EndsBeforeTheImage,
    ReadsPast,
}

fn image_data_reading(bytes: &[u8], chunks: &[std::ops::Range<usize>]) -> ImageDataReading {
    const TRAILING_BUF: usize = 1024;
    const MAX_TRAILING: usize = 16 * 1024 * 1024;
    let Some(image_size) = png_inflated_image_size(bytes) else {
        return ImageDataReading::ReadsPast;
    };
    if chunks.is_empty() {
        return ImageDataReading::ReadsPast;
    }
    let mut decomp = flate2::Decompress::new(true);
    let mut buf = vec![0u8; 16384];
    let mut inflated = 0usize;
    let mut trailing = 0usize;
    for chunk in chunks {
        let chunk_end = chunk.end + 4;
        let mut pos = chunk.start;
        while pos < chunk.end {
            let finishing = inflated >= image_size;
            let cap = if finishing { TRAILING_BUF } else { buf.len().min(image_size - inflated) };
            let before_in = decomp.total_in();
            let before_out = decomp.total_out();
            match decomp.decompress(&bytes[pos..chunk.end], &mut buf[..cap], flate2::FlushDecompress::None) {
                Ok(flate2::Status::StreamEnd) => {
                    let produced = (decomp.total_out() - before_out) as usize;
                    if !finishing {
                        inflated += produced;
                    }
                    return if inflated >= image_size || finishing {
                        ImageDataReading::Stops(chunk_end)
                    } else {
                        ImageDataReading::EndsBeforeTheImage
                    };
                }
                Ok(flate2::Status::Ok | flate2::Status::BufError) => {
                    let consumed = (decomp.total_in() - before_in) as usize;
                    let produced = (decomp.total_out() - before_out) as usize;
                    pos += consumed;
                    if !finishing {
                        inflated += produced;
                    } else {
                        if trailing == 0 && produced == 0 {
                            return ImageDataReading::Stops(chunk_end);
                        }
                        trailing += produced;
                        if trailing > MAX_TRAILING {
                            return ImageDataReading::ReadsPast;
                        }
                    }
                    if consumed == 0 && produced == 0 {
                        break;
                    }
                }
                Err(_) => {
                    return if finishing {
                        ImageDataReading::Stops(chunk_end)
                    } else {
                        ImageDataReading::ReadsPast
                    };
                }
            }
        }
    }
    ImageDataReading::ReadsPast
}

enum PngTruncation {
    BeforeImageData,
    InImageData,
    AfterReadingStops(usize),
    NotEnoughImageData,
    None,
}

fn png_truncation(bytes: &[u8]) -> PngTruncation {
    // A real PNG always begins with a 13-byte IHDR chunk; garbage after the 8-byte signature
    // (e.g. ";cmd;#") should reach the decoder as invalid PNG rather than truncated.
    if bytes.len() >= 12 && u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) != 13 {
        return PngTruncation::None;
    }
    let mut position = 8usize;
    let mut image_data_chunks: Vec<std::ops::Range<usize>> = Vec::new();
    loop {
        let seen_image_data = !image_data_chunks.is_empty();
        if bytes.len() - position < 8 {
            return if seen_image_data { PngTruncation::None } else { PngTruncation::BeforeImageData };
        }
        let length = u32::from_be_bytes([bytes[position], bytes[position + 1], bytes[position + 2], bytes[position + 3]]) as usize;
        let is_idat = &bytes[position + 4..position + 8] == b"IDAT";
        if seen_image_data && !is_idat {
            return PngTruncation::None;
        }
        if length > 0x7fff_ffff {
            return PngTruncation::None;
        }
        if bytes.len() - position - 8 < length + 4 {
            if !is_idat {
                return PngTruncation::BeforeImageData;
            }
            return match image_data_reading(bytes, &image_data_chunks) {
                ImageDataReading::Stops(end) => PngTruncation::AfterReadingStops(end),
                ImageDataReading::EndsBeforeTheImage => PngTruncation::NotEnoughImageData,
                ImageDataReading::ReadsPast => PngTruncation::InImageData,
            };
        }
        if is_idat {
            image_data_chunks.push((position + 8)..(position + 8 + length));
        }
        position += 12 + length;
    }
}

/// Validates PNG header/chunks as kitty's libpng reader does, optionally returning a trimmed PNG
/// ending at the chunk where libpng stopped reading, with an `IEND` chunk appended.
fn check_png(bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    const IEND: &[u8; 12] = b"\x00\x00\x00\x00IEND\xae\x42\x60\x82";
    if bytes.len() < 8 {
        return Err(TRUNCATED_PNG.into());
    }
    if bytes[..4] != PNG_SIGNATURE[..4] {
        return Err("EBADPNG:Not a PNG file".into());
    }
    if bytes[4..8] != PNG_SIGNATURE[4..] {
        return Err("EBADPNG:PNG file corrupted by ASCII conversion".into());
    }
    match png_truncation(bytes) {
        PngTruncation::BeforeImageData => Err(TRUNCATED_PNG.into()),
        PngTruncation::InImageData => Err(if png_is_too_large(bytes) { PNG_TOO_LARGE } else { TRUNCATED_PNG }.into()),
        PngTruncation::NotEnoughImageData => Err(if png_is_too_large(bytes) { PNG_TOO_LARGE } else { NOT_ENOUGH_IMAGE_DATA }.into()),
        PngTruncation::AfterReadingStops(end) => {
            if png_is_too_large(bytes) {
                return Err(PNG_TOO_LARGE.into());
            }
            let mut trimmed = Vec::with_capacity(end + IEND.len());
            trimmed.extend_from_slice(&bytes[..end]);
            trimmed.extend_from_slice(IEND);
            Ok(Some(trimmed))
        }
        PngTruncation::None => {
            if png_is_too_large(bytes) {
                return Err(PNG_TOO_LARGE.into());
            }
            Ok(None)
        }
    }
}

struct DecodedKitty {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    indexed: Option<IndexedPixels>,
}

fn indexed_to_rgba(indices: &[u8], pixel_count: usize, has_alpha: bool, palette: &[u8; 768]) -> Vec<u8> {
    let stride = if has_alpha { 2 } else { 1 };
    let mut rgba = vec![0u8; pixel_count * 4];
    for p in 0..pixel_count {
        let idx = indices[p * stride] as usize * 3;
        let out = &mut rgba[p * 4..p * 4 + 4];
        out[0] = palette[idx];
        out[1] = palette[idx + 1];
        out[2] = palette[idx + 2];
        out[3] = if has_alpha { indices[p * stride + 1] } else { 255 };
    }
    rgba
}

/// The picture a transmit or query carries: width, height, RGBA, and indexed pixels if `f=8|16`.
fn decode_data(cmd: &Command, predecoded: Option<Vec<u8>>, budget: usize, palette: Option<&[u8; 768]>, remote: bool) -> Result<DecodedKitty, String> {
    let medium = cmd.char('t', 'd');
    let raw = predecoded.unwrap_or_else(|| decoded_prefix(&cmd.payload));
    if medium != 'd' && raw.len() > MAX_MEDIUM_NAME_LEN {
        return Err("EINVAL:Filename too long".into());
    }
    // A file named by t=f may lie anywhere outside the deny list: one that is read but is not a
    // picture gets the same answer as one that cannot be read, so no reply tells a program that a
    // file exists. A temporary file must sit in the temp folder with kitty's marker in its name, and
    // gets kitty's own replies for bad data.
    let from_file = medium == 'f';
    decode_payload(cmd, Some(raw), budget, palette, remote).map_err(|e| if from_file { bad_file() } else { e })
}

/// kitty's reply for data that does not inflate, naming the zlib result.
fn inflate_error(name: &str) -> String {
    format!("EINVAL:Failed to inflate image data with error: {name}")
}

/// What to read of a file or temporary file for this command: S bytes (or the rest) from offset O,
/// no more than the image can use and no more than the data budget.
fn read_spec(cmd: &Command, budget: usize) -> ReadSpec {
    let budget = budget as u64;
    let mut usable = budget;
    if cmd.char('o', ' ') != 'z' {
        let bpp = raw_bpp(cmd.num('f').unwrap_or(32)).map(|b| b as u64);
        let (w, h) = (u64::from(cmd.num('s').unwrap_or(0)), u64::from(cmd.num('v').unwrap_or(0)));
        if let Some(need) = bpp.and_then(|b| w.checked_mul(h)?.checked_mul(b)) {
            usable = usable.min(need);
        }
    }
    ReadSpec { offset: u64::from(cmd.num('O').unwrap_or(0)), size: u64::from(cmd.num('S').unwrap_or(0)), usable, budget }
}

fn decode_payload(cmd: &Command, predecoded: Option<Vec<u8>>, budget: usize, palette: Option<&[u8; 768]>, remote: bool) -> Result<DecodedKitty, String> {
    let raw = predecoded.unwrap_or_else(|| decoded_prefix(&cmd.payload));
    let medium = cmd.char('t', 'd');
    if medium == 'd'
        && let Some(cap) = direct_data_capacity(cmd)
        && raw.len() > cap
    {
        return Err(CHUNK_DATA_TOO_LARGE.into());
    }
    let bytes = match medium {
        'd' => raw,
        m @ ('f' | 't') => {
            // Both refusals come before anything on disk is looked at, so they take the same time
            // whether or not the file exists.
            if remote {
                crate::rlog!("readMedium: medium {} refused because the session is remote", m);
                return Err(bad_file());
            }
            if m == 'f' && !file_keys_allowed(cmd) {
                crate::rlog!("readMedium: t=f allows only a whole, uncompressed PNG file");
                return Err(bad_file());
            }
            let name = raw.split(|&b| b == 0).next().unwrap_or(&raw);
            read_media(name, m == 't', &read_spec(cmd, budget)).ok_or_else(bad_file)?
        }
        's' => return Err("EINVAL:Shared memory is not supported".into()),
        _ => return Err("EINVAL:Unknown transmission medium".into()),
    };
    if let Some(err) = format_error(cmd) {
        return Err(err);
    }
    if bytes.len() > budget {
        return Err(DATA_TOO_LARGE.into());
    }
    // What plain pixels need, when the size keys are usable: kitty inflates them into a buffer of
    // exactly this size.
    let exact = match raw_bpp(cmd.num('f').unwrap_or(32)) {
        Some(bpp) => {
            let (w, h) = (cmd.num('s').unwrap_or(0), cmd.num('v').unwrap_or(0));
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                None
            } else {
                (w as usize).checked_mul(h as usize).and_then(|p| p.checked_mul(bpp))
            }
        }
        None => None,
    };
    let bytes = if cmd.char('o', ' ') == 'z' {
        use std::io::Read;
        if exact.is_some_and(|n| n > budget) {
            return Err(DATA_TOO_LARGE.into());
        }
        let mut out = Vec::new();
        // The inflated size is bounded by the same budget as the raw read (and by what the pixels
        // need): a small stream that inflates past it stops one byte over and is refused (no zip
        // bomb).
        let limit = exact.unwrap_or(budget) as u64;
        flate2::read::ZlibDecoder::new(bytes.as_slice())
            .take(limit + 1)
            .read_to_end(&mut out)
            .map_err(|e| inflate_error(if e.kind() == std::io::ErrorKind::UnexpectedEof { "Z_BUF_ERROR" } else { "Z_DATA_ERROR" }))?;
        if bytes.is_empty() {
            return Err(inflate_error("Z_BUF_ERROR"));
        }
        if out.len() as u64 > limit {
            // More than the exact buffer holds is kitty's Z_BUF_ERROR; PNG data has only the budget.
            return Err(if exact.is_some() { inflate_error("Z_BUF_ERROR") } else { DATA_TOO_LARGE.into() });
        }
        if exact.is_some_and(|n| out.len() != n) {
            return Err("EINVAL:Image data size post inflation does not match expected size".into());
        }
        out
    } else {
        bytes
    };
    let decoded = match cmd.num('f').unwrap_or(32) {
        100 => {
            // Fixed string so decoder errors from untrusted bytes never echo to PTY input.
            let trimmed = check_png(&bytes)?;
            let src = trimmed.as_deref().unwrap_or(&bytes);
            let d = crate::images::decode_within_max_side(src, crate::images::FRAME_BUDGET, MAX_SIDE)
                .map_err(|_| "EBADPNG:Failed to decode image")?;
            let f = d.frames.into_iter().next().ok_or("EBADPNG:No frames")?;
            let rgba = std::sync::Arc::try_unwrap(f.rgba).unwrap_or_else(|a| (*a).clone());
            DecodedKitty { width: d.width, height: d.height, rgba, indexed: None }
        }
        fmt @ (8 | 16 | 24 | 32) => {
            let (w, h) = (cmd.num('s').unwrap_or(0), cmd.num('v').unwrap_or(0));
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                return Err("EINVAL:Bad image size".into());
            }
            let px = raw_bpp(fmt).unwrap();
            let pixels = (w as usize).checked_mul(h as usize).ok_or("EINVAL:Bad image size")?;
            let need = pixels.checked_mul(px).ok_or("EINVAL:Bad image size")?;
            if bytes.len() < need && cmd.char('t', 'd') != 'd' {
                // How much a file held is not told to the program, which may not be allowed to learn it.
                return Err(bad_file());
            }
            // kitty's rule: too little data is refused with both sizes, and more is cut to the size.
            if bytes.len() < need {
                return Err(format!("ENODATA:Insufficient image data: {} < {need}", bytes.len()));
            }
            let rgba_len = pixels.checked_mul(4).ok_or("EINVAL:Bad image size")?;
            if rgba_len > budget {
                return Err(DATA_TOO_LARGE.into());
            }
            let mut bytes = bytes;
            bytes.truncate(need);
            if fmt == 8 || fmt == 16 {
                let has_alpha = fmt == 16;
                let pal = palette.copied().unwrap_or([0u8; 768]);
                let rgba = indexed_to_rgba(&bytes, pixels, has_alpha, &pal);
                DecodedKitty {
                    width: w,
                    height: h,
                    rgba,
                    indexed: Some(IndexedPixels { indices: bytes, width: w, height: h, has_alpha, palette: pal }),
                }
            } else {
                let rgba = if px == 4 { bytes } else { bytes.as_chunks::<3>().0.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect() };
                DecodedKitty { width: w, height: h, rgba, indexed: None }
            }
        }
        f => return Err(format!("EINVAL:Unknown image format: {f}")),
    };
    if decoded.rgba.len() > budget {
        return Err(DATA_TOO_LARGE.into());
    }
    Ok(decoded)
}

impl Screen {
    #[inline]
    pub(crate) fn active_kitty(&self) -> &Kitty {
        if self.alt_screen() { &self.alt_kitty } else { &self.kitty }
    }

    #[inline]
    pub(crate) fn active_kitty_mut(&mut self) -> &mut Kitty {
        if self.alt_screen() { &mut self.alt_kitty } else { &mut self.kitty }
    }

    /// Synchronizes cheap `Term` flags so `alacritty_terminal` only builds kitty ops when needed.
    pub(crate) fn sync_kitty_term_flags(&mut self) {
        let watching = !self.kitty.direct_placements.is_empty()
            || !self.kitty.held_placements.is_empty()
            || !self.alt_kitty.direct_placements.is_empty()
            || !self.alt_kitty.held_placements.is_empty();
        use alacritty_terminal::grid::Dimensions;
        let primary_base = self.term.primary_grid().dropped() as i64 + self.term.primary_grid().history_size() as i64;
        let bottom = self.kitty.last_on_screen_bottom(primary_base);
        self.term.kitty_watching = watching;
        self.term.kitty_primary_bottom_abs = bottom;
    }

    /// Applies queued terminal screen operations from `alacritty_terminal` to per-screen kitty stores.
    pub(crate) fn apply_kitty_ops(&mut self) {
        let ops = self.term.take_kitty_ops();
        if ops.is_empty() {
            return;
        }
        for op in ops {
            match op {
                alacritty_terminal::term::KittyScreenOp::EnteredAlt { .. } => {
                    self.alt_kitty.pending = None;
                    self.alt_kitty.drop_frame_load();
                    self.alt_kitty.clear_on_screen_only(i64::MIN);
                }
                alacritty_terminal::term::KittyScreenOp::ExitedAlt {
                    primary_reflow_delta,
                    primary_abs_base_after_resize,
                    primary_dropped_after: _,
                    alt_dropped_before,
                    alt_abs_base_before,
                    spliced_rows,
                    primary_width_changed,
                } => {
                    if primary_reflow_delta != 0 || primary_width_changed {
                        self.kitty.shift_all_non_virtual(None, primary_reflow_delta);
                        for pl in &mut self.alt_kitty.direct_placements {
                            if pl.in_primary_history {
                                pl.shift_by(primary_reflow_delta);
                                if primary_width_changed {
                                    pl.visible_rows = None;
                                    pl.rows_clipped_at_region_top = 0;
                                }
                            }
                        }
                        for saved in self.alt_kitty.held_placements.values_mut() {
                            if saved.in_primary_history {
                                saved.first_line += primary_reflow_delta;
                                for pl in &mut saved.placements {
                                    pl.shift_by(primary_reflow_delta);
                                    if primary_width_changed {
                                        pl.visible_rows = None;
                                        pl.rows_clipped_at_region_top = 0;
                                    }
                                }
                            }
                        }
                        if primary_width_changed {
                            for pl in &mut self.kitty.direct_placements {
                                pl.visible_rows = None;
                                pl.rows_clipped_at_region_top = 0;
                            }
                            for saved in self.kitty.held_placements.values_mut() {
                                for pl in &mut saved.placements {
                                    pl.visible_rows = None;
                                    pl.rows_clipped_at_region_top = 0;
                                }
                            }
                        }
                    }
                    if spliced_rows > 0 {
                        // `append_history` inserts `alt` history between primary history and primary screen rows.
                        self.kitty.shift_placements(None, primary_abs_base_after_resize, spliced_rows as i64);
                        self.alt_kitty.move_alt_history_to_primary(
                            alt_dropped_before,
                            alt_abs_base_before,
                            primary_abs_base_after_resize,
                        );
                    }
                    self.alt_kitty.clear_on_screen_only(i64::MIN);
                    self.alt_kitty.pending = None;
                    self.alt_kitty.drop_frame_load();
                }
                alacritty_terminal::term::KittyScreenOp::EraseDisplayAll {
                    alt_screen,
                    abs_base_before,
                    abs_base_after,
                } => {
                    if alt_screen {
                        self.alt_kitty.clear_on_screen_only(abs_base_before);
                    } else {
                        self.kitty.clear_on_screen_only(abs_base_after.max(abs_base_before));
                    }
                }
                alacritty_terminal::term::KittyScreenOp::EraseDisplayHomeOnAlt { abs_base_after, .. } => {
                    self.alt_kitty.clear_on_screen_only(abs_base_after);
                }
                alacritty_terminal::term::KittyScreenOp::ClearSaved {
                    alt_screen,
                    abs_base_before,
                    history_before,
                } => {
                    if alt_screen {
                        self.alt_kitty.clear_scrollback(abs_base_before, history_before);
                    } else {
                        self.kitty.clear_scrollback(abs_base_before, history_before);
                        self.alt_kitty.clear_primary_history_placements();
                    }
                }
                alacritty_terminal::term::KittyScreenOp::Reset => {
                    self.kitty.clear_all();
                    self.alt_kitty.clear_all();
                    self.fold_kitty.clear();
                    self.porthole_kitty.clear();
                    self.last_splice_kitty = None;
                }
                alacritty_terminal::term::KittyScreenOp::ScrollRegion {
                    alt_screen,
                    region_top,
                    region_bottom,
                    by,
                    clips,
                } => {
                    let k = if alt_screen { &mut self.alt_kitty } else { &mut self.kitty };
                    k.scroll_region(region_top, region_bottom, by, clips);
                }
                alacritty_terminal::term::KittyScreenOp::ShiftEndingAtOrBelow {
                    alt_screen,
                    threshold_abs,
                    delta,
                } => {
                    let k = if alt_screen { &mut self.alt_kitty } else { &mut self.kitty };
                    let mut clipped_away = Vec::new();
                    for pl in &mut k.direct_placements {
                        if pl.in_primary_history {
                            continue;
                        }
                        let Some((top, bot)) = pl.abs_row_bounds() else { continue };
                        if top >= threshold_abs {
                            pl.shift_by(delta);
                        } else if bot >= threshold_abs
                            && let PlacementOrigin::Absolute { abs_line, .. } = pl.origin
                        {
                            let lo = pl.visible_rows.as_ref().map_or(0, |r| r.start);
                            let hi = (threshold_abs - abs_line).max(0) as usize;
                            if lo >= hi {
                                clipped_away.push(pl.ref_id);
                            } else {
                                pl.visible_rows = Some(lo..hi);
                            }
                        }
                    }
                    if !clipped_away.is_empty() {
                        let imgs = k.remove_with_dependents(clipped_away);
                        k.free_unplaced_idless(imgs);
                    }
                }
            }
        }
        self.kitty_forget_gone_placements();
        self.sync_kitty_term_flags();
    }

    /// Saves primary screen into scrollback on cursor-up above output (`save_above_prompt`),
    /// preserving images wholly in history and deleting placements that cross the screen bottom.
    pub(crate) fn kitty_cursor_above_output(&mut self) {
        let abs_before = self.abs_base();
        let bottom = self.kitty.last_on_screen_bottom(abs_before);
        let min_rows = if bottom >= abs_before { (bottom - abs_before + 1).max(0) as usize } else { 0 };
        self.term.scroll_screen_into_history_with_min(min_rows);
        let abs_after = self.abs_base();
        if abs_after > abs_before {
            self.kitty.remove_placements_ending_at_or_below(abs_after);
            self.kitty_forget_gone_placements();
            self.sync_kitty_term_flags();
        }
    }

    /// Drops placements intersecting cut rows at or below `cut_abs` after `Marks::clear_from`.
    pub(crate) fn kitty_clear_from(&mut self, cut_abs: i64) {
        let _ = self.term.take_kitty_ops();
        let alt = self.alt_screen();
        if alt {
            self.alt_kitty.remove_placements_ending_at_or_below(cut_abs);
        } else {
            self.kitty.remove_placements_ending_at_or_below(cut_abs);
            let alt_bounds = self.alt_kitty.resolved_row_bounds(Some(true));
            let refs: Vec<u32> = self
                .alt_kitty
                .direct_placements
                .iter()
                .filter(|pl| pl.in_primary_history && alt_bounds.get(&pl.ref_id).is_some_and(|&(_, bot)| bot >= cut_abs))
                .map(|pl| pl.ref_id)
                .collect();
            if !refs.is_empty() {
                let imgs = self.alt_kitty.remove_with_dependents(refs);
                self.alt_kitty.free_unplaced_idless(imgs);
            }
        }
        self.kitty_forget_gone_placements();
        self.sync_kitty_term_flags();
    }

    /// Adjusts kitty placements after `splice_rows` replaces `start_abs..end_abs` by `added` rows.
    pub(crate) fn kitty_splice_rows(
        &mut self,
        start_abs: i64,
        end_abs: i64,
        added: i64,
        pad: i64,
        hold: bool,
    ) -> (Option<u64>, Option<u64>) {
        let p_id = self.kitty.lines_replaced(start_abs, end_abs, added, pad, false);
        let a_id = self.alt_kitty.lines_replaced(start_abs, end_abs, added, pad, true);
        let out = if hold {
            (p_id, a_id)
        } else {
            if let Some(pid) = p_id {
                self.kitty.release_held(pid);
            }
            if let Some(aid) = a_id {
                self.alt_kitty.release_held(aid);
            }
            (None, None)
        };
        self.kitty_forget_gone_placements();
        self.sync_kitty_term_flags();
        self.bump_ticks();
        out
    }

    /// Updates a held porthole's anchor line when its placeholder row count is resized.
    pub(crate) fn kitty_reanchor_held(&mut self, ids: (Option<u64>, Option<u64>), at_line: i64) {
        if let Some(pid) = ids.0
            && let Some(saved) = self.kitty.held_placements.get_mut(&pid)
        {
            let shift = at_line - saved.first_line;
            if shift != 0 {
                saved.first_line = at_line;
                for pl in &mut saved.placements {
                    pl.shift_by(shift);
                }
            }
        }
        if let Some(aid) = ids.1
            && let Some(saved) = self.alt_kitty.held_placements.get_mut(&aid)
        {
            let shift = at_line - saved.first_line;
            if shift != 0 {
                saved.first_line = at_line;
                for pl in &mut saved.placements {
                    pl.shift_by(shift);
                }
            }
        }
    }

    /// Restores placements held when a fold or porthole collapses rows at `at_line`.
    pub(crate) fn kitty_restore_held(&mut self, ids: (Option<u64>, Option<u64>), at_line: i64) {
        let cell = self.cell_px();
        if let Some(pid) = ids.0 {
            self.kitty.restore_held(pid, at_line, cell);
        }
        if let Some(aid) = ids.1 {
            self.alt_kitty.restore_held(aid, at_line, cell);
        }
        self.kitty_forget_gone_placements();
        self.sync_kitty_term_flags();
        self.bump_ticks();
    }

    /// Drops held placements permanently when their owning fold or porthole is pruned.
    pub(crate) fn kitty_release_held(&mut self, ids: (Option<u64>, Option<u64>)) {
        if let Some(pid) = ids.0 {
            self.kitty.release_held(pid);
        }
        if let Some(aid) = ids.1 {
            self.alt_kitty.release_held(aid);
        }
        self.sync_kitty_term_flags();
    }

    /// Adjusts placements after `Term::resize` using only column-reflow `delta` (since height
    /// resize keeps every existing row's `abs_line` invariant).
    pub(crate) fn kitty_resize(&mut self, alt_before: bool, width_changed: bool, reflow_delta: i64) {
        if alt_before {
            if width_changed {
                for pl in &mut self.alt_kitty.direct_placements {
                    if !pl.in_primary_history {
                        pl.visible_rows = None;
                        pl.rows_clipped_at_region_top = 0;
                    }
                }
            }
        } else if reflow_delta != 0 || width_changed {
            self.kitty.shift_all_non_virtual(None, reflow_delta);
            if width_changed {
                for pl in &mut self.kitty.direct_placements {
                    pl.visible_rows = None;
                    pl.rows_clipped_at_region_top = 0;
                }
                for saved in self.kitty.held_placements.values_mut() {
                    for pl in &mut saved.placements {
                        pl.visible_rows = None;
                        pl.rows_clipped_at_region_top = 0;
                    }
                }
            }
            for pl in &mut self.alt_kitty.direct_placements {
                if pl.in_primary_history {
                    pl.shift_by(reflow_delta);
                    if width_changed {
                        pl.visible_rows = None;
                        pl.rows_clipped_at_region_top = 0;
                    }
                }
            }
            for saved in self.alt_kitty.held_placements.values_mut() {
                if saved.in_primary_history {
                    saved.first_line += reflow_delta;
                    for pl in &mut saved.placements {
                        pl.shift_by(reflow_delta);
                        if width_changed {
                            pl.visible_rows = None;
                            pl.rows_clipped_at_region_top = 0;
                        }
                    }
                }
            }
        }
        self.kitty_forget_gone_placements();
        self.sync_kitty_term_flags();
        self.bump_ticks();
    }

    fn image_exists_by_seq(&self, seq: u64) -> bool {
        let k = self.active_kitty();
        k.meta.iter().any(|(id, m)| m.seq == seq && k.images.contains_key(id))
            || k.unloaded.values().any(|&(_, s)| s == seq)
    }

    fn resolve_by_number(&self, num: Option<u32>) -> Option<(u32, bool, u64)> {
        let k = self.active_kitty();
        let mut best: Option<(u32, bool, u64)> = None;
        for (&id, m) in &k.meta {
            if m.number == num
                && k.images.contains_key(&id)
                && best.is_none_or(|(_, _, seq)| m.seq > seq)
            {
                best = Some((id, true, m.seq));
            }
        }
        for (&id, &(n, seq)) in &k.unloaded {
            if n == num && best.is_none_or(|(_, _, s)| seq > s) {
                best = Some((id, false, seq));
            }
        }
        best
    }

    fn kitty_continue_pending_with_frame(&mut self, cmd: &Command, chunk_bytes: &[u8]) {
        let budget = self.active_kitty().budget;
        let transfer_limit = self.limits.transfer;
        let Some(mut pend) = self.active_kitty_mut().pending.take() else { return };
        if pend.query {
            let id_val = nonzero_id(cmd).unwrap_or(0);
            let num_val = nonzero_num(cmd).unwrap_or(0);
            self.active_kitty_mut().pending = Some(pend);
            self.kitty_reply(
                cmd,
                Err(format!("ENOENT:Animation command refers to non-existent image with id: {id_val} and number: {num_val}")),
                None,
            );
            return;
        }
        let limit = budget.min(direct_data_capacity(&pend.first).unwrap_or(usize::MAX));
        let new_raw = pend.raw_len.saturating_add(cmd.payload.len());
        let new_dec = pend.decoded.len().saturating_add(chunk_bytes.len());
        if new_raw > transfer_limit || new_dec > limit {
            let cmd_id = nonzero_id(cmd);
            let cmd_num = nonzero_num(cmd);
            let names_image = cmd_id.is_some() || cmd_num.is_some();
            let id = if names_image { cmd_id } else { nonzero_id(&pend.first) };
            let num = if names_image { cmd_num } else { nonzero_num(&pend.first) };
            let p = cmd.num('p').filter(|&v| v != 0);
            let r = cmd.num('r').filter(|&v| v != 0).unwrap_or_else(|| resolved_frame_number(pend.first.num('r').unwrap_or(0)));
            let q = cmd.num('q').filter(|&v| v != 0).unwrap_or_else(|| pend.first.num('q').unwrap_or(0));
            self.kitty_reply_raw(id, num, p, Some(r), q, Err(CHUNK_DATA_TOO_LARGE.into()));
            return;
        }
        merge_chunk_q(&mut pend.first, cmd);
        pend.raw_len = new_raw;
        pend.decoded.extend_from_slice(chunk_bytes);
        self.active_kitty_mut().pending = Some(pend);
    }

    fn kitty_continue_frame_load(&mut self, cmd: &Command, chunk_bytes: &[u8]) -> bool {
        let Some(mut load) = self.active_kitty_mut().drop_frame_load() else {
            return false;
        };
        let action = cmd.char('a', 't');
        let direct = cmd.char('t', 'd') == 'd';
        match action {
            't' | 'f' if direct => {}
            't' | 'T' | 'q' | 'f' => return false,
            'a' if nonzero_id(cmd).is_none() || nonzero_num(cmd).is_none() => {
                // As in kitty, it acts on the image whose frame is loading.
                let seq = load.image_seq;
                self.active_kitty_mut().keep_frame_load(load);
                if let Some(id) = self.stored_id_by_seq(seq) {
                    self.kitty_control(id, control_keys(cmd));
                }
                return true;
            }
            _ => {
                self.active_kitty_mut().keep_frame_load(load);
                return false;
            }
        }
        let is_frame = action == 'f';
        let has_action_key = cmd.keys.contains_key(&'a');
        let first = &load.first;
        let (first_id, first_num, first_p, first_q) =
            (nonzero_id(first), nonzero_num(first), first.num('p').filter(|&v| v != 0), first.num('q').unwrap_or(0));
        if !self.image_exists_by_seq(load.image_seq) {
            if has_action_key && !is_frame {
                let q = cmd.num('q').filter(|&v| v != 0).unwrap_or(first_q);
                self.kitty_reply_raw(first_id, first_num, first_p, Some(load.frame_number), q, Err(FREED_IMAGE_CHUNK_ERROR.into()));
                return true;
            }
            let id_val = nonzero_id(cmd).unwrap_or(0);
            let num_val = nonzero_num(cmd).unwrap_or(0);
            self.active_kitty_mut().keep_frame_load(load);
            self.kitty_reply(
                cmd,
                Err(format!("ENOENT:Animation command refers to non-existent image with id: {id_val} and number: {num_val}")),
                None,
            );
            return true;
        }
        let too_much = load.data.len().saturating_add(chunk_bytes.len()) > load.capacity;
        let more = cmd.num('m') == Some(1);
        let cmd_id = nonzero_id(cmd);
        let cmd_num = nonzero_num(cmd);
        let names_image = cmd_id.is_some() || cmd_num.is_some();
        let id = if names_image { cmd_id } else { first_id };
        let num = if names_image { cmd_num } else { first_num };
        let p = cmd.num('p').filter(|&v| v != 0);
        let q = cmd.num('q').filter(|&v| v != 0).unwrap_or(first_q);
        let cmd_r = cmd.num('r').filter(|&v| v != 0);
        let (result, frame_number) = if too_much {
            (Err(CHUNK_DATA_TOO_LARGE.into()), load.frame_number)
        } else {
            load.data.extend_from_slice(chunk_bytes);
            if more {
                let frame_number = load.frame_number;
                if self.kitty_keep_frame_load(load) {
                    return true;
                }
                (Err(NO_ROOM_NEW_FRAME.into()), frame_number)
            } else {
                self.kitty_load_frame(&load.first, load.frame_number, load.data, load.image_seq)
            }
        };
        self.kitty_reply_raw(id, num, p, Some(cmd_r.unwrap_or(frame_number)), q, result);
        true
    }

    /// Holds a chunked frame, whose data counts against the budget: other images give way. False,
    /// and nothing held, when its image and it alone are over.
    fn kitty_keep_frame_load(&mut self, load: FrameLoad) -> bool {
        let keep = self.stored_id_by_seq(load.image_seq).unwrap_or(0);
        self.active_kitty_mut().keep_frame_load(load);
        self.kitty_evict(keep);
        let k = self.active_kitty_mut();
        if k.held > k.budget {
            k.drop_frame_load();
            return false;
        }
        true
    }

    /// The stored image with this sequence number.
    fn stored_id_by_seq(&self, seq: u64) -> Option<u32> {
        let k = self.active_kitty();
        k.meta.iter().find(|(id, m)| m.seq == seq && k.images.contains_key(id)).map(|(&id, _)| id)
    }

    /// The stored image a command names by its id or, without one, its number.
    fn stored_named_id(&self, id: Option<u32>, num: Option<u32>) -> Option<u32> {
        match id {
            Some(id) => self.active_kitty().images.contains_key(&id).then_some(id),
            None => self.resolve_by_number(num).filter(|r| r.1).map(|r| r.0),
        }
    }

    /// Reads, decodes and stores the frame `first` describes. `data` is its decoded payload.
    /// Returns the reply and the frame number it names.
    fn kitty_load_frame(&mut self, first: &Command, r: u32, data: Vec<u8>, seq: u64) -> (Result<(), String>, u32) {
        let id = self.stored_id_by_seq(seq);
        let number = frame_number_in(r, id.map_or(1, |id| self.active_kitty().frame_count(id)));
        let result = self.kitty_store_frame(first, number, data, id);
        // A t=f frame fails alike however it fails, as an image does.
        let result = result.map_err(|e| if first.char('t', 'd') == 'f' { bad_file() } else { e });
        (result, number)
    }

    fn kitty_store_frame(&mut self, first: &Command, number: u32, data: Vec<u8>, id: Option<u32>) -> Result<(), String> {
        let mut cmd = first.clone();
        if cmd.num('f') == Some(0) {
            cmd.keys.insert('f', "32".into());
        }
        let budget = self.active_kitty().budget;
        // The frame goes through the same reading rules as an image (`read_media`).
        let remote = self.session_is_remote();
        let pic = decode_data(&cmd, Some(data), budget, None, remote)
            .map_err(|e| e.replacen("Insufficient image data: ", "Insufficient image data ", 1))?;
        let (w, h) = (pic.width, pic.height);
        self.anim_meter.spend(pic.rgba.len());
        // An image a retransmission left without data has no size.
        let Some((id, iw, ih)) = id.and_then(|id| self.active_kitty().images.get(&id).map(|i| (id, i.0, i.1))) else {
            return Err(format!("EINVAL:Frame width {w} larger than image width: 0"));
        };
        if w > iw {
            return Err(format!("EINVAL:Frame width {w} larger than image width: {iw}"));
        }
        if h > ih {
            return Err(format!("EINVAL:Frame height {h} larger than image height: {ih}"));
        }
        let keys = FrameKeys {
            x: cmd.num('x').unwrap_or(0),
            y: cmd.num('y').unwrap_or(0),
            gap: cmd.signed('z').map_or(0, i64::from),
            base_frame: cmd.num('c').unwrap_or(0),
            frame: number,
            bg: cmd.num('Y').unwrap_or(0),
            blend: cmd.num('X').unwrap_or(0),
        };
        let opaque = cmd.num('f') == Some(24);
        let now = crate::anim_refresh::now();
        let k = self.active_kitty();
        let edits = number as usize <= k.frame_count(id);
        let no_room = String::from(if edits { "ENOSPC:Failed to cache data for image frame" } else { NO_ROOM_NEW_FRAME });
        if !self.anim_meter.allows(now) {
            return Err(no_room);
        }
        let change = self.active_kitty_mut().with_animation(id, now, |a, limit| a.load(pic.rgba, w, h, opaque, &keys, limit, now));
        self.charge_anim_work();
        let change = change.ok_or(if number == 1 { "ENOSPC:Failed to cache data for image frame".into() } else { no_room })??;
        self.kitty_apply(id, change);
        Ok(())
    }

    fn charge_anim_work(&mut self) {
        let work = std::mem::take(&mut self.active_kitty_mut().work);
        self.anim_meter.spend(work);
    }

    /// Whether the rest of the output waits: this hold of the lock has done its share.
    pub(crate) fn anim_pauses(&self) -> bool {
        self.anim_again.is_some() || self.anim_meter.left() == 0
    }

    /// Output waits for the next hold of the lock. Nothing more is read for the pane until
    /// `resume_work` has taken it.
    pub fn work_held(&self) -> bool {
        self.anim_again.is_some() || !self.anim_backlog.is_empty()
    }

    /// Goes on with what waits, for one hold's work. Returns the replies.
    pub fn resume_work(&mut self) -> Vec<u8> {
        if !self.work_held() {
            return Vec::new();
        }
        self.anim_meter.start_hold();
        let mut reply = Vec::new();
        if let Some(cmd) = self.anim_again.take() {
            self.kitty_delete(&cmd);
            reply.append(&mut self.replies);
            if self.anim_pauses() {
                if self.work_held() {
                    crate::anim_refresh::note_backlog();
                }
                return reply;
            }
        }
        let backlog = std::mem::take(&mut self.anim_backlog);
        if !backlog.is_empty() {
            reply.extend(self.feed_held(&backlog));
        }
        reply
    }

    /// Composes the animation pictures that changed since the last draw.
    pub fn refresh_kitty_pictures(&mut self) {
        self.kitty.refresh_pictures();
        self.alt_kitty.refresh_pictures();
    }

    /// Frees images over the budget, `keep` aside, with their placements.
    fn kitty_evict(&mut self, keep: u32) {
        let gone = self.active_kitty_mut().evict_to_budget(keep);
        if !gone.is_empty() {
            sync_numbers(self.active_kitty_mut());
            self.kitty_drop_images(&gone);
            self.sync_kitty_term_flags();
        }
    }

    /// After a command changed image `id`'s animation: what it shows and what it holds.
    fn kitty_apply(&mut self, id: u32, change: Change) {
        let k = self.active_kitty_mut();
        if change.root_changed
            && let Some(a) = k.anims.get_mut(&id)
        {
            a.save_key = crate::images::next_uid();
        }
        if change.current_changed {
            k.show_current_frame(id);
        }
        self.kitty_evict(id);
        if change.current_changed {
            let _ = self.term_mut();
        }
    }

    /// Animation control (`a=a`) for a stored image.
    fn kitty_control(&mut self, id: u32, keys: ControlKeys) {
        let now = crate::anim_refresh::now();
        let k = self.active_kitty_mut();
        if k.indexed.contains_key(&id) {
            return;
        }
        if let Some(a) = k.anims.get_mut(&id) {
            let change = a.animation.control(&keys, now);
            self.kitty_apply(id, change);
        } else if let Some(m) = k.meta.get_mut(&id) {
            m.control = Some(combined(m.control, keys));
        }
    }

    /// Composition (`a=c`).
    fn kitty_compose(&mut self, cmd: &Command) {
        let (id_key, num_key) = (nonzero_id(cmd), nonzero_num(cmd));
        let id = self.stored_named_id(id_key, num_key);
        let k = self.active_kitty();
        let (src, dst) = (cmd.num('r').unwrap_or(0), cmd.num('c').unwrap_or(0));
        let still = id.is_none_or(|id| !k.anims.contains_key(&id));
        if still && (src != 1 || dst != 1) {
            // Only the root frame: refused without a copy of the pixels.
            let named = id.or(id_key).or_else(|| self.resolve_by_number(num_key).map(|r| r.0)).unwrap_or(0);
            let (which, n) = if src != 1 { ("source", src) } else { ("destination", dst) };
            self.kitty_reply(cmd, Err(format!("ENOENT:No {which} frame number {n} exists in image id: {named}\n")), None);
            return;
        }
        let Some(id) = id else {
            self.kitty_reply(cmd, Err("EINVAL:Failed to get data for src frame: 0".into()), None);
            return;
        };
        let keys = ComposeKeys {
            src_frame: src,
            dst_frame: dst,
            src_x: cmd.num('X').unwrap_or(0),
            src_y: cmd.num('Y').unwrap_or(0),
            w: cmd.num('w').unwrap_or(0),
            h: cmd.num('h').unwrap_or(0),
            dst_x: cmd.num('x').unwrap_or(0),
            dst_y: cmd.num('y').unwrap_or(0),
            blend: cmd.num('C').unwrap_or(0),
        };
        let now = crate::anim_refresh::now();
        let done = if self.anim_meter.allows(now) { self.active_kitty_mut().with_animation(id, now, |a, limit| a.compose(&keys, id, limit, now)) } else { None };
        self.charge_anim_work();
        let result = match done {
            None => Err("ENOSPC:Failed to store image data in cache".into()),
            Some(Err(e)) if e.starts_with("ENOENT:") => Err(e + "\n"),
            Some(Err(e)) => Err(e),
            Some(Ok(change)) => {
                self.kitty_apply(id, change);
                Ok(())
            }
        };
        self.kitty_reply(cmd, result, None);
    }

    /// Frame deletion (`d=f`, `d=F`). `d=F` frees an image that has only its root frame.
    fn kitty_delete_frame(&mut self, cmd: &Command, free: bool) {
        let (id_key, num_key) = (nonzero_id(cmd), nonzero_num(cmd));
        if id_key.is_none() && num_key.is_none() {
            return;
        }
        let Some(id) = self.stored_named_id(id_key, num_key) else {
            if free {
                let unloaded = id_key.or_else(|| self.resolve_by_number(num_key).map(|r| r.0));
                if let Some(id) = unloaded {
                    self.active_kitty_mut().unloaded.remove(&id);
                }
            }
            return;
        };
        let now = crate::anim_refresh::now();
        let allowed = self.anim_meter.allows(now);
        let work_limit = self.anim_meter.left().max(1);
        let k = self.active_kitty_mut();
        let limit = k.frame_byte_limit(id);
        let result = k.anims.get_mut(&id).map(|a| {
            if !allowed && a.animation.frames().len() > 1 {
                return DeleteResult::Refused;
            }
            let before = a.animation.bytes();
            let r = cmd.num('r').unwrap_or(0);
            let index = (r.max(1) as usize).min(a.animation.frames().len()) - 1;
            let result = a.animation.delete_frame_within(r, limit, now, work_limit);
            k.held = k.held - before + a.animation.bytes();
            k.work += a.animation.take_work();
            if let DeleteResult::Deleted(change) = result {
                if change.current_changed || index == a.shown {
                    a.shown = a.animation.current();
                    a.stale = true;
                } else if index < a.shown {
                    // The same picture under its new index.
                    a.shown -= 1;
                }
            }
            result
        });
        self.charge_anim_work();
        match result {
            None | Some(DeleteResult::OnlyRootFrame) if free => {
                self.kitty_drop_images(&[id]);
                let k = self.active_kitty_mut();
                k.free_image(id);
                sync_numbers(k);
                self.sync_kitty_term_flags();
                let _ = self.term_mut();
            }
            Some(DeleteResult::Deleted(change)) => self.kitty_apply(id, change),
            // The rest once the lock has been given back.
            Some(DeleteResult::More) => self.anim_again = Some(cmd.clone()),
            _ => {}
        }
    }

    /// Moves the animations of the images in `drawn` (their texture ids) to the frame due at `now`.
    /// Returns whether an image shows another frame, and when the next frame is due.
    pub fn advance_kitty_animations(&mut self, drawn: &[u64], now: f64) -> (bool, Option<f64>) {
        let mut next = None;
        let changed = self.kitty.advance(drawn, now, &mut next) | self.alt_kitty.advance(drawn, now, &mut next);
        (changed, next)
    }

    /// Runs one kitty graphics command (the APC body after `G`); any reply goes to the
    /// program through `feed`'s reply.
    pub fn kitty(&mut self, body: &[u8]) {
        let Ok(cmd) = parse(body) else { return };
        let action = cmd.char('a', 't');
        if action == 'q' && cmd.keys.contains_key(&'e') {
            self.kitty_feature_query(&cmd);
            return;
        }
        if matches!(action, 't' | 'T' | 'q' | 'p' | 'd' | 'a' | 'f' | 'c')
            && nonzero_id(&cmd).is_some()
            && nonzero_num(&cmd).is_some()
        {
            self.kitty_reply(&cmd, Err(BOTH_ID_AND_NUM.into()), None);
            return;
        }
        let chunk_bytes = decoded_prefix(&cmd.payload);
        if self.active_kitty().frame_load.is_some() && self.kitty_continue_frame_load(&cmd, &chunk_bytes) {
            return;
        }
        // A query that names no image id is ignored, even during an upload: it neither replies
        // nor stores nor reads anything (iTerm2's `execute`, after a refused frame's chunk).
        if action == 'q' && nonzero_id(&cmd).is_none() {
            return;
        }
        if matches!(action, 'p' | 'd' | 'a' | 'f' | 'c') {
            match action {
                'p' => self.kitty_execute_put(&cmd),
                'd' => self.kitty_delete(&cmd),
                'a' if self.active_kitty().pending.is_some() => {
                    if let Some(p) = self.active_kitty_mut().pending.as_mut().filter(|p| !p.query) {
                        p.control = Some(combined(p.control, control_keys(&cmd)));
                    } else {
                        let id_val = nonzero_id(&cmd).unwrap_or(0);
                        let num_val = nonzero_num(&cmd).unwrap_or(0);
                        self.kitty_reply(
                            &cmd,
                            Err(format!("ENOENT:Animation command refers to non-existent image with id: {id_val} and number: {num_val}")),
                            None,
                        );
                    }
                }
                'f' if self.active_kitty().pending.is_some()
                    && cmd.char('t', 'd') == 'd'
                    && cmd.num('m') == Some(1)
                    && (nonzero_id(&cmd).is_none() || nonzero_num(&cmd).is_none()) =>
                {
                    self.kitty_continue_pending_with_frame(&cmd, &chunk_bytes);
                }
                'a' | 'f' | 'c' => self.kitty_animation(&cmd, &chunk_bytes),
                _ => unreachable!(),
            }
            return;
        }
        // kitty reads a file or temporary file at once and ignores m, so only direct data has chunks.
        let direct = cmd.char('t', 'd') == 'd';
        let more = cmd.num('m') == Some(1) && direct;
        let is_query = action == 'q';
        let mut reply_with_query: Option<Command> = None;
        let mut control = None;
        let active_budget = self.active_kitty().budget;
        let (cmd, predecoded) = match self.active_kitty_mut().pending.take() {
            Some(mut pend) if direct => {
                merge_chunk_q(&mut pend.first, &cmd);
                let pend_id = nonzero_id(&pend.first);
                let cmd_id = nonzero_id(&cmd);
                if !is_query && pend_id.is_some() && cmd_id.is_some() && pend_id != cmd_id {
                    if more {
                        self.kitty_reply(&cmd, Err("EINVAL:Image ID mismatch in chunked transmission".into()), None);
                        return;
                    }
                    self.kitty_start_transmit(&cmd);
                    if let Some(err) = format_error(&cmd) {
                        self.kitty_reply(&cmd, Err(err), None);
                        return;
                    }
                    (cmd, Some(chunk_bytes))
                } else if pend.query {
                    if is_query {
                        self.kitty_reply(&cmd, Err(FREED_IMAGE_CHUNK_ERROR.into()), None);
                    } else if !pend.started_by_query {
                        self.kitty_reply(&pend.first, Err(FREED_IMAGE_CHUNK_ERROR.into()), None);
                    }
                    return;
                } else {
                    let cap = active_budget.min(direct_data_capacity(&pend.first).unwrap_or(usize::MAX));
                    pend.raw_len = pend.raw_len.saturating_add(cmd.payload.len());
                    if pend.raw_len > self.limits.transfer || pend.decoded.len().saturating_add(chunk_bytes.len()) > cap {
                        if is_query {
                            // A query's reply names its own keys and q (`continueChunkedTransmission`).
                            self.kitty_reply(&cmd, Err(CHUNK_DATA_TOO_LARGE.into()), None);
                        } else {
                            apply_final_chunk_keys(&mut pend.first, &cmd);
                            self.kitty_reply(&pend.first, Err(CHUNK_DATA_TOO_LARGE.into()), None);
                        }
                        return;
                    }
                    pend.decoded.extend_from_slice(&chunk_bytes);
                    if more {
                        if is_query {
                            pend.query = true;
                        }
                        self.active_kitty_mut().pending = Some(pend);
                        return;
                    }
                    control = pend.control;
                    if is_query {
                        reply_with_query = Some(cmd);
                        (pend.first, Some(pend.decoded))
                    } else {
                        apply_final_chunk_keys(&mut pend.first, &cmd);
                        (pend.first, Some(pend.decoded))
                    }
                }
            }
            Some(_) | None if more => {
                if !matches!(action, 't' | 'T' | 'q') {
                    self.kitty_reply(&cmd, Err("EINVAL:Unknown action".into()), None);
                    return;
                }
                self.kitty_start_transmit(&cmd);
                if let Some(err) = format_error(&cmd) {
                    self.kitty_reply(&cmd, Err(err), None);
                    return;
                }
                let cap = active_budget.min(direct_data_capacity(&cmd).unwrap_or(usize::MAX));
                if cmd.payload.len() > self.limits.transfer || chunk_bytes.len() > cap {
                    self.kitty_reply(&cmd, Err(CHUNK_DATA_TOO_LARGE.into()), None);
                    return;
                }
                let raw_len = cmd.payload.len();
                let mut first = cmd;
                first.payload.clear();
                self.active_kitty_mut().pending = Some(Pending {
                    first,
                    decoded: chunk_bytes,
                    raw_len,
                    query: is_query,
                    started_by_query: is_query,
                    control: None,
                });
                return;
            }
            Some(_) | None => {
                self.kitty_start_transmit(&cmd);
                if direct && let Some(err) = format_error(&cmd) {
                    self.kitty_reply(&cmd, Err(err), None);
                    return;
                }
                (cmd, Some(chunk_bytes))
            }
        };
        let mut resolved_id = None;
        let pal = matches!(cmd.num('f'), Some(8 | 16)).then(|| self.kitty_indexed_palette());
        let budget = self.active_kitty().budget;
        // Asked as the command runs, not when its first chunk came.
        let remote = self.session_is_remote();
        let result = match cmd.char('a', 't') {
            'q' => decode_data(&cmd, predecoded, budget, pal.as_ref(), remote).map(|_| ()),
            a @ ('t' | 'T') => match decode_data(&cmd, predecoded, budget, pal.as_ref(), remote) {
                Err(e) => Err(e),
                Ok(pic) => {
                    let id = self.kitty_store(&cmd, pic);
                    resolved_id = Some(id);
                    if let Some(m) = self.active_kitty_mut().meta.get_mut(&id) {
                        m.control = control;
                    }
                    if a == 'T'
                        && let Err(e) = self.kitty_display(id, &cmd)
                        && e.starts_with("ENOSPC")
                        && reply_with_query.is_none()
                    {
                        // The picture is stored but could not be shown. Other display errors of
                        // a=T go unreported, as in kitty and iTerm2.
                        Err(e)
                    } else {
                        Ok(())
                    }
                }
            },
            _ => Err("EINVAL:Unknown action".into()),
        };
        if let Some(q_cmd) = reply_with_query {
            self.kitty_reply(&q_cmd, result, None);
        } else {
            self.kitty_reply(&cmd, result, resolved_id);
        }
    }

    fn kitty_feature_query(&mut self, cmd: &Command) {
        let id = nonzero_id(cmd);
        let num = nonzero_num(cmd);
        if id.is_some() && num.is_some() {
            self.kitty_reply(cmd, Err(BOTH_ID_AND_NUM.into()), None);
            return;
        }
        let Some(id) = id else { return };
        if cmd.num('q').unwrap_or(0) >= 1 {
            return;
        }
        let reported = feature_reported_keys(cmd);
        self.replies.extend_from_slice(format!("\x1b_Gi={id}{reported};OK\x1b\\").as_bytes());
    }

    /// What kitty does when a transmission starts (a whole command, or the first chunk): it
    /// frees the id-less images nothing shows, forgets what earlier retransmissions deleted,
    /// and, unless this is a query, deletes the image under the transmission's id with all its
    /// placements, whether or not the new data then loads.
    fn kitty_start_transmit(&mut self, cmd: &Command) {
        let action = cmd.char('a', 't');
        if !matches!(action, 't' | 'T' | 'q') {
            return;
        }
        {
            let k = self.active_kitty_mut();
            if !k.idless_free.is_empty() {
                let stale: Vec<u32> = k.idless_free.iter().copied().filter(|&i| !k.has_any_placement(i)).collect();
                for i in &stale {
                    k.free_image(*i);
                }
                if !stale.is_empty() {
                    sync_numbers(k);
                }
            }
            k.unloaded.clear();
        }
        if action == 'q' {
            return;
        }
        if let Some(id) = nonzero_id(cmd)
            && let Some(m) = self.active_kitty().meta.get(&id).cloned()
            && self.active_kitty().images.contains_key(&id)
        {
            self.kitty_drop_images(&[id]);
            let k = self.active_kitty_mut();
            k.free_image(id);
            k.unloaded.insert(id, (m.number, m.seq));
            sync_numbers(k);
            self.sync_kitty_term_flags();
        }
    }

    fn kitty_execute_put(&mut self, cmd: &Command) {
        let id_key = nonzero_id(cmd);
        let num_key = nonzero_num(cmd);
        if id_key.is_none() && num_key.is_none() {
            return;
        }
        if cmd.num('U') == Some(1) && cmd.num('P').is_some_and(|p| p != 0) {
            self.kitty_reply(
                cmd,
                Err("EINVAL:Put command creating a virtual placement cannot refer to a parent".into()),
                None,
            );
            return;
        }
        let id_val = id_key.unwrap_or(0);
        let num_val = num_key.unwrap_or(0);
        let resolved = if let Some(id) = id_key {
            let k = self.active_kitty();
            if k.images.contains_key(&id) {
                Some((id, true))
            } else if k.unloaded.contains_key(&id) {
                Some((id, false))
            } else {
                None
            }
        } else {
            self.resolve_by_number(num_key).map(|(id, stored, _)| (id, stored))
        };
        let Some((id, stored)) = resolved else {
            self.kitty_reply(
                cmd,
                Err(format!("ENOENT:Put command refers to non-existent image with id: {id_val} and number: {num_val}")),
                None,
            );
            return;
        };
        if !stored {
            self.kitty_reply(
                cmd,
                Err(format!("ENOENT:Put command refers to image with id: {id_val} that could not load its data")),
                Some(id),
            );
            return;
        }
        let res = self.kitty_display(id, cmd);
        let ok_id = res.is_ok().then_some(id);
        self.kitty_reply(cmd, res, ok_id);
    }

    fn named_image_is_indexed(&self, id: Option<u32>, num: Option<u32>) -> bool {
        let k = self.active_kitty();
        if let Some(id) = id {
            return k.indexed.contains_key(&id);
        }
        matches!(self.resolve_by_number(num), Some((id, true, _)) if k.indexed.contains_key(&id))
    }

    fn kitty_animation(&mut self, cmd: &Command, chunk_bytes: &[u8]) {
        let id_key = nonzero_id(cmd);
        let num_key = nonzero_num(cmd);
        if id_key.is_none() && num_key.is_none() {
            return;
        }
        let image_seq = if let Some(id) = id_key {
            let k = self.active_kitty();
            if k.images.contains_key(&id) {
                k.meta.get(&id).map(|m| m.seq)
            } else {
                k.unloaded.get(&id).map(|u| u.1)
            }
        } else {
            self.resolve_by_number(num_key).map(|(_, _, seq)| seq)
        };
        let Some(seq) = image_seq else {
            let id_val = id_key.unwrap_or(0);
            let num_val = num_key.unwrap_or(0);
            self.kitty_reply(
                cmd,
                Err(format!("ENOENT:Animation command refers to non-existent image with id: {id_val} and number: {num_val}")),
                None,
            );
            return;
        };
        match cmd.char('a', 't') {
            'a' => {
                if let Some(id) = self.stored_named_id(id_key, num_key) {
                    self.kitty_control(id, control_keys(cmd));
                }
            }
            'c' => {
                if self.named_image_is_indexed(id_key, num_key) {
                    self.kitty_reply(cmd, Err("EINVAL:Composition is not supported for indexed color images".into()), None);
                } else {
                    self.kitty_compose(cmd);
                }
            }
            'f' => {
                let p = cmd.num('p').filter(|&v| v != 0);
                let q = cmd.num('q').unwrap_or(0);
                if matches!(cmd.num('f'), Some(8 | 16)) || self.named_image_is_indexed(id_key, num_key) {
                    let r = cmd.num('r').filter(|&v| v != 0);
                    self.kitty_reply_raw(
                        id_key,
                        num_key,
                        p,
                        r,
                        q,
                        Err("EINVAL:Animation is not supported for indexed color images".into()),
                    );
                    return;
                }
                let r = cmd.num('r').unwrap_or(0);
                let frames = self.stored_id_by_seq(seq).map_or(1, |id| self.active_kitty().frame_count(id));
                let number = frame_number_in(r, frames);
                let direct = cmd.char('t', 'd') == 'd';
                let start_err = frame_load_start_error(cmd);
                let cap = if start_err.is_none() { frame_data_capacity(cmd, self.active_kitty().budget) } else { 0 };
                if let Some(err) = start_err.or_else(|| (direct && chunk_bytes.len() > cap).then(|| CHUNK_DATA_TOO_LARGE.into())) {
                    self.kitty_reply_raw(id_key, num_key, p, Some(number), q, Err(err));
                    return;
                }
                let mut first = cmd.clone();
                first.payload.clear();
                if direct && cmd.num('m') == Some(1) {
                    let load = FrameLoad { first, frame_number: number, image_seq: seq, data: chunk_bytes.to_vec(), capacity: cap };
                    if !self.kitty_keep_frame_load(load) {
                        self.kitty_reply_raw(id_key, num_key, p, Some(number), q, Err(NO_ROOM_NEW_FRAME.into()));
                    }
                    return;
                }
                let (result, number) = self.kitty_load_frame(&first, r, chunk_bytes.to_vec(), seq);
                self.kitty_reply_raw(id_key, num_key, p, Some(number), q, result);
            }
            _ => {}
        }
    }

    /// Keeps a transmitted picture under its id (a new one for an image number), dropping
    /// the least recently displayed pictures past the budget.
    fn kitty_store(&mut self, cmd: &Command, pic: DecodedKitty) -> u32 {
        let DecodedKitty { width: w, height: h, rgba: px, indexed } = pic;
        let k = self.active_kitty_mut();
        let num = nonzero_num(cmd);
        let id = match nonzero_id(cmd) {
            Some(i) => i,
            None => {
                loop {
                    k.next_id = k.next_id.wrapping_add(1).max(1 << 31);
                    if k.next_id != 0 && !k.images.contains_key(&k.next_id) && !k.unloaded.contains_key(&k.next_id) {
                        break;
                    }
                }
                k.next_id
            }
        };
        // A retransmission deleted the old image when it started and kept its number and place.
        let before = k.unloaded.remove(&id);
        let prev = k.meta.get(&id).cloned();
        let had_image = k.images.contains_key(&id);
        let kept_num = num
            .or_else(|| before.and_then(|b| b.0))
            .or_else(|| prev.as_ref().filter(|_| had_image).and_then(|m| m.number));
        let seq = if let Some(b) = before {
            b.1
        } else if let Some(p) = prev.filter(|_| had_image) {
            p.seq
        } else {
            k.seq += 1;
            k.seq
        };
        let idless = nonzero_id(cmd).is_none() && num.is_none();
        k.free_image(id);
        k.arrivals += 1;
        // An indexed image holds its index bytes too (iTerm2 counts them in the image's size).
        k.held += px.len() + indexed.as_ref().map_or(0, |i| i.indices.len());
        k.images.insert(id, (w, h, std::sync::Arc::new(px), k.arrivals));
        if let Some(idx) = indexed {
            k.indexed.insert(id, idx);
        }
        let opaque = cmd.num('f') == Some(24);
        k.meta.insert(id, ImageMeta { number: kept_num, seq, uid: crate::images::next_uid(), idless, opaque, control: None });
        if idless && !k.placed.contains_key(&id) {
            k.idless_free.insert(id);
        }
        let gone_images = k.evict_to_budget(id);
        if !gone_images.is_empty() || kept_num.is_some() {
            sync_numbers(k);
        }
        if !gone_images.is_empty() {
            // An evicted image takes its placements, and theirs, with it.
            self.kitty_drop_images(&gone_images);
        }
        self.sync_kitty_term_flags();
        // Refresh any placeholders already on screen waiting for this image.
        let _ = self.term_mut();
        id
    }

    /// Removes the placements with these store ids and every placement relative to them on the
    /// active screen and lets go of bitmaps nothing shows. Returns whether any placement went.
    fn kitty_drop_stores(&mut self, first: impl IntoIterator<Item = u32>) -> bool {
        let k = self.active_kitty_mut();
        let gone = k.with_dependents(first);
        if gone.is_empty() {
            return false;
        }
        k.remove_placements(&gone);
        self.prune_clearing(None);
        true
    }

    /// Removes every placement of these kitty images (direct, virtual, and held) on the active screen.
    fn kitty_drop_images(&mut self, ids: &[u32]) {
        let ids: std::collections::HashSet<u32> = ids.iter().copied().collect();
        let refs: Vec<u32> = {
            let k = self.active_kitty_mut();
            k.drop_held_where(|pl| ids.contains(&pl.image_id));
            let mut r: Vec<u32> = k.direct_placements.iter().filter(|p| ids.contains(&p.image_id)).map(|p| p.ref_id).collect();
            r.extend(k.virtual_placements.iter().filter(|v| ids.contains(&v.image_id)).map(|v| v.ref_id));
            r
        };
        self.kitty_drop_stores(refs);
    }

    /// Forgets direct placements whose rows left their screen's scrollback, whose alternate screen
    /// closed, or whose ancestor chain is broken.
    pub(crate) fn kitty_forget_gone_placements(&mut self) -> Option<std::collections::HashSet<u32>> {
        let alt_now = self.alt_screen();
        let primary_oldest_abs = self.term().primary_grid().dropped() as i64;
        let alt_oldest_abs = if alt_now { self.term().grid().dropped() as i64 } else { 0 };
        forget_gone_in(&mut self.kitty, false, alt_now, primary_oldest_abs, alt_oldest_abs);
        forget_gone_in(&mut self.alt_kitty, true, alt_now, primary_oldest_abs, alt_oldest_abs);
        None
    }

    /// Shows a stored picture at the cursor (or registers a `U=1` virtual placement): its source
    /// rectangle (x, y, w, h), in `c` columns and `r` rows when given; `C=1` leaves the cursor
    /// where it is.
    fn kitty_display(&mut self, id: u32, cmd: &Command) -> Result<(), String> {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::TermMode;
        let storage_limit = self.limits.images;
        let image_bytes_used = self.images.bytes();
        let alt_screen = self.alt_screen();
        let alt_epoch = if alt_screen { self.term().alt_epoch } else { 0 };
        let abs_base_before = self.abs_base();
        let cursor_before = self.term().grid().cursor.point;
        let (cw, ch) = self.cell_px();
        use alacritty_terminal::vte::ansi::Handler as _;
        let (cw, ch) = (cw as u32, ch as u32);
        let raw_x = cmd.num('x').unwrap_or(0);
        let raw_y = cmd.num('y').unwrap_or(0);
        let cols_req = cmd.num('c').filter(|&n| n > 0);
        let rows_req = cmd.num('r').filter(|&n| n > 0);
        let z_index = cmd.signed('z').unwrap_or(0);
        let parent_image = cmd.num('P').filter(|&p| p != 0);

        let (cc, cr, has_parent, new_bottom) = {
            let k = self.active_kitty_mut();
            k.touch(id);
            let (w, h, _, _) = k.images.get(&id).cloned().ok_or("ENOENT:No such image")?;
            let sw = cmd.num('w').filter(|v| *v > 0).unwrap_or_else(|| w.saturating_sub(raw_x)).min(w.saturating_sub(raw_x));
            let sh = cmd.num('h').filter(|v| *v > 0).unwrap_or_else(|| h.saturating_sub(raw_y)).min(h.saturating_sub(raw_y));
            let source_rect = (raw_x.min(w), raw_y.min(h), sw, sh);
            let is_idless = k.meta.get(&id).is_some_and(|m| m.idless);
            let pid = if is_idless { 0 } else { cmd.num('p').unwrap_or(0) };

            if cmd.num('U') == Some(1) {
                if parent_image.is_some() {
                    return Err("EINVAL:Put command creating a virtual placement cannot refer to a parent".into());
                }
                let eff_cw = cw.max(1) as usize;
                let eff_ch = ch.max(1) as usize;
                let c = cols_req.map_or_else(|| (w as usize).div_ceil(eff_cw).max(1), |v| v as usize);
                let r = rows_req.map_or_else(|| (h as usize).div_ceil(eff_ch).max(1), |v| v as usize);
                let mut old_refs = Vec::new();
                if pid != 0 {
                    if let Some(&r) = k.by_pair.get(&(id, pid, None)) {
                        old_refs.push(r);
                    }
                    if let Some(&r) = k.by_pair.get(&(id, pid, Some(alt_screen))) {
                        old_refs.push(r);
                    }
                } else if let Some(r) = k.virtual_placements.iter().rev().find(|vp| vp.image_id == id && vp.placement_id == 0).map(|vp| vp.ref_id) {
                    old_refs.push(r);
                }
                let new_ref_id = k.alloc_ref_id();
                if !old_refs.is_empty() {
                    for &old_ref in &old_refs {
                        k.remap_parent(old_ref, new_ref_id);
                    }
                    let gone: std::collections::HashSet<u32> = old_refs.into_iter().collect();
                    k.remove_placements(&gone);
                }
                // Per upstream 85c707f07, virtual placement placeholders show the whole image.
                k.add_virtual_placement(VirtualPlacement {
                    ref_id: new_ref_id,
                    image_id: id,
                    placement_id: pid,
                    source: (0, 0, w, h),
                    cols: c,
                    rows: r,
                    columns_req: cols_req,
                    rows_req,
                    z_index,
                });
                if k.evict_over_caps(id) {
                    self.sync_kitty_term_flags();
                }
                let _ = self.term_mut();
                return Ok(());
            }

            let parent_ref = if let Some(p_img) = parent_image {
                if !k.images.contains_key(&p_img) && !k.unloaded.contains_key(&p_img) {
                    return Err(format!("ENOPARENT:Put command refers to a parent image with id: {p_img} that does not exist"));
                }
                if !k.direct_placements.iter().any(|pl| !pl.in_primary_history && pl.image_id == p_img)
                    && !k.held_placements.values().any(|s| !s.in_primary_history && s.placements.iter().any(|pl| pl.image_id == p_img))
                    && !k.virtual_placements.iter().any(|vp| vp.image_id == p_img)
                {
                    return Err(format!("ENOPARENT:Put command refers to a parent image with id: {p_img} that has no placements"));
                }
                let req_pid = cmd.num('Q').unwrap_or(0);
                let (parent_pid, p_ref) = if req_pid == 0 {
                    let newest_direct = k
                        .direct_placements
                        .iter()
                        .rev()
                        .find(|pl| !pl.in_primary_history && pl.image_id == p_img)
                        .map(|pl| (pl.placement_id, pl.ref_id));
                    let newest_held = k
                        .held_placements
                        .values()
                        .filter(|s| !s.in_primary_history)
                        .flat_map(|s| s.placements.iter())
                        .filter(|pl| pl.image_id == p_img)
                        .max_by_key(|pl| pl.ref_id)
                        .map(|pl| (pl.placement_id, pl.ref_id));
                    let newest_virt = k.virtual_placements.iter().rev().find(|vp| vp.image_id == p_img).map(|vp| (vp.placement_id, vp.ref_id));
                    [newest_direct, newest_held, newest_virt]
                        .into_iter()
                        .flatten()
                        .max_by_key(|&(_, rid)| rid)
                        .unwrap()
                } else if let Some(&p_ref) = k
                    .by_pair
                    .get(&(p_img, req_pid, Some(alt_screen)))
                    .or_else(|| k.by_pair.get(&(p_img, req_pid, None)))
                {
                    (req_pid, p_ref)
                } else if let Some(h_pl) = k
                    .held_placements
                    .values()
                    .filter(|s| !s.in_primary_history)
                    .flat_map(|s| s.placements.iter())
                    .find(|pl| pl.image_id == p_img && pl.placement_id == req_pid)
                {
                    (req_pid, h_pl.ref_id)
                } else {
                    return Err(format!(
                        "ENOPARENT:Put command refers to a parent image placement with id: {p_img} and placement id: {req_pid} that does not exist"
                    ));
                };
                if p_img == id && pid != 0 && parent_pid == pid {
                    return Err("EINVAL:Put command refers to itself as its own parent".into());
                }
                if pid != 0 {
                    let mut cur = p_ref;
                    for _ in 0..=MAX_PARENT_DEPTH + 1 {
                        if k.store_pair.get(&cur) == Some(&(id, pid)) {
                            return Err("ECYCLE:This parent reference creates a cycle".into());
                        }
                        let Some(&next) = k.placement_parents.get(&cur) else { break };
                        cur = next;
                    }
                }
                let mut depth = 0usize;
                let mut cur = p_ref;
                loop {
                    depth += 1;
                    match k.placement_parents.get(&cur) {
                        Some(&next) if depth <= MAX_PARENT_DEPTH => cur = next,
                        _ => break,
                    }
                }
                if depth >= MAX_PARENT_DEPTH {
                    return Err("ETOODEEP:Too many levels of parent references".into());
                }
                Some(p_ref)
            } else {
                None
            };

            let storage_need = (sw as usize).saturating_mul(sh as usize).saturating_mul(4);
            if image_bytes_used.saturating_add(storage_need) > storage_limit {
                return Err(DATA_TOO_LARGE.into());
            }
            let raw_ox = cmd.num('X').unwrap_or(0);
            let raw_oy = cmd.num('Y').unwrap_or(0);
            let (pixel_offset, clamped_at_put) = if cw > 0 && ch > 0 {
                ((raw_ox.min(cw - 1), raw_oy.min(ch - 1)), true)
            } else {
                ((raw_ox, raw_oy), false)
            };
            let cursor_abs_line = abs_base_before + cursor_before.line.0 as i64;
            let cursor_col = cursor_before.column.0 as i32;
            let mut old_refs = Vec::new();
            if pid != 0 {
                if let Some(&r) = k.by_pair.get(&(id, pid, Some(alt_screen))) {
                    old_refs.push(r);
                }
                if let Some(&r) = k.by_pair.get(&(id, pid, None)) {
                    old_refs.push(r);
                }
            }
            let ref_id = k.alloc_ref_id();
            if pid != 0 {
                for h_pl in k.drop_held_where(|pl| !pl.in_primary_history && pl.image_id == id && pl.placement_id == pid) {
                    k.remap_parent(h_pl.ref_id, ref_id);
                }
            }
            let origin = if let Some(p_ref) = parent_ref {
                PlacementOrigin::Relative { parent_ref_id: p_ref, dx: cmd.signed('H').unwrap_or(0), dy: cmd.signed('V').unwrap_or(0) }
            } else {
                PlacementOrigin::Absolute { abs_line: cursor_abs_line, col: cursor_col }
            };
            let mut pl = DirectPlacement {
                ref_id,
                image_id: id,
                placement_id: pid,
                image_seq: k.meta.get(&id).map_or(0, |m| m.seq),
                z_index,
                pixel_offset,
                clamped_at_put,
                source_rect,
                columns: cols_req,
                rows: rows_req,
                covered_cols: 0,
                covered_rows: 0,
                cursor_at_put: (cursor_abs_line, cursor_col),
                origin,
                rows_clipped_at_region_top: 0,
                visible_rows: None,
                alt_screen,
                alt_epoch,
                in_primary_history: false,
            };
            let eff_cell = (cw.max(1) as f32, ch.max(1) as f32);
            let (cc, cr) = pl.covered_cells(eff_cell);
            pl.covered_cols = cc;
            pl.covered_rows = cr;
            if let Some(p_ref) = parent_ref {
                k.placement_parents.insert(ref_id, p_ref);
            }
            k.add_direct_placement(pl);
            // The new bottom row, if it is the only change to the primary screen's lowest row.
            let new_bot = cursor_abs_line + i64::from(cr.max(1)) - 1;
            let mut bottom_known = !alt_screen && parent_ref.is_none();
            // One placement per image and placement id on this screen: the new one replaces the old, and children follow it.
            if !old_refs.is_empty() {
                for &old_ref in &old_refs {
                    k.remap_parent(old_ref, ref_id);
                    // A replaced placement lower than the new one may have been the lowest row.
                    if let Some(old) = k.direct_placements.iter().find(|p| p.ref_id == old_ref)
                        && !old.in_primary_history
                        && old.abs_row_bounds().is_some_and(|(_, bot)| bot > new_bot)
                    {
                        bottom_known = false;
                    }
                }
                let gone: std::collections::HashSet<u32> = old_refs.into_iter().collect();
                k.remove_placements(&gone);
            }
            if k.evict_over_caps(id) {
                bottom_known = false;
            }
            (cc, cr, parent_ref.is_some(), bottom_known.then_some(new_bot))
        };
        // A put only adds a row, so the lowest row needs no rescan of every placement.
        match new_bottom {
            Some(bot) => {
                use alacritty_terminal::grid::Dimensions;
                let base = self.term.primary_grid().dropped() as i64 + self.term.primary_grid().history_size() as i64;
                self.term.kitty_watching = true;
                if bot >= base {
                    self.term.kitty_primary_bottom_abs = self.term.kitty_primary_bottom_abs.max(bot);
                }
            }
            None => self.sync_kitty_term_flags(),
        }
        // Showing an image counts as drawn output, so a later cursor move above does not save into scrollback.
        self.term_mut().printed = self.term_mut().printed.wrapping_add(1);
        let move_cursor = !has_parent && cmd.num('C') != Some(1);
        if move_cursor {
            let t = self.term();
            let width = t.columns() as isize;
            let height = t.screen_lines() as isize;
            let sr = t.scroll_region();
            let (scroll_top, scroll_bottom) = (sr.start.0 as isize, sr.end.0 as isize - 1);
            let cursor_x = if t.grid().cursor.input_needs_wrap { width } else { cursor_before.column.0 as isize };
            let cursor_y = cursor_before.line.0 as isize;
            let origin_mode = t.mode().contains(TermMode::ORIGIN);
            let alt = t.mode().contains(TermMode::ALT_SCREEN);
            let lines_go_to_scrollback = !alt && scroll_top == 0;
            let scrollback_capacity = t.grid().max_scroll_limit();
            let has_row_scroll_region = scroll_top > 0 || scroll_bottom < height - 1;
            let lr_active = t.lr_active();
            let dx = cc as isize;
            let dy = cr.saturating_sub(1) as isize;
            let mv = KittyCursorMove::compute(
                cursor_x,
                cursor_y,
                dx,
                dy,
                width,
                height,
                scroll_top,
                scroll_bottom,
                origin_mode,
                lines_go_to_scrollback,
                scrollback_capacity,
                has_row_scroll_region,
            );
            if mv.line_feeds > 0 {
                let grid = self.term_mut().grid_mut();
                grid.cursor.point = alacritty_terminal::index::Point::new(Line(scroll_bottom as i32), Column(mv.x));
                grid.cursor.input_needs_wrap = false;
                for _ in 0..mv.line_feeds {
                    self.term_mut().linefeed();
                }
                self.apply_kitty_ops();
            }
            if mv.image_only_lines > 0 && !lr_active {
                let screen_top = self.abs_base();
                let k = self.active_kitty_mut();
                if lines_go_to_scrollback {
                    k.shift_placements(Some(false), screen_top, -(mv.image_only_lines as i64));
                } else {
                    k.scroll_region(screen_top, screen_top + height as i64 - 1, -(mv.image_only_lines as i64), false);
                }
                self.sync_kitty_term_flags();
            }
            let grid = self.term_mut().grid_mut();
            grid.cursor.point = alacritty_terminal::index::Point::new(Line(mv.y), Column(mv.x));
            grid.cursor.input_needs_wrap = false;
        } else {
            self.term_mut().grid_mut().cursor.input_needs_wrap = false;
        }
        Ok(())
    }

    /// Removes placements from the screen, chosen by `d` (upper and lower case alike, and
    /// uppercase also frees the stored images; id-less images are freed when no placements remain).
    fn kitty_delete(&mut self, cmd: &Command) {
        use alacritty_terminal::grid::Dimensions;
        let raw_d = cmd.char('d', 'a');
        if !is_known_delete_letter(raw_d) {
            return;
        }
        let alt_screen = self.alt_screen();
        // Any known delete command abandons a chunked upload or frame in progress.
        {
            let k = if alt_screen { &mut self.alt_kitty } else { &mut self.kitty };
            k.pending = None;
            k.drop_frame_load();
        }
        let which = raw_d.to_ascii_lowercase();
        let free_images = raw_d.is_ascii_uppercase();
        if which == 'f' {
            self.kitty_delete_frame(cmd, free_images);
            return;
        }
        let g = self.term().grid();
        let screen_cols = g.columns() as i64;
        let screen_lines = g.screen_lines() as i64;
        let history_lines = g.history_size() as i64;
        let cursor = g.cursor.point;
        let abs_base = self.abs_base();
        let has_virtual = !self.active_kitty().virtual_placements.is_empty();
        let anchors = if has_virtual {
            crate::scene::screen_placeholder_anchors(self)
        } else {
            HashMap::new()
        };
        let resolved_by_num = if which == 'n' { self.resolve_by_number(nonzero_num(cmd)) } else { None };
        let k = if alt_screen { &mut self.alt_kitty } else { &mut self.kitty };
        let by_ref: HashMap<u32, &DirectPlacement> =
            k.direct_placements.iter().filter(|p| !p.in_primary_history).map(|p| (p.ref_id, p)).collect();
        let virt_by_ref: HashMap<u32, &VirtualPlacement> = k.virtual_placements.iter().map(|v| (v.ref_id, v)).collect();
        // Resolved `(col0, row0, col1, row1)` covered cell bounds for a direct placement.
        let rect_of = |pl: &DirectPlacement| -> Option<(i64, i64, i64, i64)> {
            let (abs_line, col) = k.resolve_direct_cell(pl, &by_ref, &virt_by_ref, Some(&anchors))?;
            let vis_lo = pl.visible_rows.as_ref().map_or(0, |r| r.start as i64);
            let vis_hi = pl.visible_rows.as_ref().map_or(pl.covered_rows as i64, |r| r.end as i64);
            Some((col, abs_line + vis_lo, col + pl.covered_cols as i64, abs_line + vis_hi))
        };
        let at = |x: u32, y: u32, filter_z: Option<i32>| -> Vec<u32> {
            if x == 0 || y == 0 || x as i64 > screen_cols || y as i64 > screen_lines {
                return Vec::new();
            }
            let target_col = x as i64 - 1;
            let target_line = abs_base + y as i64 - 1;
            k.direct_placements
                .iter()
                .filter(|pl| {
                    !pl.in_primary_history
                        && filter_z.is_none_or(|z| pl.z_index == z)
                        && rect_of(pl).is_some_and(|(c0, r0, c1, r1)| target_col >= c0 && target_col < c1 && target_line >= r0 && target_line < r1)
                })
                .map(|pl| pl.ref_id)
                .collect()
        };
        let mut candidates: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let gone: Vec<u32> = match which {
            'a' => k
                .direct_placements
                .iter()
                .filter(|pl| {
                    !pl.in_primary_history
                        && rect_of(pl).is_some_and(|(c0, r0, c1, r1)| {
                            let c1 = c1.max(c0 + 1);
                            let r1 = r1.max(r0 + 1);
                            c0 < screen_cols && c1 > 0 && r0 < abs_base + screen_lines && r1 > abs_base
                        })
                })
                .map(|pl| pl.ref_id)
                .collect(),
            'i' => {
                let Some(id) = nonzero_id(cmd) else { return };
                let p = cmd.num('p').filter(|&v| v != 0);
                if free_images && p.is_none() {
                    k.unloaded.remove(&id);
                    candidates.insert(id);
                }
                let mut matched: Vec<u32> = k
                    .direct_placements
                    .iter()
                    .filter(|pl| !pl.in_primary_history && pl.image_id == id && p.is_none_or(|p| p == pl.placement_id))
                    .map(|pl| pl.ref_id)
                    .collect();
                for vp in &k.virtual_placements {
                    if vp.image_id == id && p.is_none_or(|p| p == vp.placement_id) {
                        candidates.insert(vp.image_id);
                        matched.push(vp.ref_id);
                    }
                }
                let held_gone = k.drop_held_where(|pl| !pl.in_primary_history && pl.image_id == id && p.is_none_or(|p| p == pl.placement_id));
                for pl in held_gone {
                    candidates.insert(pl.image_id);
                    matched.push(pl.ref_id);
                }
                matched
            }
            'n' => {
                let p = cmd.num('p').filter(|&v| v != 0);
                match resolved_by_num {
                    Some((id, false, _)) => {
                        if free_images && p.is_none() {
                            k.unloaded.remove(&id);
                        }
                        Vec::new()
                    }
                    Some((id, true, _)) => {
                        if free_images && p.is_none() {
                            candidates.insert(id);
                        }
                        let mut matched: Vec<u32> = k
                            .direct_placements
                            .iter()
                            .filter(|pl| !pl.in_primary_history && pl.image_id == id && p.is_none_or(|p| p == pl.placement_id))
                            .map(|pl| pl.ref_id)
                            .collect();
                        for vp in &k.virtual_placements {
                            if vp.image_id == id && p.is_none_or(|p| p == vp.placement_id) {
                                candidates.insert(vp.image_id);
                                matched.push(vp.ref_id);
                            }
                        }
                        let held_gone = k.drop_held_where(|pl| !pl.in_primary_history && pl.image_id == id && p.is_none_or(|p| p == pl.placement_id));
                        for pl in held_gone {
                            candidates.insert(pl.image_id);
                            matched.push(pl.ref_id);
                        }
                        matched
                    }
                    None => Vec::new(),
                }
            }
            'r' => {
                let (lo, hi) = (cmd.num('x').unwrap_or(0), cmd.num('y').unwrap_or(0));
                let in_range = |id: u32, kitty: &Kitty| -> bool {
                    id != 0 && !kitty.meta.get(&id).is_some_and(|m| m.idless) && (lo..=hi).contains(&id)
                };
                let matching_ids: std::collections::HashSet<u32> = k.images.keys().copied().filter(|&id| in_range(id, k)).collect();
                if free_images && cmd.num('p').unwrap_or(0) == 0 {
                    k.unloaded.retain(|id, _| !(*id != 0 && (lo..=hi).contains(id)));
                    candidates.extend(matching_ids.iter().copied());
                }
                let mut matched: Vec<u32> = k
                    .direct_placements
                    .iter()
                    .filter(|pl| !pl.in_primary_history && matching_ids.contains(&pl.image_id))
                    .map(|pl| pl.ref_id)
                    .collect();
                for vp in &k.virtual_placements {
                    if matching_ids.contains(&vp.image_id) {
                        candidates.insert(vp.image_id);
                        matched.push(vp.ref_id);
                    }
                }
                let held_gone = k.drop_held_where(|pl| !pl.in_primary_history && matching_ids.contains(&pl.image_id));
                for pl in held_gone {
                    candidates.insert(pl.image_id);
                    matched.push(pl.ref_id);
                }
                matched
            }
            'c' => at(cursor.column.0 as u32 + 1, cursor.line.0.max(0) as u32 + 1, None),
            'p' => at(cmd.num('x').unwrap_or(0), cmd.num('y').unwrap_or(0), None),
            'q' => at(cmd.num('x').unwrap_or(0), cmd.num('y').unwrap_or(0), Some(cmd.signed('z').unwrap_or(0))),
            'x' => {
                let n = cmd.num('x').unwrap_or(0) as i64;
                if n > 0 && n <= screen_cols {
                    let target_col = n - 1;
                    let top_abs = abs_base - history_lines;
                    let bot_abs = abs_base + screen_lines;
                    let mut matched: Vec<u32> = k
                        .direct_placements
                        .iter()
                        .filter(|pl| {
                            !pl.in_primary_history
                                && rect_of(pl).is_some_and(|(c0, r0, c1, r1)| target_col >= c0 && target_col < c1 && r1 > top_abs && r0 < bot_abs && r1 > r0)
                        })
                        .map(|pl| pl.ref_id)
                        .collect();
                    let held_gone = k.drop_held_where(|pl| {
                        !pl.in_primary_history
                            && matches!(pl.origin, PlacementOrigin::Absolute { col, .. } if i64::from(col) <= target_col && target_col < i64::from(col) + i64::from(pl.covered_cols))
                    });
                    for pl in held_gone {
                        candidates.insert(pl.image_id);
                        matched.push(pl.ref_id);
                    }
                    matched
                } else {
                    Vec::new()
                }
            }
            'y' => {
                let n = cmd.num('y').unwrap_or(0) as i64;
                if n > 0 && n <= screen_lines {
                    let target_line = abs_base + n - 1;
                    k.direct_placements
                        .iter()
                        .filter(|pl| {
                            !pl.in_primary_history
                                && rect_of(pl).is_some_and(|(c0, r0, c1, r1)| c1 > c0 && target_line >= r0 && target_line < r1)
                        })
                        .map(|pl| pl.ref_id)
                        .collect()
                } else {
                    Vec::new()
                }
            }
            'z' => {
                let z = cmd.signed('z').unwrap_or(0);
                let mut matched: Vec<u32> = k
                    .direct_placements
                    .iter()
                    .filter(|pl| !pl.in_primary_history && pl.z_index == z)
                    .map(|pl| pl.ref_id)
                    .collect();
                let held_gone = k.drop_held_where(|pl| !pl.in_primary_history && pl.z_index == z);
                for pl in held_gone {
                    candidates.insert(pl.image_id);
                    matched.push(pl.ref_id);
                }
                matched
            }
            _ => Vec::new(),
        };
        if !gone.is_empty() {
            let imgs = k.remove_with_dependents(gone);
            candidates.extend(imgs);
        }
        let mut freed = false;
        for cid in candidates {
            let is_idless = k.meta.get(&cid).is_some_and(|m| m.idless);
            if (free_images || is_idless) && !k.has_any_placement(cid) && k.images.contains_key(&cid) {
                k.free_image(cid);
                freed = true;
            }
        }
        if freed || free_images {
            sync_numbers(k);
        }
        self.sync_kitty_term_flags();
        let _ = self.term_mut();
    }

    /// Refreshes LRU recency for every kitty image whose pixels appear in `quads`.
    /// Uses a fixed stack buffer so frame drawing never allocates.
    pub fn touch_drawn_kitty(&mut self, quads: &[crate::scene::ImageQuad]) {
        if (self.kitty.images.is_empty() && self.alt_kitty.images.is_empty()) || quads.is_empty() {
            return;
        }
        let mut seen = [0u64; 16];
        let mut n = 0usize;
        for q in quads {
            let uid = q.key.0;
            if uid == 0 || seen[..n].contains(&uid) {
                continue;
            }
            if n < seen.len() {
                seen[n] = uid;
                n += 1;
            }
            if let Some(id) = self.kitty.meta.iter().find(|(_, m)| m.uid == uid).map(|(id, _)| *id) {
                self.kitty.touch(id);
            } else if let Some(id) = self.alt_kitty.meta.iter().find(|(_, m)| m.uid == uid).map(|(id, _)| *id) {
                self.alt_kitty.touch(id);
            }
        }
    }

    /// The 256-entry RGB palette used by `f=8` and `f=16` indexed kitty images: indices 0..248
    /// from the 256-color table (including OSC 4 overrides), and 248..256 from kitty's special
    /// colors (background, foreground, selection, selected text, cursor, cursor text, link, fg).
    pub(crate) fn kitty_indexed_palette(&self) -> [u8; 768] {
        use alacritty_terminal::vte::ansi::NamedColor;
        let colors = self.term.colors();
        let mut rgb = [0u8; 768];
        for i in 0..248usize {
            let c = colors[i].unwrap_or_else(|| self.palette.indexed(i as u8));
            rgb[i * 3] = c.r;
            rgb[i * 3 + 1] = c.g;
            rgb[i * 3 + 2] = c.b;
        }
        let bg = colors[NamedColor::Background].unwrap_or(self.palette.bg);
        let fg = colors[NamedColor::Foreground].unwrap_or(self.palette.fg);
        let cursor = colors[NamedColor::Cursor].unwrap_or(self.palette.cursor);
        let specials = [
            bg,
            fg,
            self.palette.selection,
            self.palette.selected_text.unwrap_or(bg),
            if self.palette.smart_cursor { fg } else { cursor },
            if self.palette.smart_cursor { bg } else { self.palette.cursor_text },
            self.palette.link,
            fg,
        ];
        for (offset, c) in specials.into_iter().enumerate() {
            let base = (248 + offset) * 3;
            rgb[base] = c.r;
            rgb[base + 1] = c.g;
            rgb[base + 2] = c.b;
        }
        rgb
    }

    /// Recolors stored and placed `f=8`/`f=16` indexed kitty images when the palette changed.
    pub(crate) fn recolor_indexed_kitty(&mut self) -> bool {
        if self.kitty.indexed.is_empty() && self.alt_kitty.indexed.is_empty() {
            return false;
        }
        let pal = self.kitty_indexed_palette();
        let mut changed = false;
        for k in [&mut self.kitty, &mut self.alt_kitty] {
            for (&id, idx) in &mut k.indexed {
                if idx.palette == pal {
                    continue;
                }
                let pixels = (idx.width as usize) * (idx.height as usize);
                let rgba = std::sync::Arc::new(indexed_to_rgba(&idx.indices, pixels, idx.has_alpha, &pal));
                idx.palette = pal;
                if let Some(entry) = k.images.get_mut(&id) {
                    entry.2 = rgba;
                }
                if let Some(meta) = k.meta.get_mut(&id) {
                    meta.uid = crate::images::next_uid();
                }
                changed = true;
            }
        }
        if !changed {
            return false;
        }
        self.bump_ticks();
        true
    }

    fn kitty_reply(&mut self, cmd: &Command, result: Result<(), String>, resolved_id: Option<u32>) {
        let quiet = cmd.num('q').unwrap_or(0);
        let (i, n) = (nonzero_id(cmd), nonzero_num(cmd));
        if i.is_none() && n.is_none() {
            return;
        }
        let action = cmd.char('a', 't');
        let p = (action != 'q').then(|| cmd.num('p').filter(|&p| p != 0)).flatten();
        let r = matches!(action, 'f' | 'a').then(|| cmd.num('r').filter(|&r| r != 0)).flatten();
        self.kitty_reply_raw(i.or(resolved_id), n, p, r, quiet, result);
    }

    fn kitty_reply_raw(
        &mut self,
        i_reply: Option<u32>,
        n: Option<u32>,
        p: Option<u32>,
        r: Option<u32>,
        quiet: u32,
        result: Result<(), String>,
    ) {
        if i_reply.is_none() && n.is_none() {
            return;
        }
        let text = match result {
            Ok(()) if quiet >= 1 => return,
            Err(_) if quiet >= 2 => return,
            Ok(()) => "OK".to_string(),
            Err(e) => e,
        };
        let mut head = Vec::new();
        if let Some(i) = i_reply {
            head.push(format!("i={i}"));
        }
        if let Some(n) = n {
            head.push(format!("I={n}"));
        }
        if let Some(p) = p {
            head.push(format!("p={p}"));
        }
        if let Some(r) = r {
            head.push(format!("r={r}"));
        }
        // kitty ends some messages with a newline, which a reply carries as a space.
        let text = text.replace('\n', " ");
        self.replies.extend_from_slice(format!("\x1b_G{};{text}\x1b\\", head.join(",")).as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use base64::Engine;

    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    fn send(s: &mut Screen, keys: &str, data: &[u8]) -> String {
        String::from_utf8(s.feed(format!("\x1b_G{keys};{}\x1b\\", b64(data)).as_bytes())).unwrap()
    }

    #[test]
    fn kitty_keys_parse() {
        let c = parse(b"a=T,f=100,i=5,q=2;AAAA").unwrap();
        assert_eq!((c.char('a', 't'), c.num('f'), c.num('i'), c.num('q')), ('T', Some(100), Some(5), Some(2)));
        assert_eq!(c.payload, b"AAAA");
        assert_eq!(parse(b"i=1").unwrap().payload, b"");
        assert!(parse(b"a").is_err());
    }

    #[test]
    fn transmit_and_display_places_tiles() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(1, 1);
        let reply = send(&mut s, "a=T,f=24,s=2,v=1,i=3", &[255, 0, 0, 0, 0, 255]);
        assert_eq!(reply, "\x1b_Gi=3;OK\x1b\\");
        assert_eq!(s.kitty.direct_placements.len(), 1);
        assert_eq!((s.kitty.direct_placements[0].covered_cols, s.kitty.direct_placements[0].covered_rows), (2, 1));
        let mut f = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 20.0, h: 6.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::pane_with(&mut f, &s, rect, (1.0, 1.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.images_over.len(), 1);
        assert_eq!(f.images_over[0].rect, crate::layout::Rect { x: 0.0, y: 0.0, w: 2.0, h: 1.0 });
        // Transmit only, then show it with a=p.
        let mut t = Screen::new(20, 6);
        t.set_cell_px(1, 1);
        assert_eq!(send(&mut t, "a=t,f=32,s=1,v=1,i=9", &[1, 2, 3, 4]), "\x1b_Gi=9;OK\x1b\\");
        assert!(t.kitty.direct_placements.is_empty());
        assert_eq!(send(&mut t, "a=p,i=9,c=3,r=2", b""), "\x1b_Gi=9;OK\x1b\\");
        assert_eq!(t.kitty.direct_placements.len(), 1);
        assert_eq!((t.kitty.direct_placements[0].covered_cols, t.kitty.direct_placements[0].covered_rows), (3, 2));
        let mut ft = crate::scene::Frame::default();
        crate::scene::pane_with(&mut ft, &t, rect, (1.0, 1.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(ft.images_over.len(), 1);
        assert_eq!(ft.images_over[0].rect, crate::layout::Rect { x: 0.0, y: 0.0, w: 3.0, h: 2.0 });
    }

    #[test]
    fn chunks_and_zlib_assemble() {
        use std::io::Write;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[9, 9, 9, 255]).unwrap();
        let text = b64(&z.finish().unwrap());
        let (a, b) = text.split_at(text.len() / 2);
        let mut s = Screen::new(20, 6);
        let r1 = s.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,o=z,i=4,m=1;{a}\x1b\\").as_bytes());
        assert!(r1.is_empty(), "no answer while chunks come");
        let r2 = String::from_utf8(s.feed(format!("\x1b_Gm=0;{b}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r2, "\x1b_Gi=4;OK\x1b\\");
        assert_eq!(s.kitty.images.get(&4).map(|i| i.2[0]), Some(9));
    }

    #[test]
    fn deletes_by_id() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(1, 1);
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 20.0, h: 6.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        send(&mut s, "a=T,f=32,s=1,v=1,i=3,q=2", &[1, 2, 3, 4]);
        assert_eq!(s.kitty.direct_placements.len(), 1);
        send(&mut s, "a=d,d=i,i=3,q=2", b"");
        assert!(s.kitty.direct_placements.is_empty());
        let mut f1 = crate::scene::Frame::default();
        crate::scene::pane_with(&mut f1, &s, rect, (1.0, 1.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(f1.images_over.is_empty());
        send(&mut s, "a=T,f=32,s=1,v=1,i=5,q=2", &[1, 2, 3, 4]);
        assert_eq!(s.kitty.direct_placements.len(), 1);
        send(&mut s, "a=d,q=2", b"");
        assert!(s.kitty.direct_placements.is_empty());
        let mut f2 = crate::scene::Frame::default();
        crate::scene::pane_with(&mut f2, &s, rect, (1.0, 1.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(f2.images_over.is_empty());
    }

    #[test]
    fn bad_kitty_commands_reply_errors() {
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,f=24,s=2,v=2,i=4", &[1, 2, 3]), "\x1b_Gi=4;ENODATA:Insufficient image data: 3 < 12\x1b\\");
        assert!(send(&mut s, "a=t,t=s,i=4", b"/shm").contains("EINVAL"));
        assert!(send(&mut s, "a=t,f=32,s=100000,v=100000,i=4", &[0; 16]).contains("EINVAL"));
        assert!(send(&mut s, "a=p,i=77", b"").contains("ENOENT"));
        assert!(s.feed(b"\x1b_Ga=t,f=32,i=4;!!!\x1b\\").starts_with(b"\x1b_Gi=4;E"));
        assert_eq!(send(&mut s, "a=t,f=24,s=2,v=2", &[1]), "", "no id, no answer");
        let _ = s.feed(b"\x1b_G\x1b\\\x1b_Gzz,,==;\x1b\\");
    }

    #[test]
    fn quiet_levels() {
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=1,q=1", &[1, 2, 3, 4]), "");
        assert!(send(&mut s, "a=t,f=24,s=9,v=9,i=1,q=1", &[1]).contains("ENODATA:Insufficient image data: 1 < 243"));
        assert_eq!(send(&mut s, "a=t,f=24,s=9,v=9,i=1,q=2", &[1]), "");
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1,i=31", &[1, 2, 3, 4]), "\x1b_Gi=31;OK\x1b\\");
        assert!(!s.kitty.images.contains_key(&31), "a query stores nothing");
    }

    #[test]
    fn huge_delete_coordinates_are_harmless() {
        let mut s = Screen::new(20, 6);
        for keys in ["a=d,d=y,y=3000000000", "a=d,d=p,x=1,y=2147483649", "a=d,d=x,x=4294967295", "a=d,d=q,x=99,y=99", "a=d,d=c"] {
            send(&mut s, keys, b"");
        }
    }

    #[test]
    fn file_media_refuse_what_they_should() {
        let _td = TempDir::new("t");
        let tmp = _td.to_path_buf();
        let d = tmp.join(format!("termurion-kitty-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut s = Screen::new(20, 6);
        let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
        // A folder, a share, and a missing file all get the same answer.
        let folder = send(&mut s, "a=q,t=f,f=100,i=1", path(&d).as_bytes());
        let share = send(&mut s, "a=q,t=f,f=100,i=1", b"\\\\server\\share\\x.png");
        // The share spelled so that every OS reads it as absolute.
        assert_eq!(share, send(&mut s, "a=q,t=f,f=100,i=1", b"//server/share/x.png"));
        let missing = send(&mut s, "a=q,t=f,f=100,i=1", path(&d.join("none.png")).as_bytes());
        let text = d.join("words.txt");
        std::fs::write(&text, "not an image").unwrap();
        let not_image = send(&mut s, "a=q,t=f,f=100,i=1", path(&text).as_bytes());
        assert!(folder.contains("EBADF"), "{folder}");
        assert_eq!(folder, share);
        assert_eq!(folder, missing);
        assert_eq!(folder, not_image, "no answer tells whether a file exists");
        // t=t deletes only temporary files in the temp folder.
        let outside = std::env::current_dir().unwrap().join("tty-graphics-protocol-keep.bin");
        std::fs::write(&outside, [1, 2, 3, 4]).unwrap();
        assert!(send(&mut s, "a=t,t=t,f=32,s=1,v=1,i=2", path(&outside).as_bytes()).contains("EBADF"));
        assert!(outside.exists(), "a file outside the temp folder is never deleted");
        std::fs::remove_file(&outside).unwrap();
        let inside = tmp.join(format!("tty-graphics-protocol-{}.bin", std::process::id()));
        std::fs::write(&inside, [1, 2, 3, 4]).unwrap();
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=1,v=1,i=2", path(&inside).as_bytes()), "\x1b_Gi=2;OK\x1b\\");
        assert!(!inside.exists());
    }

    #[test]
    fn windows_config_folder_is_refused() {
        let root = "C:\\Windows";
        for p in ["C:\\Windows\\System32\\config", "C:\\Windows\\System32\\config\\SAM", "c:/windows/system32/CONFIG/sam", "\\\\?\\C:\\Windows\\System32\\config\\SYSTEM", "C:\\Windows\\System32\\config\\"] {
            assert!(in_windows_config(p, root), "{p}");
        }
        for p in ["C:\\Windows\\System32\\configs\\x", "C:\\Windows\\System32\\drivers\\x.png", "C:\\Windows\\Web\\x.png", "C:\\Users\\u\\config\\x.png", "D:\\Windows\\System32\\config\\SAM"] {
            assert!(!in_windows_config(p, root), "{p}");
        }
        // A system folder on another drive is that drive's.
        assert!(in_windows_config("D:\\WINNT\\System32\\config\\SAM", "D:\\WINNT"));
    }

    #[test]
    fn ssh_folder_is_refused_on_windows_too() {
        for p in ["C:\\Users\\u\\.ssh\\id_ed25519", "C:\\Users\\u\\.SSH", "\\\\?\\C:\\Users\\u\\.ssh\\x.png", "c:/users/u/.ssh/x.png"] {
            assert!(has_ssh_component(p), "{p}");
        }
        for p in ["C:\\Users\\u\\ssh\\x.png", "C:\\Users\\u\\x.ssh\\y.png", "C:\\Users\\u\\.sshx\\y.png", "C:\\Users\\u\\pic.png"] {
            assert!(!has_ssh_component(p), "{p}");
        }
    }

    #[cfg(not(unix))]
    #[test]
    fn windows_read_refuses_a_file_under_ssh() {
        let td = TempDir::new("kitty-ssh");
        let dir = td.to_path_buf().join(".ssh");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("pic.bin");
        std::fs::write(&f, png(1, 2, 3)).unwrap();
        let beside = td.to_path_buf().join("pic.bin");
        std::fs::write(&beside, png(1, 2, 3)).unwrap();
        assert!(read_file(beside.to_string_lossy().as_bytes(), false).is_some());
        assert!(read_file(f.to_string_lossy().as_bytes(), false).is_none());
    }

    #[test]
    fn an_open_file_must_name_itself_and_pass() {
        use std::path::PathBuf;
        let p = |t: &str| Some(PathBuf::from(t));
        let tmp = PathBuf::from("/tmp");
        // A handle that cannot say where it is gets no benefit of the doubt.
        assert!(!handle_allowed(None, &Rule::System));
        assert!(!handle_allowed(None, &Rule::Temporary(&tmp)));
        assert!(handle_allowed(p("/home/u/pic.png").as_deref(), &Rule::System));
        #[cfg(unix)]
        assert!(!handle_allowed(p("/etc/hosts").as_deref(), &Rule::System));
        // A temporary file stays in the temp folder and keeps kitty's marker.
        assert!(handle_allowed(p("/tmp/tty-graphics-protocol-1.png").as_deref(), &Rule::Temporary(&tmp)));
        assert!(!handle_allowed(p("/tmp/pic.png").as_deref(), &Rule::Temporary(&tmp)));
        assert!(!handle_allowed(p("/home/u/tty-graphics-protocol-1.png").as_deref(), &Rule::Temporary(&tmp)));
    }

    #[test]
    fn read_count_is_bounded_before_reading() {
        let spec = |offset, size, usable| ReadSpec { offset, size, usable, budget: 100 };
        assert_eq!(spec(0, 0, 100).count(32), 32, "no S reads the rest");
        assert_eq!(spec(16, 0, 100).count(32), 16, "O skips the start");
        assert_eq!(spec(16, 8, 100).count(32), 8, "S limits the part");
        assert_eq!(spec(16, u64::from(u32::MAX), 100).count(32), 16, "S past the end reads to the end");
        assert_eq!(spec(40, 8, 100).count(32), 0, "O past the end leaves nothing");
        assert_eq!(spec(0, 0, 100).count(1 << 40), 100, "a huge file is read up to the bound only");
        assert_eq!(spec(0, 0, 16).count(1 << 40), 16, "or up to what the image can use");
    }

    #[cfg(unix)]
    #[test]
    fn open_file_names_its_real_path() {
        let td = TempDir::new("kitty-open");
        let real = std::fs::canonicalize(td.to_path_buf()).unwrap().join("pic.bin");
        std::fs::write(&real, [1]).unwrap();
        let link = real.with_file_name("link.bin");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(opened_path(&std::fs::File::open(&link).unwrap()), Some(real), "a link opens as its target");
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_is_refused_without_waiting() {
        let td = TempDir::new("kitty-fifo");
        let fifo = td.to_path_buf().join("pipe");
        let name = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(read_file(fifo.to_string_lossy().as_bytes(), false).is_none());
    }

    #[test]
    fn file_media_answer_is_one_text() {
        let mut s = Screen::new(20, 6);
        let td = TempDir::new("kone");
        let missing = td.file("x.png").to_string_lossy().into_owned();
        for p in [missing.as_str(), "/nonexistent/x.png", "/etc/hostname"] {
            assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", p.as_bytes()), "\x1b_Gi=1;EBADF:Failed to read image file\x1b\\");
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_media_refuse_system_folders() {
        use std::path::Path;
        let mut trees = vec!["/etc", "/var/db", "/var/root", "/dev"];
        if cfg!(target_os = "linux") {
            trees.extend(["/proc", "/sys", "/root", "/run"]);
        }
        if cfg!(target_os = "macos") {
            trees.extend(["/System", "/Library/Keychains"]);
        }
        for t in &trees {
            for p in [t.to_string(), format!("{t}/x"), format!("{t}/a/b.png"), format!("{}/x", t.to_uppercase()), format!("{t}//x"), format!("{t}/./x")] {
                assert!(denied_path(Path::new(&p)), "{p}");
            }
        }
        // macOS spells them under /private.
        for p in ["/private/etc/hosts", "/private/var/db/x", "/private/var/root/.zshrc"] {
            assert!(denied_path(Path::new(p)), "{p}");
        }
        // Whole components only, and everything else reads.
        for p in ["/etcetera/x", "/var/dbx/x", "/var/log/x.png", "/var/tmp/x.png", "/devices/x", "/home/u/pic.png", "/tmp/x.png", "/private/tmp/x.png", "/sysroot/x", "/processes/x", "/rootfs/x", "/running/x"] {
            assert!(!denied_path(Path::new(p)), "{p}");
        }
        // .ssh anywhere under a home folder.
        assert!(denied_path(Path::new("/home/u/.ssh/id_ed25519")));
        assert!(denied_path(Path::new("/Users/u/.ssh")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn run_is_refused_but_removable_drives_are_not() {
        use std::path::Path;
        for p in ["/run", "/run/secrets/key", "/run/user/1000/keyring/x", "/run/x.png", "/run/mediax/x.png", "/run/media"] {
            assert!(denied_path(Path::new(p)), "{p}");
        }
        for p in ["/run/media/u/USB/pic.png", "/run/media/u/USB/.hidden/pic.png"] {
            assert!(!denied_path(Path::new(p)), "{p}");
        }
    }

    #[cfg(all(unix, debug_assertions))]
    #[test]
    #[should_panic(expected = "resolved")]
    fn denied_path_wants_a_resolved_path() {
        denied_path(std::path::Path::new("/tmp/../etc/hosts"));
    }

    #[cfg(unix)]
    #[test]
    fn file_media_read_refuses_real_system_files_and_links_into_them() {
        let td = TempDir::new("kitty-deny");
        let dir = td.to_path_buf();
        let read = |p: &std::path::Path| read_file(p.to_string_lossy().as_bytes(), false);
        let normal = dir.join("pic.bin");
        std::fs::write(&normal, png(1, 2, 3)).unwrap();
        assert_eq!(read(&normal), Some(png(1, 2, 3)), "a normal file still reads");
        // None of these is a PNG, so it is also checked that none is opened.
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        let o = opened.clone();
        let _h = Hooks::will(move |_| o.set(o.get() + 1));
        for target in ["/etc/hostname", "/etc/passwd", "/proc/self/status", "/proc/version", "/sys/kernel/mm/transparent_hugepage/enabled"] {
            let target = std::path::Path::new(target);
            if !target.is_file() {
                continue;
            }
            assert!(read(target).is_none(), "{target:?}");
            let link = dir.join("link");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert!(read(&link).is_none(), "a link to {target:?}");
        }
        // A link to a folder in /etc, and a path that climbs into it.
        std::os::unix::fs::symlink("/etc", dir.join("etc-link")).unwrap();
        assert!(read(&dir.join("etc-link").join("hostname")).is_none());
        assert!(read(&dir.join("..").join("..").join("..").join("..").join("etc").join("hostname")).is_none());
        assert_eq!(opened.get(), 0, "refused by the deny list, before any open");
    }

    #[test]
    fn transfers_stop_at_their_cap() {
        let mut s = Screen::new(20, 6);
        s.limits.transfer = 64;
        let chunk = "A".repeat(40);
        s.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,i=4,m=1;{chunk}\x1b\\").as_bytes());
        s.feed(format!("\x1b_Gm=1;{chunk}\x1b\\").as_bytes());
        assert!(s.kitty.pending.is_none(), "dropped past the cap");
        s.feed(b"\x1b]1337;MultipartFile=inline=1\x07");
        s.inline_answered(true);
        for _ in 0..3 {
            s.feed(format!("\x1b]1337;FilePart={chunk}\x07").as_bytes());
        }
        assert!(s.multipart.is_none());
    }

    #[test]
    fn program_chosen_share_paths_are_never_read() {
        // Every spelling of a share, none probed (a dead address takes about 21 s to answer).
        let t = std::time::Instant::now();
        for p in [r"\\10.255.255.1\x\y", "//10.255.255.1/x", r"\/10.255.255.1/x", r"/\10.255.255.1\x", r"\\?\UNC\10.255.255.1\x"] {
            assert_eq!(read_file(p.as_bytes(), false), None, "{p}");
            assert_eq!(read_file(p.as_bytes(), true), None, "{p}");
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn kitty_replies_never_echo_request_or_error_text() {
        let mut s = Screen::new(20, 6);
        let injected = ";SL=$'\\x2f';cat ${SL}etc${SL}passwd;#";
        let file_err = send(&mut s, "a=t,f=100,t=f,i=1", format!("/tmp/x {injected} z").as_bytes());
        assert_eq!(file_err, "\x1b_Gi=1;EBADF:Failed to read image file\x1b\\");
        let shm_err = send(&mut s, "a=t,f=100,t=s,i=1", format!("x{injected}").as_bytes());
        assert_eq!(shm_err, "\x1b_Gi=1;EINVAL:Shared memory is not supported\x1b\\");
        let missing_err = send(&mut s, "a=p,i=42", b"");
        assert_eq!(missing_err, "\x1b_Gi=42;ENOENT:Put command refers to non-existent image with id: 42 and number: 0\x1b\\");
        // Malformed PNG with embedded command-like bytes gets a fixed decode error.
        let bad_png = send(&mut s, "a=t,f=100,i=1", b"\x89PNG\r\n\x1a\n;cmd;#");
        assert_eq!(bad_png, "\x1b_Gi=1;EBADPNG:Failed to decode image\x1b\\");
        // Non-numeric i, I, or p never echo into the reply.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=x&&cmd,p=bad", &[1, 2, 3, 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,I=x&&cmd,p=bad", &[1, 2, 3, 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=7,p=bad", &[1, 2, 3, 4]), "\x1b_Gi=7;OK\x1b\\");
    }

    #[test]
    fn kitty_rows_cap_at_65535() {
        use alacritty_terminal::grid::Dimensions;
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let reply = send(&mut s, "a=T,f=32,s=1,v=1,i=1,r=4294967295", &[1, 2, 3, 4]);
        assert_eq!(reply, "\x1b_Gi=1;OK\x1b\\");
        assert!(s.term().grid().history_size() <= 65535);
    }

    #[test]
    fn kitty_raw_size_overflow_is_rejected() {
        let mut s = Screen::new(20, 6);
        let reply = send(&mut s, "a=t,f=32,s=4294967295,v=4294967295,i=1", &[1, 2, 3, 4]);
        assert!(reply.starts_with("\x1b_Gi=1;EINVAL"), "{reply}");
        assert!(!s.kitty.images.contains_key(&1));
    }

    #[test]
    fn kitty_truncated_zlib_is_an_error() {
        use std::io::Write;
        let mut s = Screen::new(20, 6);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[9, 9, 9, 255]).unwrap();
        let compressed = z.finish().unwrap();
        let half = &compressed[..compressed.len() / 2];
        let r_half = send(&mut s, "a=t,f=32,s=1,v=1,o=z,i=1", half);
        assert!(r_half.starts_with("\x1b_Gi=1;EINVAL"), "truncated half: {r_half}");
        let r_hdr = send(&mut s, "a=t,f=32,s=1,v=1,o=z,i=2", &[0x78, 0x9c]);
        assert!(r_hdr.starts_with("\x1b_Gi=2;EINVAL"), "header only: {r_hdr}");
        let r_empty = send(&mut s, "a=t,f=32,s=1,v=1,o=z,i=3", b"");
        assert!(r_empty.starts_with("\x1b_Gi=3;EINVAL"), "empty zlib: {r_empty}");
        assert!(s.kitty.images.is_empty());
    }

    #[test]
    fn a_cropped_placeholder_draws_its_part() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        // 40x40 image: top 10 rows red, middle 20 rows (10..30) green, bottom 10 rows blue.
        let mut rgba = Vec::with_capacity(40 * 40 * 4);
        for row in 0..40 {
            let px = if row < 10 {
                [255, 0, 0, 255]
            } else if row < 30 {
                [0, 255, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            for _ in 0..40 {
                rgba.extend_from_slice(&px);
            }
        }
        // Per upstream 85c707f07, a U=1 virtual placement's placeholders show the whole image
        // whatever its x/y/w/h crop keys say.
        let reply = send(&mut s, "a=T,U=1,f=32,s=40,v=40,i=1,x=0,y=10,w=40,h=20,c=2,r=2", &rgba);
        assert_eq!(reply, "\x1b_Gi=1;OK\x1b\\");
        assert!(s.kitty.placements.is_empty(), "U=1 must not create a direct placement");
        assert_eq!((s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0), (0, 0), "U=1 must not move cursor");
        // Write 2x2 Unicode placeholder cells (image id = 1 in fg, row/col diacritics U+0305=0, U+030D=1).
        s.feed("\x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}\u{0305}\u{030D}\r\n\u{10EEEE}\u{030D}\u{0305}\u{10EEEE}\u{030D}\u{030D}\x1b[0m".as_bytes());
        let mut frame = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::pane_with(&mut frame, &s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(frame.images.len(), 1, "2x2 contiguous placeholder cells batch into 1 quad");
        assert_eq!(frame.images[0].rect, crate::layout::Rect { x: 0.0, y: 10.0, w: 20.0, h: 20.0 });
        assert_eq!(frame.images[0].uv, [0.0, 0.0, 1.0, 1.0], "U=1 shows the whole image regardless of x/y/w/h");
        // A 1x4 tall placement of the 40x40 image centers its 10x10 square at y=35..45 across rows 1..3.
        let mut s2 = Screen::new(20, 6);
        s2.set_cell_px(10, 20);
        send(&mut s2, "a=T,U=1,f=32,s=40,v=40,i=2,x=0,y=10,w=40,h=20,c=1,r=4", &rgba);
        s2.feed("\x1b[38;2;0;0;2m\u{10EEEE}\u{0305}\u{0305}\r\n\u{10EEEE}\u{030D}\u{0305}\r\n\u{10EEEE}\u{030E}\u{0305}\r\n\u{10EEEE}\u{0310}\u{0305}\x1b[0m".as_bytes());
        let mut frame2 = crate::scene::Frame::default();
        crate::scene::pane_with(&mut frame2, &s2, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(frame2.images.len(), 1, "the middle two intersecting rows merge into 1 quad; outer padding rows are skipped");
        assert_eq!(frame2.images[0].rect, crate::layout::Rect { x: 0.0, y: 35.0, w: 10.0, h: 10.0 });
        assert_eq!(frame2.images[0].uv, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn kitty_images_addressed_by_number() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        // Single-chunk a=T with I=7 and p=3 chooses an id and replies i=<id>,I=7,p=3;OK.
        let r1 = send(&mut s, "a=T,f=32,s=1,v=1,I=7,p=3,c=1,r=1", &[1, 2, 3, 4]);
        assert!(r1.starts_with("\x1b_Gi=") && r1.ends_with(",I=7,p=3;OK\x1b\\"), "{r1}");
        let id1: u32 = r1.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        assert_eq!(s.kitty.placements.len(), 1);
        // Transmitting two images with I=7 then deleting the newer one by id falls back to the surviving newest I=7.
        let r2 = send(&mut s, "a=t,f=32,s=1,v=1,I=7", &[5, 6, 7, 8]);
        let id2: u32 = r2.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        assert_ne!(id1, id2);
        send(&mut s, &format!("a=d,d=I,i={id2},q=2"), b"");
        let r3 = send(&mut s, "a=p,I=7,c=1,r=1", b"");
        assert_eq!(r3, format!("\x1b_Gi={id1},I=7;OK\x1b\\"));
        // Unknown I=9 returns ENOENT without an id.
        let r4 = send(&mut s, "a=p,I=9,c=1,r=1", b"");
        assert!(r4.starts_with("\x1b_GI=9;ENOENT:"), "{r4}");
        // Failed transmit with I=7 must not leak an earlier image's id into the error reply.
        let r5 = send(&mut s, "a=t,f=32,s=100000,v=100000,I=7", &[1, 2, 3, 4]);
        assert!(r5.starts_with("\x1b_GI=7;EINVAL"), "failed transmit should not report old id: {r5}");
    }

    #[test]
    fn kitty_chunked_transmit_and_display_shows_and_replies_once() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let bytes = png.into_inner();
        let mid = bytes.len() / 2;
        let c1 = b64(&bytes[..mid]);
        let c2 = b64(&bytes[mid..]);
        // Repeating a=T on every chunk displays once (with first chunk's C=0) and replies once.
        let r1 = String::from_utf8(s.feed(format!("\x1b_Ga=T,f=100,t=d,i=5,c=1,r=2,m=1;{c1}\x1b\\").as_bytes())).unwrap();
        assert!(r1.is_empty());
        let r2 = String::from_utf8(s.feed(format!("\x1b_Ga=T,f=100,t=d,i=5,c=1,r=2,C=1,m=0;{c2}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r2, "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(s.kitty.placements.len(), 1, "must place once");
        assert_eq!(s.term().grid().cursor.point.line.0, 1, "first chunk did not set C=1 so cursor moved");
        // First chunk a=t, final chunk a=T displays once with final chunk's display keys.
        let mut s2 = Screen::new(20, 6);
        s2.set_cell_px(10, 20);
        s2.feed(format!("\x1b_Ga=t,f=100,t=d,i=5,m=1;{c1}\x1b\\").as_bytes());
        let r3 = String::from_utf8(s2.feed(format!("\x1b_Ga=T,f=100,t=d,i=5,c=1,r=1,m=0;{c2}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r3, "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(s2.kitty.placements.len(), 1);
        // Abandoned chunked a=T (i=5, m=1) followed by complete a=T (i=6) displays i=6 cleanly.
        let mut s3 = Screen::new(20, 6);
        s3.set_cell_px(10, 20);
        s3.feed(format!("\x1b_Ga=T,f=100,t=d,i=5,c=1,r=1,m=1;{c1}\x1b\\").as_bytes());
        let r4 = send(&mut s3, "a=T,f=100,t=d,i=6,c=1,r=1", &bytes);
        assert_eq!(r4, "\x1b_Gi=6;OK\x1b\\");
        assert_eq!(s3.kitty.placements.len(), 1);
        assert_eq!(s3.kitty.placements[0].0, 6);
        // Independently padded chunks (with '=' padding at the end of chunk 1) decode cleanly too.
        let mut s_pad = Screen::new(20, 6);
        let p1 = b64(&bytes[..1]); // ends with "=="
        let p2 = b64(&bytes[1..]);
        s_pad.feed(format!("\x1b_Ga=t,f=100,t=d,i=5,m=1;{p1}\x1b\\").as_bytes());
        let r_pad = String::from_utf8(s_pad.feed(format!("\x1b_Gm=0;{p2}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r_pad, "\x1b_Gi=5;OK\x1b\\");
        assert!(s_pad.kitty.images.contains_key(&5));
    }

    #[test]
    fn kitty_evicts_the_least_recently_displayed() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        // Each 5x5 RGBA image is 100 bytes; budget 250 holds two but not three.
        s.kitty.budget = 250;
        let px = vec![7u8; 100];
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=1", &px), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=2", &px), "\x1b_Gi=2;OK\x1b\\");
        // Drawing the oldest image refreshes its recency so the middle one goes next.
        assert_eq!(send(&mut s, "a=p,i=1,c=1,r=1", b""), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=3", &px), "\x1b_Gi=3;OK\x1b\\");
        assert!(s.kitty.images.contains_key(&1), "displayed image must stay");
        assert!(!s.kitty.images.contains_key(&2), "least recently displayed middle image must go");
        assert!(s.kitty.images.contains_key(&3), "newest image must stay");
        // Direct touch() also refreshes recency ahead of image 3.
        s.kitty.touch(1);
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=4", &px), "\x1b_Gi=4;OK\x1b\\");
        assert!(s.kitty.images.contains_key(&1));
        assert!(!s.kitty.images.contains_key(&3));
        assert!(s.kitty.images.contains_key(&4));
    }

    #[test]
    fn kitty_chunked_replies_use_first_chunk_id_and_quiet() {
        let mut s = Screen::new(20, 6);
        s.limits.transfer = 64;
        let chunk = b64(&[1u8; 30]); // 40 base64 chars
        // Oversized chunked transfer fails immediately on the offending chunk with first chunk's id.
        let r1 = String::from_utf8(s.feed(format!("\x1b_Ga=t,f=32,s=4,v=4,i=5,m=1;{chunk}\x1b\\").as_bytes())).unwrap();
        assert!(r1.is_empty());
        let r2 = String::from_utf8(s.feed(format!("\x1b_Gm=1;{chunk}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r2, "\x1b_Gi=5;EFBIG:Too much data\x1b\\", "oversize chunked reply must fire immediately with i=5: {r2}");
        assert!(s.kitty.pending.is_none());
        let r3 = String::from_utf8(s.feed(format!("\x1b_Gm=0;{chunk}\x1b\\").as_bytes())).unwrap();
        assert!(r3.is_empty(), "post-EFBIG chunk starts new id-less transmission: {r3}");
        // First chunk q=2 suppresses error reply on offending chunk.
        s.feed(format!("\x1b_Ga=t,f=32,s=4,v=4,i=5,q=2,m=1;{chunk}\x1b\\").as_bytes());
        let r4 = String::from_utf8(s.feed(format!("\x1b_Gm=1;{chunk}\x1b\\").as_bytes())).unwrap();
        assert!(r4.is_empty(), "q=2 on first chunk must suppress EFBIG reply: {r4}");
        // Nonzero q=2 on final chunk suppresses OK reply.
        let mut s2 = Screen::new(20, 6);
        s2.feed(format!("\x1b_Ga=t,f=32,s=2,v=4,i=5,m=1;{chunk}\x1b\\").as_bytes());
        let r5 = String::from_utf8(s2.feed(b"\x1b_Gm=0,q=2;AAAA\x1b\\")).unwrap();
        assert!(r5.is_empty(), "q=2 on final chunk must suppress OK reply: {r5}");
        assert!(s2.kitty.images.contains_key(&5), "final chunk must store image 5");
    }

    #[test]
    fn kitty_bad_base64_in_first_or_middle_chunk_errors_on_final_chunk() {
        let mut s = Screen::new(20, 6);
        // Under kitty prefix decoding (4732bf5a9), non-base64 bytes stop the chunk's prefix decode
        // and the transmission finishes on m=0 with the accumulated prefix bytes.
        let r1 = String::from_utf8(s.feed(b"\x1b_Ga=t,f=32,s=1,v=1,i=5,m=1;!!!!\x1b\\")).unwrap();
        assert!(r1.is_empty(), "no reply before final chunk: {r1}");
        let r2 = String::from_utf8(s.feed(b"\x1b_Gm=1;AAAA\x1b\\")).unwrap();
        assert!(r2.is_empty());
        let r3 = String::from_utf8(s.feed(b"\x1b_Gm=0;!!!!\x1b\\")).unwrap();
        assert_eq!(r3, "\x1b_Gi=5;ENODATA:Insufficient image data: 3 < 4\x1b\\");
        assert!(s.kitty.images.is_empty());
        // Prefix bytes before '!' in a middle chunk combine with valid chunks to complete the image.
        let valid = b64(&[1, 2]);
        let rest = b64(&[3, 4]);
        s.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,i=6,m=1;{valid}\x1b\\").as_bytes());
        let r4 = String::from_utf8(s.feed(b"\x1b_Gm=1;!!!!\x1b\\")).unwrap();
        assert!(r4.is_empty());
        let r5 = String::from_utf8(s.feed(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r5, "\x1b_Gi=6;OK\x1b\\");
        assert!(s.kitty.images.contains_key(&6));
    }

    #[test]
    fn kitty_lowercase_deletes_spare_or_clear_virtual_placements_and_numbers_follow_evict_and_delete() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.kitty.budget = 250;
        let px = vec![7u8; 100];
        let r1 = send(&mut s, "a=T,U=1,f=32,s=5,v=5,I=7,c=1,r=1", &px);
        let id1: u32 = r1.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        assert_eq!(s.kitty.virtual_placements.len(), 1);
        assert_eq!(s.kitty.numbers.get(&7), Some(&id1));
        // Lowercase d=a keeps virtual placements and stored images; d=i clears that image's virtual placement.
        send(&mut s, "a=d,d=a,q=2", b"");
        assert_eq!(s.kitty.virtual_placements.len(), 1, "d=a must spare virtual placements");
        assert!(s.kitty.images.contains_key(&id1), "lowercase d=a keeps stored images");
        send(&mut s, &format!("a=d,d=i,i={id1},q=2"), b"");
        assert!(s.kitty.virtual_placements.is_empty(), "d=i must clear virtual placements");
        assert!(s.kitty.images.contains_key(&id1), "lowercase d=i keeps stored images");
        // Second image with I=7 updates numbers, then deleting id2 via d=I restores numbers[7] -> id1.
        let r2 = send(&mut s, "a=t,f=32,s=5,v=5,I=7", &px);
        let id2: u32 = r2.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        assert_eq!(s.kitty.numbers.get(&7), Some(&id2));
        send(&mut s, &format!("a=d,d=I,i={id2},q=2"), b"");
        assert_eq!(s.kitty.numbers.get(&7), Some(&id1), "d=I must sync numbers back to surviving id1");
        // Image with I=8 gets evicted when budget overflows, removing I=8 from numbers.
        send(&mut s, "a=t,f=32,s=5,v=5,I=8", &px);
        assert!(s.kitty.numbers.contains_key(&8));
        send(&mut s, "a=p,i=1,c=1,r=1,q=2", b"");
        send(&mut s, "a=t,f=32,s=5,v=5,i=50", &px);
        send(&mut s, "a=t,f=32,s=5,v=5,i=51", &px);
        assert!(!s.kitty.numbers.contains_key(&8), "evicted image number must be removed from kitty.numbers");
    }

    #[test]
    fn kitty_rendered_virtual_placement_refreshes_lru_on_draw() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.kitty.budget = 250;
        let px = vec![7u8; 100];
        // Image 1: U=1 virtual placement rendered via U+10EEEE cell.
        assert_eq!(send(&mut s, "a=T,U=1,f=32,s=5,v=5,i=1,c=1,r=1", &px), "\x1b_Gi=1;OK\x1b\\");
        s.feed("\x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{0305}\x1b[0m".as_bytes());
        // Image 2: idle image transmitted later.
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=2", &px), "\x1b_Gi=2;OK\x1b\\");
        // Drawing the screen frame refreshes image 1's recency via Kitty::touch.
        let mut frame = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::draw_pane(&mut frame, &mut s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(frame.images.len(), 1);
        // Image 3 pushes over budget 250 -> idle image 2 must be evicted, rendered image 1 kept.
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=3", &px), "\x1b_Gi=3;OK\x1b\\");
        assert!(s.kitty.images.contains_key(&1), "rendered virtual placement image must survive LRU eviction");
        assert!(!s.kitty.images.contains_key(&2), "idle middle image must be evicted");
        assert!(s.kitty.images.contains_key(&3));
    }

    #[test]
    fn kitty_rejects_both_id_and_number_across_commands() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        let err = "EINVAL:Must not specify both image id and image number";
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,I=7", &px), format!("\x1b_Gi=5,I=7;{err}\x1b\\"));
        assert!(!s.kitty.images.contains_key(&5));
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=5,I=7,p=3,c=1,r=1", &px), format!("\x1b_Gi=5,I=7,p=3;{err}\x1b\\"));
        assert!(s.kitty.placements.is_empty());
        // First chunk with m=1 also refuses immediately.
        let r_m1 = String::from_utf8(s.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,i=5,I=7,m=1;{}\x1b\\", b64(&px)).as_bytes())).unwrap();
        assert_eq!(r_m1, format!("\x1b_Gi=5,I=7;{err}\x1b\\"));
        assert!(s.kitty.pending.is_none());
        // Query omits p=.
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1,i=5,I=7,p=3", &px), format!("\x1b_Gi=5,I=7;{err}\x1b\\"));
        // Seed an image so p/d can be tested against real state.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=5,c=1,r=1", &px), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(send(&mut s, "a=p,i=5,I=7,p=3,c=1,r=1", b""), format!("\x1b_Gi=5,I=7,p=3;{err}\x1b\\"));
        assert_eq!(send(&mut s, "a=d,d=i,i=5,I=7,p=3", b""), format!("\x1b_Gi=5,I=7,p=3;{err}\x1b\\"));
        assert_eq!(s.kitty.placements.len(), 1, "refused delete must leave placement");
        assert_eq!(send(&mut s, "a=d,d=i,i=5,I=7,q=2", b""), "");
        assert_eq!(send(&mut s, "a=a,i=5,I=7,r=3", b""), format!("\x1b_Gi=5,I=7,r=3;{err}\x1b\\"));
        assert_eq!(send(&mut s, "a=f,i=5,I=7,r=2", b""), format!("\x1b_Gi=5,I=7,r=2;{err}\x1b\\"));
        assert_eq!(send(&mut s, "a=c,i=5,I=7,r=2", b""), format!("\x1b_Gi=5,I=7;{err}\x1b\\"));
    }

    #[test]
    fn kitty_query_ignores_missing_id_omits_p_and_drops_second_chunk() {
        let mut s = Screen::new(20, 6);
        let px = [1u8, 2, 3, 4];
        // Missing i= (even with I=) is ignored and stores nothing.
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1,I=7", &px), "");
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1", &px), "");
        assert!(s.kitty.images.is_empty());
        // Query with i= and p= omits p= from reply and stores nothing.
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1,i=31,p=3", &px), "\x1b_Gi=31;OK\x1b\\");
        assert!(!s.kitty.images.contains_key(&31));
        // Chunked query drops pending state on 2nd chunk with no reply.
        let r1 = String::from_utf8(s.feed(b"\x1b_Ga=q,f=32,s=1,v=1,i=31,m=1;AA\x1b\\")).unwrap();
        let r2 = String::from_utf8(s.feed(b"\x1b_Gm=0;AA\x1b\\")).unwrap();
        assert!(r1.is_empty() && r2.is_empty());
        assert!(s.kitty.pending.is_none());
        // Subsequent transmission starts fresh.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5", &px), "\x1b_Gi=5;OK\x1b\\");
    }

    #[test]
    fn kitty_retransmit_by_id_preserves_number_and_sequence() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px1 = [1u8, 2, 3, 4];
        let px2 = [5u8, 6, 7, 8];
        let r1 = send(&mut s, "a=t,f=32,s=1,v=1,I=7", &px1);
        let id1: u32 = r1.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        let r2 = send(&mut s, "a=t,f=32,s=1,v=1,I=7", &px2);
        let id2: u32 = r2.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        // Retransmitting id1 by i= keeps its number (I=7) and its older sequence (id2 remains newest).
        assert_eq!(send(&mut s, &format!("a=t,f=32,s=1,v=1,i={id1},q=2"), &px2), "");
        assert_eq!(send(&mut s, "a=p,I=7,c=1,r=1", b""), format!("\x1b_Gi={id2},I=7;OK\x1b\\"));
        // Deleting id2 leaves id1 still reachable by I=7.
        send(&mut s, &format!("a=d,d=I,i={id2},q=2"), b"");
        assert_eq!(send(&mut s, "a=p,I=7,c=1,r=1", b""), format!("\x1b_Gi={id1},I=7;OK\x1b\\"));
    }

    #[test]
    fn kitty_transmit_and_display_replies_ok_when_placement_fails() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        // Placement fails because parent P=9 does not exist, yet image is stored and reply is OK.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=5,P=9,Q=1,c=1,r=1", &px), "\x1b_Gi=5;OK\x1b\\");
        assert!(s.kitty.placements.is_empty());
        assert!(s.kitty.images.contains_key(&5));
        // Virtual placement with P= also fails placement, stores image, and replies OK (or silent with q=1).
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=6,U=1,P=9,q=1", &px), "");
        assert!(s.kitty.virtual_placements.is_empty());
        assert!(s.kitty.images.contains_key(&6));
        assert_eq!(send(&mut s, "a=p,i=5,c=1,r=1", b""), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(s.kitty.placements.len(), 1);
    }

    #[test]
    fn kitty_chunk_over_budget_fails_immediately_with_efbig() {
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 64;
        let half = b64(&[1u8; 32]);
        assert_eq!(String::from_utf8(s.feed(format!("\x1b_Ga=t,f=32,s=4,v=4,i=5,m=1;{half}\x1b\\").as_bytes())).unwrap(), "");
        assert_eq!(String::from_utf8(s.feed(format!("\x1b_Gm=1;{half}\x1b\\").as_bytes())).unwrap(), "");
        let over = String::from_utf8(s.feed(format!("\x1b_Gm=1;{half}\x1b\\").as_bytes())).unwrap();
        assert_eq!(over, "\x1b_Gi=5;EFBIG:Too much data\x1b\\");
        assert!(s.kitty.pending.is_none());
        // Following chunks begin a new transmission with no image id, so no reply.
        assert_eq!(String::from_utf8(s.feed(b"\x1b_Gm=0;AAAA\x1b\\")).unwrap(), "");
        // Offending chunk's q=2 suppresses the EFBIG reply.
        s.feed(format!("\x1b_Ga=t,f=32,s=4,v=4,i=6,m=1;{half}\x1b\\").as_bytes());
        s.feed(format!("\x1b_Gm=1;{half}\x1b\\").as_bytes());
        let quiet_over = String::from_utf8(s.feed(format!("\x1b_Gm=1,q=2;{half}\x1b\\").as_bytes())).unwrap();
        assert_eq!(quiet_over, "");
        assert!(s.kitty.pending.is_none());
    }

    #[test]
    fn kitty_non_numeric_quiet_invalidates_command() {
        let mut s = Screen::new(20, 6);
        assert!(parse(b"a=t,f=32,s=1,v=1,i=5,q=x;AAAA").is_err());
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,q=x", &[1, 2, 3, 4]), "");
        assert!(!s.kitty.images.contains_key(&5));
        // q= above 2 acts as q=2.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,q=3", &[1, 2, 3, 4]), "");
        assert!(s.kitty.images.contains_key(&5));
    }

    #[test]
    fn kitty_animation_missing_image_replies_enoent_with_frame() {
        let mut s = Screen::new(20, 6);
        assert_eq!(
            send(&mut s, "a=f,i=5,r=2", b""),
            "\x1b_Gi=5,r=2;ENOENT:Animation command refers to non-existent image with id: 5 and number: 0\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=a,I=7,r=3,s=3", b""),
            "\x1b_GI=7,r=3;ENOENT:Animation command refers to non-existent image with id: 0 and number: 7\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=c,i=5,r=2,c=1,q=1", b""),
            "\x1b_Gi=5;ENOENT:Animation command refers to non-existent image with id: 5 and number: 0\x1b\\"
        );
        assert_eq!(send(&mut s, "a=f,i=5,q=2", b""), "");
        assert_eq!(send(&mut s, "a=c,i=5,q=4", b""), "");
        // No id/number -> ignored; existing image -> no reply.
        assert_eq!(send(&mut s, "a=f,r=2", b""), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,q=2", &[1, 2, 3, 4]), "");
        assert_eq!(send(&mut s, "a=a,i=5,s=3", b""), "");
    }

    #[test]
    fn kitty_relative_placement_errors_and_u1_check() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        // U=1 + P= is checked BEFORE image lookup.
        assert_eq!(
            send(&mut s, "a=p,i=5,U=1,P=9", b""),
            "\x1b_Gi=5;EINVAL:Put command creating a virtual placement cannot refer to a parent\x1b\\"
        );
        // P=0 and Q= without P= are ignored (even for U=1).
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,q=2", &px), "");
        assert_eq!(send(&mut s, "a=p,i=5,U=1,Q=3", b""), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(send(&mut s, "a=p,i=5,P=0,Q=0,c=1,r=1", b""), "\x1b_Gi=5;OK\x1b\\");
        // Missing parent image, parent with no placements, missing parent placement.
        assert_eq!(
            send(&mut s, "a=p,i=5,P=9,Q=1", b""),
            "\x1b_Gi=5;ENOPARENT:Put command refers to a parent image with id: 9 that does not exist\x1b\\"
        );
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=9,q=2", &px), "");
        assert_eq!(
            send(&mut s, "a=p,i=5,P=9,Q=1", b""),
            "\x1b_Gi=5;ENOPARENT:Put command refers to a parent image with id: 9 that has no placements\x1b\\"
        );
        assert_eq!(send(&mut s, "a=p,i=9,p=2,c=1,r=1,q=2", b""), "");
        assert_eq!(
            send(&mut s, "a=p,i=5,P=9,Q=1", b""),
            "\x1b_Gi=5;ENOPARENT:Put command refers to a parent image placement with id: 9 and placement id: 1 that does not exist\x1b\\"
        );
        // Self-parent and cycle detection.
        assert_eq!(send(&mut s, "a=p,i=5,p=3,c=1,r=1,q=2", b""), "");
        assert_eq!(
            send(&mut s, "a=p,i=5,p=3,P=5,Q=3", b""),
            "\x1b_Gi=5,p=3;EINVAL:Put command refers to itself as its own parent\x1b\\"
        );
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=6,q=2", &px), "");
        assert_eq!(send(&mut s, "a=p,i=6,p=1,P=5,Q=3,q=2", b""), "");
        assert_eq!(
            send(&mut s, "a=p,i=5,p=3,P=6,Q=1", b""),
            "\x1b_Gi=5,p=3;ECYCLE:This parent reference creates a cycle\x1b\\"
        );
        // Failed a=p by I= omits i=.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,I=7,q=2", &px), "");
        assert_eq!(
            send(&mut s, "a=p,I=7,P=99,Q=1", b""),
            "\x1b_GI=7;ENOPARENT:Put command refers to a parent image with id: 99 that does not exist\x1b\\"
        );
        // Relative placement with P= alone does not move cursor and cascade-deletes with parent.
        let cursor_before = s.term().grid().cursor.point;
        assert_eq!(send(&mut s, "a=p,i=5,P=9,H=1,V=1,c=1,r=1", b""), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(s.term().grid().cursor.point, cursor_before);
        let child_count_before = s.kitty.placements.iter().filter(|p| p.0 == 5 && p.1 == 0).count();
        send(&mut s, "a=d,d=i,i=9,p=2,q=2", b"");
        let child_count_after = s.kitty.placements.iter().filter(|p| p.0 == 5 && p.1 == 0).count();
        assert!(child_count_after < child_count_before, "deleting parent must delete relative child");
    }

    // ---- Image lifetimes (iTerm2 40a45b3ec) ----

    /// A screen holding one stored 1x1 image with id 101.
    fn chain_screen() -> Screen {
        let mut s = Screen::new(30, 6);
        s.set_cell_px(10, 20);
        let px = [0xffu8; 4];
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=101,q=2", &px), "");
        s
    }

    /// Places `p=1`, then `p=k` relative to `p=k-1` up to `last`; the replies, one per placement.
    fn chain(s: &mut Screen, last: u32) -> Vec<String> {
        let mut replies = vec![send(s, "a=p,i=101,p=1,c=1,r=1", b"")];
        for k in 2..=last {
            replies.push(send(s, &format!("a=p,i=101,p={k},P=101,Q={},c=1,r=1,H=1", k - 1), b""));
        }
        replies
    }

    #[test]
    fn parent_chain_of_ten_gets_etoodeep() {
        let mut s = chain_screen();
        let r = chain(&mut s, 11);
        for k in 1..=9 {
            assert_eq!(r[k - 1], format!("\x1b_Gi=101,p={k};OK\x1b\\"));
        }
        assert_eq!(r[9], "\x1b_Gi=101,p=10;ETOODEEP:Too many levels of parent references\x1b\\");
        assert_eq!(
            r[10],
            "\x1b_Gi=101,p=11;ENOPARENT:Put command refers to a parent image placement with id: 101 and placement id: 10 that does not exist\x1b\\"
        );
        assert!(!s.kitty.placements.iter().any(|p| p.1 >= 10), "the refused placements are not made");
        assert_eq!(s.kitty.placements.len(), 9);
    }

    #[test]
    fn parent_chain_of_nine_is_placed() {
        let mut s = chain_screen();
        let r = chain(&mut s, 9);
        assert!(r.iter().all(|x| x.ends_with(";OK\x1b\\")), "{r:?}");
        assert_eq!(s.kitty.placements.len(), 9);
        assert_eq!(s.kitty.placement_parents.len(), 8);
    }

    #[test]
    fn cycle_check_stays_ahead_of_the_depth_check() {
        let mut s = chain_screen();
        chain(&mut s, 3);
        // p=1 made relative to its own grandchild is a cycle, whatever the depth.
        assert_eq!(
            send(&mut s, "a=p,i=101,p=1,P=101,Q=3", b""),
            "\x1b_Gi=101,p=1;ECYCLE:This parent reference creates a cycle\x1b\\"
        );
    }

    /// Runs `f` on a thread with a 64 KiB stack and gives the screen back; a stack overflow
    /// aborts the whole process, so this test only passes by joining.
    fn on_small_stack(s: Screen, f: impl FnOnce(&mut Screen) + Send + 'static) -> Box<Screen> {
        // Boxed: a Screen is large and a debug build would copy it onto the small stack.
        let mut s = Box::new(s);
        std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || {
                f(&mut s);
                s
            })
            .unwrap()
            .join()
            .expect("the thread joins: no stack overflow")
    }

    #[test]
    fn eviction_of_a_parent_takes_its_children_without_recursion() {
        let mut s = Screen::new(30, 6);
        s.set_cell_px(10, 20);
        s.kitty.budget = 150;
        let px = vec![7u8; 100];
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=101,q=2", &px), "");
        let r = chain(&mut s, 9);
        assert!(r.iter().all(|x| x.ends_with(";OK\x1b\\")), "{r:?}");
        let root = s.kitty.placements[0].2;
        // 10,000 more placements hang off the root of the chain.
        for k in 0..10_000u32 {
            let store = 1_000_000 + k;
            s.kitty.add_direct_placement(DirectPlacement {
                ref_id: store,
                image_id: 101,
                placement_id: 100 + k,
                image_seq: 0,
                z_index: 0,
                pixel_offset: (0, 0),
                clamped_at_put: true,
                source_rect: (0, 0, 5, 5),
                columns: None,
                rows: None,
                covered_cols: 1,
                covered_rows: 1,
                cursor_at_put: (0, 0),
                origin: PlacementOrigin::Relative { parent_ref_id: root, dx: 0, dy: 0 },
                rows_clipped_at_region_top: 0,
                visible_rows: None,
                alt_screen: false,
                alt_epoch: 0,
                in_primary_history: false,
            });
            s.kitty.placement_parents.insert(store, root);
        }
        let s = on_small_stack(s, |s| {
            // 100 more bytes go over the budget and evict image 101, the older one.
            let px = vec![9u8; 100];
            use base64::Engine;
            let body = format!("a=t,f=32,s=5,v=5,i=102,q=2;{}", base64::engine::general_purpose::STANDARD.encode(&px));
            s.kitty(body.as_bytes());
        });
        assert!(!s.kitty.images.contains_key(&101), "the older image is evicted");
        assert!(s.kitty.images.contains_key(&102));
        assert!(s.kitty.placements.is_empty(), "its placements and their children go with it");
        assert!(s.kitty.placement_parents.is_empty());
        assert!(s.images.by_id.is_empty(), "the bitmaps go too");
    }

    #[test]
    fn deleting_a_parent_takes_a_wide_fan_without_recursion() {
        let mut s = chain_screen();
        chain(&mut s, 9);
        let root = s.kitty.placements[0].2;
        for k in 0..10_000u32 {
            let store = 1_000_000 + k;
            s.kitty.add_direct_placement(DirectPlacement {
                ref_id: store,
                image_id: 101,
                placement_id: 100 + k,
                image_seq: 0,
                z_index: 0,
                pixel_offset: (0, 0),
                clamped_at_put: true,
                source_rect: (0, 0, 5, 5),
                columns: None,
                rows: None,
                covered_cols: 1,
                covered_rows: 1,
                cursor_at_put: (0, 0),
                origin: PlacementOrigin::Relative { parent_ref_id: root, dx: 0, dy: 0 },
                rows_clipped_at_region_top: 0,
                visible_rows: None,
                alt_screen: false,
                alt_epoch: 0,
                in_primary_history: false,
            });
            s.kitty.placement_parents.insert(store, root);
        }
        let s = on_small_stack(s, |s| s.kitty(b"a=d,d=i,i=101,p=1,q=2"));
        assert!(s.kitty.placements.is_empty());
        assert!(s.kitty.placement_parents.is_empty());
    }

    /// Bytes of pixels held by the kitty store and by the placed copies.
    fn held(s: &Screen) -> usize {
        s.kitty.images.values().map(|i| i.2.len()).sum::<usize>()
            + s.images.by_id.values().flat_map(|i| &i.frames).map(|f| f.rgba.len()).sum::<usize>()
    }

    #[test]
    fn retransmit_frees_the_old_image_at_the_start() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = vec![1u8; 100];
        assert_eq!(send(&mut s, "a=T,f=32,s=5,v=5,i=7,c=1,r=1", &px), "\x1b_Gi=7;OK\x1b\\");
        assert_eq!(s.kitty.virtual_placements.len() + s.kitty.placements.len(), 1);
        let before = held(&s);
        // The first chunk starts the retransmission: the old placement and bitmap are gone at once.
        let half = vec![2u8; 40];
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=7,m=1,q=2", &half), "");
        assert!(s.kitty.placements.is_empty());
        assert!(s.images.by_id.is_empty());
        assert_eq!(send(&mut s, "m=0,q=2", &vec![2u8; 60]), "");
        assert_eq!(send(&mut s, "a=p,i=7,c=1,r=1", b""), "\x1b_Gi=7;OK\x1b\\");
        assert_eq!(held(&s), before, "one image in memory, not two");
        // A whole retransmit with a display leaves one placement and one bitmap.
        assert_eq!(send(&mut s, "a=T,f=32,s=5,v=5,i=7,c=1,r=1,q=1", &px), "");
        assert_eq!(s.kitty.placements.len(), 1);
        assert_eq!(held(&s), before);
    }

    #[test]
    fn a_failed_retransmit_still_frees_the_old_image() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=T,f=32,s=5,v=5,i=7,c=1,r=1,q=1", &vec![1u8; 100]), "");
        assert_eq!(send(&mut s, "a=t,f=100,i=7,q=2", b"not an image"), "");
        assert!(s.kitty.placements.is_empty());
        assert!(!s.kitty.images.contains_key(&7));
        // A query never touches a stored image.
        assert_eq!(send(&mut s, "a=T,f=32,s=5,v=5,i=8,c=1,r=1,q=1", &vec![1u8; 100]), "");
        assert_eq!(send(&mut s, "a=q,f=100,i=8,q=2", b"not an image"), "");
        assert!(s.kitty.images.contains_key(&8));
        assert_eq!(s.kitty.placements.len(), 1);
    }

    #[test]
    fn id_less_images_count_against_the_quota() {
        let mut s = Screen::with_scrollback(20, 6, 1000);
        s.set_cell_px(10, 20);
        s.kitty.budget = 83 * 256 + 100;
        let px = vec![3u8; 256];
        for _ in 0..200 {
            assert_eq!(send(&mut s, "a=T,f=32,s=8,v=8,c=1,r=1,q=2", &px), "");
            s.feed(b"\r\n");
        }
        assert_eq!(s.kitty.images.len(), 83);
        assert_eq!(s.kitty.placements.len(), 83, "an evicted image takes its placements");
        assert_eq!(s.kitty.direct_placements.len(), 83);
    }

    #[test]
    fn placements_go_when_their_rows_leave_scrollback() {
        let mut s = Screen::with_scrollback(20, 4, 6);
        s.set_cell_px(10, 20);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=1,c=1,r=1,q=2", &[9u8; 4]), "");
        // A relative placement on the same row, and one that stays on screen.
        assert_eq!(send(&mut s, "a=p,i=1,p=2,P=1,H=1,c=1,r=1,q=2", b""), "");
        assert_eq!(s.kitty.placements.len(), 2);
        for _ in 0..30 {
            s.feed(b"more\r\n");
        }
        s.prune_tags();
        assert!(s.kitty.placements.is_empty(), "{:?}", s.kitty.placements);
        assert!(s.kitty.placement_parents.is_empty());
        assert!(s.images.by_id.is_empty());
    }

    /// The running total of held bytes must equal the sum of the stored images.
    fn total_is_exact(s: &Screen) {
        assert_eq!(s.kitty.held, s.kitty.images.values().map(|i| i.2.len()).sum::<usize>());
    }

    #[test]
    fn unplaced_id_less_images_are_freed_and_the_total_is_exact() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        for _ in 0..3000 {
            assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,q=2", &[1u8; 4]), "");
        }
        assert!(s.kitty.images.len() <= 1, "{}", s.kitty.images.len());
        total_is_exact(&s);
        // A placed one stays, and an image with an id is never taken for id-less.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,c=1,r=1,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,q=2", &[1u8; 4]), "");
        assert_eq!(s.kitty.images.len(), 3, "the placed id-less one, image 5 and the newest");
        total_is_exact(&s);
        send(&mut s, "a=d,d=A,i=5,q=2", b"");
        total_is_exact(&s);
    }

    #[test]
    fn over_quota_images_without_placements_go_first() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.kitty.budget = 600;
        let px = vec![1u8; 256];
        assert_eq!(send(&mut s, "a=T,f=32,s=8,v=8,i=1,c=1,r=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=8,v=8,i=2,q=2", &px), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=8,v=8,i=3,q=2", &px), "");
        assert_eq!(s.kitty.images.len(), 2);
        assert!(s.kitty.images.contains_key(&1), "the one with a placement stays");
        assert_eq!(
            send(&mut s, "a=p,i=2", b""),
            "\x1b_Gi=2;ENOENT:Put command refers to non-existent image with id: 2 and number: 0\x1b\\"
        );
        total_is_exact(&s);
    }

    #[test]
    fn a_retransmit_frees_the_old_data_when_it_starts() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=7,I=0,q=2", &[1u8; 100]), "");
        s.kitty.budget = 150;
        // The first chunk of a retransmit ends the old image: no old data, no old display.
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=7,m=1,q=2", &[2u8; 40]), "");
        assert!(!s.kitty.images.contains_key(&7));
        assert_eq!(s.kitty.held, 0);
        assert_eq!(
            send(&mut s, "a=p,i=7", b""),
            "\x1b_Gi=7;ENOENT:Put command refers to image with id: 7 that could not load its data\x1b\\"
        );
        // A chunk refused for size leaves it deleted.
        assert_eq!(send(&mut s, "m=0,q=1", &[2u8; 200]), "\x1b_Gi=7;EFBIG:Too much data\x1b\\".replace("q=1", ""));
        assert!(!s.kitty.images.contains_key(&7));
        // The next transmission to start forgets it.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=8,q=2", &[1u8; 4]), "");
        assert_eq!(
            send(&mut s, "a=p,i=7", b""),
            "\x1b_Gi=7;ENOENT:Put command refers to non-existent image with id: 7 and number: 0\x1b\\"
        );
        total_is_exact(&s);
    }

    #[test]
    fn a_refused_or_failed_whole_retransmit_deletes_the_old_image() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.kitty.budget = 150;
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=7,q=2", &[1u8; 100]), "");
        // 200 bytes decode over the budget.
        assert_eq!(
            send(&mut s, "a=t,f=32,s=10,v=5,i=7", &[1u8; 200]),
            "\x1b_Gi=7;ENOSPC:Image data exceeds the storage quota\x1b\\"
        );
        assert!(!s.kitty.images.contains_key(&7));
        assert_eq!(
            send(&mut s, "a=p,i=7", b""),
            "\x1b_Gi=7;ENOENT:Put command refers to image with id: 7 that could not load its data\x1b\\"
        );
    }

    #[test]
    fn one_placement_per_placement_id() {
        let mut s = Screen::new(30, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=1,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=2,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=p,i=1,p=5,c=1,r=1,q=2", b""), "");
        assert_eq!(send(&mut s, "a=p,i=2,p=1,P=1,Q=5,H=5,c=1,r=1,q=2", b""), "");
        for k in 0..4 {
            assert_eq!(send(&mut s, &format!("a=p,i=1,p=5,c=1,r=1,H={k},q=2"), b""), "");
        }
        assert_eq!(s.kitty.placements.iter().filter(|p| p.0 == 1 && p.1 == 5).count(), 1);
        assert_eq!(s.kitty.placements.len(), 2, "the child stays attached to the new placement");
        let (_, _, store) = s.kitty.placements.iter().copied().find(|p| p.0 == 1).unwrap();
        let child = s.kitty.placements.iter().find(|p| p.0 == 2).unwrap().2;
        assert_eq!(s.kitty.placement_parents.get(&child), Some(&store));
        // The cycle check runs against the live state before anything is replaced.
        assert_eq!(
            send(&mut s, "a=p,i=1,p=5,P=2,Q=1", b""),
            "\x1b_Gi=1,p=5;ECYCLE:This parent reference creates a cycle\x1b\\"
        );
        assert_eq!(s.kitty.placements.len(), 2);
        // A virtual put with the same id replaces the direct placement.
        assert_eq!(send(&mut s, "a=p,i=1,p=5,U=1,c=2,r=1,q=2", b""), "");
        assert!(!s.kitty.placements.iter().any(|p| p.0 == 1));
        assert_eq!(s.kitty.virtual_placements.len(), 1);
    }

    #[test]
    fn a_covered_placement_is_forgotten_at_once() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=1,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,c=1,r=1,C=1,q=2", b""), "");
        // Another placement id on the same cell stacks instead of erasing (`7aca7c555`).
        assert_eq!(send(&mut s, "a=p,i=1,p=2,c=1,r=1,C=1,q=2", b""), "");
        assert_eq!(s.kitty.direct_placements.len(), 2);
        // Repeating the same (i, p) replaces the earlier placement at once.
        assert_eq!(send(&mut s, "a=p,i=1,p=1,c=1,r=1,C=1,q=2", b""), "");
        assert_eq!(s.kitty.direct_placements.len(), 2);
        assert_eq!(s.kitty.placements.len(), 2);
    }

    #[test]
    fn relatives_leave_with_a_placement_that_scrolled_out() {
        let mut s = Screen::with_scrollback(20, 4, 6);
        s.set_cell_px(10, 20);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=1,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,c=1,r=1,q=2", b""), "");
        // The child sits three rows down, so its rows outlast the parent's.
        assert_eq!(send(&mut s, "a=p,i=1,p=2,P=1,Q=1,V=3,c=1,r=1,q=2", b""), "");
        for _ in 0..10 {
            s.feed(b"\r\n");
        }
        s.prune_tags();
        assert!(s.kitty.placements.is_empty(), "{:?}", s.kitty.placements);
        assert!(s.images.by_id.is_empty(), "the child's tiles go too");
    }

    #[test]
    fn removing_a_placement_clears_its_tiles_on_the_main_screen_under_the_alternate() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=7,c=1,r=1,q=2", &[1u8; 4]), "");
        s.feed(b"\x1b[?1049h");
        assert!(s.alt_screen());
        // Transmitting i=7 on alternate screen keeps primary screen's i=7 untouched.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=7,q=2", &[2u8; 4]), "");
        assert_eq!(s.kitty.placements.len(), 1);
        s.feed(b"\x1b[?1049l");
        // Retransmitting i=7 on primary clears the primary placement and bitmap.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=7,q=2", &[2u8; 4]), "");
        assert!(s.kitty.placements.is_empty());
        assert!(s.images.by_id.is_empty(), "the main screen's tile is cleared and its bitmap freed");
        assert!(s.term().primary_grid()[Line(0)][Column(0)].image().is_none());
    }

    #[test]
    fn a_picture_that_cannot_be_placed_is_an_error_and_no_placement() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.limits.images = 8;
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=1,q=2", &[1u8; 100]), "");
        assert_eq!(
            send(&mut s, "a=p,i=1,c=1,r=1", b""),
            "\x1b_Gi=1;ENOSPC:Image data exceeds the storage quota\x1b\\"
        );
        assert!(s.kitty.placements.is_empty());
    }

    /// kitty's reply to short direct data names both sizes; longer data is cut to the size.
    #[test]
    fn short_direct_data_is_enodata_and_longer_data_is_cut() {
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=1,i=1", &[1u8; 7]), "\x1b_Gi=1;ENODATA:Insufficient image data: 7 < 8\x1b\\");
        assert!(s.kitty.images.is_empty());
        assert_eq!(send(&mut s, "a=t,f=24,s=1,v=1,i=2", &[1u8; 2]), "\x1b_Gi=2;ENODATA:Insufficient image data: 2 < 3\x1b\\");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=3", &[9u8; 10]), "\x1b_Gi=3;OK\x1b\\");
        assert_eq!(s.kitty.images.get(&3).map(|i| i.2.len()), Some(4), "cut to the image size");
    }

    /// A put whose placement fails keeps storage unchanged and removes no parent unless deleted.
    #[test]
    fn a_failed_put_lets_its_gone_parent_go() {
        let mut s = Screen::new(30, 6);
        s.set_cell_px(10, 20);
        s.limits.images = 50;
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=1,p=1,c=1,r=1,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=5,v=5,i=2,q=2", &[1u8; 100]), "");
        let reply = send(&mut s, "a=p,i=2,P=1,Q=1,c=1,r=1", b"");
        assert_eq!(reply, "\x1b_Gi=2;ENOSPC:Image data exceeds the storage quota\x1b\\");
        assert_eq!(s.kitty.placements.len(), 1);
        assert_eq!(send(&mut s, "a=d,d=i,i=1,p=1,q=2", b""), "");
        assert!(s.kitty.placements.is_empty());
        assert!(s.kitty.store_pair.is_empty(), "{:?}", s.kitty.store_pair);
    }

    #[test]
    fn covered_parents_do_not_pile_up_in_the_pair_table() {
        let mut s = Screen::new(30, 6);
        s.set_cell_px(10, 20);
        for i in 1..=3 {
            assert_eq!(send(&mut s, &format!("a=t,f=32,s=1,v=1,i={i},q=2"), &[1u8; 4]), "");
        }
        for _ in 0..300 {
            s.feed(b"\x1b[H");
            assert_eq!(send(&mut s, "a=p,i=1,p=1,c=1,r=1,q=2", b""), "");
            assert_eq!(send(&mut s, "a=p,i=2,p=1,P=1,Q=1,H=5,c=1,r=1,q=2", b""), "");
            // Deleting the parent drops its child and keeps store_pair bounded.
            assert_eq!(send(&mut s, "a=d,d=i,i=1,p=1,q=2", b""), "");
        }
        assert!(s.kitty.store_pair.len() <= s.kitty.placements.len() + 1, "{} entries for {} placements", s.kitty.store_pair.len(), s.kitty.placements.len());
        assert!(s.kitty.placement_parents.is_empty());
    }

    #[test]
    fn a_partly_covered_placement_takes_its_relatives_when_it_scrolls_out() {
        let mut s = Screen::with_scrollback(20, 4, 6);
        s.set_cell_px(10, 20);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=1,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=2,q=2", &[1u8; 4]), "");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,c=2,r=1,q=2", b""), "");
        assert_eq!(send(&mut s, "a=p,i=1,p=2,P=1,Q=1,V=3,c=1,r=1,q=2", b""), "");
        // Cover one of the parent's two cells.
        s.feed(b"\x1b[1;2H");
        assert_eq!(send(&mut s, "a=p,i=2,c=1,r=1,q=2", b""), "");
        assert_eq!(s.kitty.placements.len(), 3, "the parent is still shown");
        s.feed(b"\x1b[4;1H");
        for _ in 0..7 {
            s.feed(b"\n");
        }
        s.prune_tags();
        assert!(s.kitty.placements.is_empty(), "{:?}", s.kitty.placements);
        assert!(s.images.by_id.is_empty());
    }

    #[test]
    fn a_transmit_and_display_that_cannot_place_says_so() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.limits.images = 8;
        assert_eq!(
            send(&mut s, "a=T,f=32,s=5,v=5,i=1,c=1,r=1", &[1u8; 100]),
            "\x1b_Gi=1;ENOSPC:Image data exceeds the storage quota\x1b\\"
        );
        assert!(s.kitty.placements.is_empty());
        assert!(s.kitty.images.contains_key(&1), "the picture itself is stored");
    }

    // ---- Files, temporary files and shared memory (iTerm2 bf47a10db) ----

    const OK_1: &str = "\x1b_Gi=1;OK\x1b\\";
    const READ_FAILED_1: &str = "\x1b_Gi=1;EBADF:Failed to read image file\x1b\\";

    struct Hooks;
    impl Hooks {
        fn will(f: impl Fn(&std::path::Path) + 'static) -> Hooks {
            WILL_OPEN.with(|h| *h.borrow_mut() = Some(Box::new(f)));
            Hooks
        }
        fn did(self, f: impl Fn(&std::path::Path) + 'static) -> Hooks {
            DID_OPEN.with(|h| *h.borrow_mut() = Some(Box::new(f)));
            self
        }
    }
    impl Drop for Hooks {
        fn drop(&mut self) {
            WILL_OPEN.with(|h| *h.borrow_mut() = None);
            DID_OPEN.with(|h| *h.borrow_mut() = None);
        }
    }

    fn pixels(r: u8, g: u8, b: u8) -> Vec<u8> {
        (0..4).flat_map(|_| [r, g, b, 255]).collect()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    /// The pixels stored for image `id`, if any.
    fn stored(s: &Screen, id: u32) -> Option<Vec<u8>> {
        s.kitty.images.get(&id).map(|i| i.2.to_vec())
    }

    /// A new file in the temp folder, named with kitty's marker so t=t accepts it.
    fn marked(td: &TempDir, name: &str, bytes: &[u8]) -> String {
        let p = td.file(&format!("tty-graphics-protocol-{name}"));
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn name_in(td: &TempDir, name: &str) -> String {
        td.file(name).to_string_lossy().into_owned()
    }

    fn plain(td: &TempDir, name: &str, bytes: &[u8]) -> String {
        let p = td.file(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn file_replaced_after_check_is_refused() {
        let td = TempDir::new("kfr");
        let path = plain(&td, "a.png", &png(0, 0, 255));
        let other = plain(&td, "b.png", &png(255, 0, 0));
        let (p2, o2) = (path.clone(), other.clone());
        // The name is checked, then another file takes its place before it is opened.
        let _h = Hooks::will(move |opened| {
            assert_eq!(opened.file_name(), std::path::Path::new(&p2).file_name());
            std::fs::rename(&o2, &p2).unwrap();
        });
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.as_bytes()), READ_FAILED_1);
        assert!(stored(&s, 1).is_none());
    }

    #[test]
    fn file_replaced_after_opening_is_refused() {
        let td = TempDir::new("kfo");
        let path = plain(&td, "a.png", &png(0, 0, 255));
        let p2 = path.clone();
        // Opened, then the name is pointed at a different file: the name no longer names what was read.
        let _h = Hooks::will(|_| {}).did(move |_| {
            std::fs::rename(&p2, format!("{p2}.old")).unwrap();
            std::fs::write(&p2, png(255, 0, 0)).unwrap();
        });
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.as_bytes()), READ_FAILED_1);
        assert!(stored(&s, 1).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn directory_replaced_after_opening_is_refused() {
        let td = TempDir::new("kfd");
        let dir = td.file("b");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("img.png");
        std::fs::write(&path, png(0, 0, 255)).unwrap();
        let (d2, p2) = (dir.clone(), path.clone());
        // A different folder with an allowed file of the same name takes the folder's place.
        let _h = Hooks::will(|_| {}).did(move |_| {
            std::fs::rename(&d2, d2.with_file_name("b-opened")).unwrap();
            std::fs::create_dir(&d2).unwrap();
            std::fs::write(&p2, png(255, 0, 0)).unwrap();
        });
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.to_string_lossy().as_bytes()), READ_FAILED_1);
        assert!(stored(&s, 1).is_none());
    }

    /// Windows twin: a directory junction on the way to the file is pointed at another folder
    /// once the file is open. The name now resolves to another file, so the read is refused.
    #[cfg(windows)] // test: a directory junction
    #[test]
    fn directory_replaced_after_opening_is_refused() {
        let td = TempDir::new("kfd");
        let (x, y) = (td.file("x"), td.file("y"));
        std::fs::create_dir(&x).unwrap();
        std::fs::create_dir(&y).unwrap();
        std::fs::write(x.join("img.png"), png(0, 0, 255)).unwrap();
        std::fs::write(y.join("img.png"), png(255, 0, 0)).unwrap();
        let link = td.file("b");
        let junction = |to: &std::path::Path| {
            let o = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(to).output().unwrap();
            assert!(o.status.success(), "mklink /J: {}", String::from_utf8_lossy(&o.stdout));
        };
        junction(&x);
        let path = link.join("img.png");
        // Through the junction, unswapped, the file loads: the refusal below is the swap's.
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.to_string_lossy().as_bytes()), OK_1);
        assert_eq!(stored(&s, 1), Some(pixels(0, 0, 255)));
        let (l2, y2) = (link.clone(), y.clone());
        let _h = Hooks::will(|_| {}).did(move |_| {
            // Removing a junction removes only the link.
            std::fs::remove_dir(&l2).unwrap();
            let o = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&l2).arg(&y2).output().unwrap();
            assert!(o.status.success());
        });
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.to_string_lossy().as_bytes()), READ_FAILED_1);
        assert!(stored(&s, 1).is_none());
        let _ = std::fs::remove_dir(&link);
    }

    #[test]
    fn file_read_without_a_swap_loads() {
        let td = TempDir::new("kfn");
        let path = plain(&td, "a.png", &png(0, 0, 255));
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let (c1, c2) = (calls.clone(), calls.clone());
        let _h = Hooks::will(move |_| c1.set(c1.get() + 1)).did(move |_| c2.set(c2.get() + 1));
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.as_bytes()), OK_1);
        assert_eq!(calls.get(), 2, "both hooks ran");
    }

    #[test]
    fn size_and_offset_read_only_that_range() {
        let td = TempDir::new("kso");
        let both = [pixels(0, 0, 255), pixels(255, 0, 0)].concat();
        let name = marked(&td, "both", &both);
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,O=16,S=16", name.as_bytes()), OK_1);
        assert_eq!(stored(&s, 1), Some(pixels(255, 0, 0)), "O=16,S=16 reads the second picture");
    }

    #[test]
    fn size_alone_reads_from_the_start() {
        let td = TempDir::new("ksa");
        let path = marked(&td, "both", &[pixels(0, 0, 255), pixels(255, 0, 0)].concat());
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,S=16", path.as_bytes()), OK_1);
        assert_eq!(stored(&s, 1), Some(pixels(0, 0, 255)));
    }

    #[test]
    fn too_little_data_after_the_offset_is_a_read_failure() {
        let td = TempDir::new("ksl");
        let both = [pixels(0, 0, 255), pixels(255, 0, 0)].concat();
        for keys in ["O=24", "O=32", "S=8", "O=16,S=8", "O=4294967295", "O=4294967295,S=4294967295"] {
            let name = marked(&td, "both", &both);
            let mut s = Screen::new(20, 6);
            assert_eq!(send(&mut s, &format!("a=t,t=t,f=32,s=2,v=2,i=1,{keys}"), name.as_bytes()), READ_FAILED_1, "{keys}");
        }
        // A file shorter than the image needs is the same failure.
        let name = marked(&td, "short", b"abc");
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1", name.as_bytes()), READ_FAILED_1, "short");
        // A size past the end reads to the end.
        let name = marked(&td, "both2", &both);
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,O=16,S=4294967295", name.as_bytes()), OK_1);
        assert_eq!(stored(&s, 1), Some(pixels(255, 0, 0)));
    }

    #[test]
    fn compressed_file_media_is_inflated() {
        let td = TempDir::new("kz");
        let packed = zlib(&pixels(255, 0, 0));
        let name = marked(&td, "z", &packed);
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,o=z", name.as_bytes()), OK_1);
        assert_eq!(stored(&s, 1), Some(pixels(255, 0, 0)));
        // Shared memory is not supported on any OS here, compressed or not.
        let mut s = Screen::new(20, 6);
        assert!(send(&mut s, "a=t,t=s,f=32,s=2,v=2,i=1,o=z", b"/shm").contains("EINVAL:Shared memory is not supported"));
    }

    #[test]
    fn small_compressed_file_that_inflates_past_the_budget_is_refused() {
        let td = TempDir::new("kzb");
        // A few dozen bytes of zlib that hold far more than the budget (a zip bomb).
        let bomb = zlib(&vec![0u8; 1 << 20]);
        assert!(bomb.len() < 2048);
        let quota = "\x1b_Gi=1;ENOSPC:Image data exceeds the storage quota\x1b\\";
        let too_big = "\x1b_Gi=1;EINVAL:Failed to inflate image data with error: Z_BUF_ERROR\x1b\\";
        // Plain pixels inflate into a buffer of exactly their size: more is kitty's Z_BUF_ERROR.
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 4096;
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,o=z", marked(&td, "bomb", &bomb).as_bytes()), too_big);
        assert!(stored(&s, 1).is_none(), "nothing past the budget is kept");
        // PNG data has only the budget as its bound.
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 4096;
        assert_eq!(send(&mut s, "a=q,t=t,f=100,i=1,o=z", marked(&td, "bomb2", &bomb).as_bytes()), quota);
        // Pixels that need more than the budget are refused before anything is inflated.
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 4096;
        assert_eq!(send(&mut s, "a=q,t=t,f=32,s=100,v=100,i=1,o=z", marked(&td, "bomb3", &bomb).as_bytes()), quota);
        // The same stream sent directly is bounded the same way.
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 4096;
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=1,o=z", &bomb), too_big);
        assert_eq!(send(&mut s, "a=t,f=100,i=1,o=z", &bomb), quota);
    }

    #[test]
    fn inflated_data_of_the_wrong_size_gets_kittys_texts() {
        let mut s = Screen::new(20, 6);
        let more = zlib(&[pixels(1, 2, 3), vec![0; 4]].concat());
        let less = zlib(&pixels(1, 2, 3)[..12]);
        assert_eq!(send(&mut s, "a=q,f=32,s=2,v=2,i=1,o=z", &more), "\x1b_Gi=1;EINVAL:Failed to inflate image data with error: Z_BUF_ERROR\x1b\\");
        assert_eq!(send(&mut s, "a=q,f=32,s=2,v=2,i=1,o=z", &less), "\x1b_Gi=1;EINVAL:Image data size post inflation does not match expected size\x1b\\");
        assert_eq!(send(&mut s, "a=q,f=32,s=2,v=2,i=1,o=z", &zlib(&pixels(1, 2, 3))), OK_1);
    }

    #[test]
    fn png_signature_problems_get_libpngs_texts() {
        let mut s = Screen::new(20, 6);
        let reply = |s: &mut Screen, data: &[u8]| send(s, "a=q,f=100,i=1", data);
        assert_eq!(reply(&mut s, b"\x89PNG"), "\x1b_Gi=1;EBADPNG:PNG data is truncated: not enough bytes to satisfy read request\x1b\\");
        assert_eq!(reply(&mut s, b""), "\x1b_Gi=1;EBADPNG:PNG data is truncated: not enough bytes to satisfy read request\x1b\\");
        assert_eq!(reply(&mut s, b"0123456789abcdef"), "\x1b_Gi=1;EBADPNG:Not a PNG file\x1b\\");
        assert_eq!(reply(&mut s, b"\x89PNG\n\x1a\r\n0000"), "\x1b_Gi=1;EBADPNG:PNG file corrupted by ASCII conversion\x1b\\");
    }

    #[test]
    fn temporary_file_is_removed_after_a_failed_read() {
        let td = TempDir::new("ktr");
        let short = marked(&td, "bad", b"abc");
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=q,t=t,f=32,s=2,v=2,i=1", short.as_bytes()), READ_FAILED_1);
        assert!(!std::path::Path::new(&short).exists(), "an opened temporary file is deleted whatever its data");
        // A name that is not a regular file is never deleted.
        let dir = td.file("tty-graphics-protocol-dir");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(send(&mut s, "a=q,t=t,f=32,s=2,v=2,i=1", dir.to_string_lossy().as_bytes()), READ_FAILED_1);
        assert!(dir.exists());
    }

    #[test]
    fn temp_file_over_the_budget_reads_up_to_the_bound() {
        let td = TempDir::new("ktb");
        let big = [pixels(255, 0, 0), vec![0u8; 400]].concat();
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 64;
        // Raw pixels need 16 bytes: only those are read, so the larger file loads.
        let t = marked(&td, "big", &big);
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1", t.as_bytes()), OK_1);
        assert_eq!(stored(&s, 1), Some(pixels(255, 0, 0)));
        // PNG data may use the whole budget: 64 bytes are read and are no PNG.
        let t = marked(&td, "zeros", &vec![0u8; 400]);
        assert_eq!(send(&mut s, "a=q,t=t,f=100,i=1", t.as_bytes()), "\x1b_Gi=1;EBADPNG:Not a PNG file\x1b\\");
        // A file named by t=f over the budget is refused, not read in part.
        s.kitty.budget = 4096;
        let f = plain(&td, "big.png", &padded_png(4097));
        assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", f.as_bytes()), READ_FAILED_1);
        // ... and read when it is exactly the budget.
        let exact = plain(&td, "exact.png", &padded_png(4096));
        assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", exact.as_bytes()), OK_1);
    }

    #[test]
    fn temp_file_failures_get_kittys_texts() {
        let td = TempDir::new("ktx");
        let mut s = Screen::new(20, 6);
        let outside = td.file("plain.rgba");
        std::fs::write(&outside, pixels(1, 2, 3)).unwrap();
        for name in [td.file("tty-graphics-protocol-missing"), td.to_path_buf(), outside.clone()] {
            assert_eq!(send(&mut s, "a=q,t=t,f=32,s=2,v=2,i=1", name.to_string_lossy().as_bytes()), READ_FAILED_1, "{name:?}");
        }
        assert!(outside.exists(), "a file without the marker is not deleted");
        let text = marked(&td, "text", b"0123456789abcdef");
        assert_eq!(send(&mut s, "a=q,t=t,f=100,i=1", text.as_bytes()), "\x1b_Gi=1;EBADPNG:Not a PNG file\x1b\\");
        let not_zlib = marked(&td, "nz", b"this is not zlib");
        assert_eq!(send(&mut s, "a=q,t=t,f=32,s=2,v=2,i=1,o=z", not_zlib.as_bytes()), "\x1b_Gi=1;EINVAL:Failed to inflate image data with error: Z_DATA_ERROR\x1b\\");
        // A file named by t=f answers every failure alike.
        let text = plain(&td, "text", b"0123456789abcdef");
        let broken = plain(&td, "broken", b"\x89PNG\r\n\x1a\n;not a chunk");
        let short = plain(&td, "short", b"abc");
        let whole = png(1, 2, 3);
        let cut = plain(&td, "cut", &whole[..whole.len() / 2]);
        let folder = td.to_path_buf().to_string_lossy().into_owned();
        let missing = name_in(&td, "missing");
        for name in [text, broken, short, cut, folder, missing] {
            assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", name.as_bytes()), READ_FAILED_1, "{name}");
        }
        let ok = plain(&td, "ok.png", &whole);
        assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", ok.as_bytes()), OK_1);
    }

    #[test]
    fn more_flag_is_ignored_for_file_media() {
        let td = TempDir::new("kmf");
        for medium in ["f", "t"] {
            let name = if medium == "t" { marked(&td, "m", &pixels(255, 0, 0)) } else { plain(&td, "m.png", &png(255, 0, 0)) };
            let format = if medium == "t" { "f=32,s=2,v=2" } else { "f=100" };
            let mut s = Screen::new(20, 6);
            assert_eq!(send(&mut s, &format!("a=t,t={medium},{format},i=1,m=1"), name.as_bytes()), OK_1, "t={medium}");
            assert_eq!(stored(&s, 1), Some(pixels(255, 0, 0)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn temp_fifo_is_not_deleted_or_waited_on() {
        let td = TempDir::new("ktf");
        let fifo = td.file("tty-graphics-protocol-pipe");
        let name = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=q,t=t,f=32,s=1,v=1,i=1", fifo.to_string_lossy().as_bytes()), READ_FAILED_1);
        assert!(fifo.exists());
    }

    /// Runs `body` on its own thread (the test hooks are per thread) and fails instead of hanging
    /// when it does not finish; `release` unblocks a reader stuck on a pipe.
    #[cfg(unix)]
    fn bounded(what: &str, release: impl FnOnce(), body: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        let h = std::thread::spawn(move || {
            body();
            let _ = tx.send(());
        });
        if rx.recv_timeout(std::time::Duration::from_secs(20)).is_err() {
            release();
            let _ = h.join();
            panic!("{what} blocked");
        }
        h.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn file_replaced_by_a_fifo_after_the_checks_is_refused_without_waiting() {
        for medium in ["f", "t"] {
            let td = TempDir::new("kfi");
            let path = if medium == "t" { marked(&td, "swapped", &pixels(255, 0, 0)) } else { plain(&td, "swapped.png", &png(255, 0, 0)) };
            let format = if medium == "t" { "f=32,s=2,v=2" } else { "f=100" };
            let (p1, p2) = (path.clone(), path.clone());
            bounded(
                "reading a pipe swapped in",
                || {
                    // Opening the pipe for writing ends a reader's wait.
                    let _ = std::fs::OpenOptions::new().write(true).custom_flags_nonblock().open(&p2);
                },
                move || {
                    let swap = p1.clone();
                    let _h = Hooks::will(move |_| {
                        std::fs::remove_file(&swap).unwrap();
                        let name = std::ffi::CString::new(swap.as_bytes()).unwrap();
                        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                    });
                    let mut s = Screen::new(20, 6);
                    assert_eq!(send(&mut s, &format!("a=t,t={medium},{format},i=1"), p1.as_bytes()), READ_FAILED_1);
                    assert!(stored(&s, 1).is_none());
                },
            );
        }
    }

    #[cfg(unix)]
    trait NonBlockingOpen {
        fn custom_flags_nonblock(&mut self) -> &mut Self;
    }
    #[cfg(unix)]
    impl NonBlockingOpen for std::fs::OpenOptions {
        fn custom_flags_nonblock(&mut self) -> &mut Self {
            use std::os::unix::fs::OpenOptionsExt;
            self.custom_flags(libc::O_NONBLOCK)
        }
    }

    /// A folder `a/.ssh` holding the denied picture, a folder `b` holding an allowed one, and the
    /// path of the allowed picture, all under a canonical temp folder.
    #[cfg(unix)]
    fn ssh_swap_setup(td: &TempDir) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = std::fs::canonicalize(td.path()).unwrap();
        let denied = root.join("a/.ssh");
        std::fs::create_dir_all(&denied).unwrap();
        let denied_file = denied.join("img.png");
        std::fs::write(&denied_file, png(0, 0, 255)).unwrap();
        let allowed = root.join("b");
        std::fs::create_dir(&allowed).unwrap();
        let path = allowed.join("img.png");
        std::fs::write(&path, png(0, 0, 255)).unwrap();
        (root, allowed, denied_file, path)
    }

    #[cfg(unix)]
    #[test]
    fn directory_swapped_for_a_link_to_a_denied_place_is_refused() {
        let td = TempDir::new("kds");
        let (root, allowed, _denied_file, path) = ssh_swap_setup(&td);
        // After the checks, the folder becomes a link to the .ssh folder.
        let _h = Hooks::will(move |_| {
            std::fs::rename(&allowed, root.join("b-moved")).unwrap();
            std::os::unix::fs::symlink("a/.ssh", &allowed).unwrap();
        });
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.to_string_lossy().as_bytes()), READ_FAILED_1);
        assert!(stored(&s, 1).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn file_opened_in_a_denied_place_is_refused_when_its_name_looks_allowed_again() {
        let td = TempDir::new("kdh");
        let (root, allowed, denied_file, path) = ssh_swap_setup(&td);
        let (a2, p2) = (allowed.clone(), path.clone());
        // Opened through the link; then the name is put back as a real folder holding a hard link
        // to the denied file, so the name resolves to an allowed place and names the opened file.
        let _h = Hooks::will(move |_| {
            std::fs::rename(&allowed, root.join("b-moved")).unwrap();
            std::os::unix::fs::symlink("a/.ssh", &allowed).unwrap();
        })
        .did(move |_| {
            std::fs::remove_file(&a2).unwrap();
            std::fs::create_dir(&a2).unwrap();
            std::fs::hard_link(&denied_file, &p2).unwrap();
        });
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,t=f,f=100,i=1", path.to_string_lossy().as_bytes()), READ_FAILED_1);
        assert!(stored(&s, 1).is_none());
    }

    // ---- t=f reads only whole PNG files by absolute path; a remote session reads no file
    // (iTerm2 0ba18b4ac, aff305c48) ----

    /// A 2x2 PNG of one color; it decodes to `pixels(r, g, b)`.
    fn png(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([r, g, b, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A PNG padded after its end to `len` bytes, which its decoder ignores.
    fn padded_png(len: usize) -> Vec<u8> {
        let mut p = png(1, 2, 3);
        assert!(p.len() <= len);
        p.resize(len, 0);
        p
    }

    /// Sends one command; the reply, the paths judged (no stat or open happens without one) and
    /// the files about to be opened.
    fn probed(s: &mut Screen, keys: &str, data: &[u8]) -> (String, usize, usize) {
        let opened = std::rc::Rc::new(std::cell::Cell::new(0));
        let o = opened.clone();
        let _h = Hooks::will(move |_| o.set(o.get() + 1));
        let before = crate::localfs::judged_count();
        let reply = send(s, keys, data);
        (reply, crate::localfs::judged_count() - before, opened.get())
    }

    /// Refused with the one read failure, and nothing on disk was looked at.
    fn refused_unprobed(s: &mut Screen, keys: &str, data: &[u8]) {
        assert_eq!(probed(s, keys, data), (READ_FAILED_1.to_string(), 0, 0), "{keys}");
    }

    /// Accepted, after the file was judged and opened.
    fn loads(s: &mut Screen, keys: &str, data: &[u8]) {
        let (reply, judged, opened) = probed(s, keys, data);
        assert_eq!(reply, OK_1, "{keys}");
        assert!(judged > 0 && opened == 1, "{keys}: {judged} {opened}");
    }

    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn relative_file_name_is_refused_before_any_probe() {
        // A real picture in the working folder, so only the form of the name can refuse it.
        let name = format!("termurion-kitty-rel-{}.png", std::process::id());
        let full = std::env::current_dir().unwrap().join(&name);
        std::fs::write(&full, png(1, 2, 3)).unwrap();
        let _gone = Gone(full.clone());
        assert!(std::path::Path::new(&name).is_file());
        let mut s = Screen::new(20, 6);
        for n in [name.clone(), format!("./{name}"), format!("~/{name}")] {
            refused_unprobed(&mut s, "a=q,t=f,f=100,i=1", n.as_bytes());
        }
        loads(&mut s, "a=q,t=f,f=100,i=1", full.to_string_lossy().as_bytes());
    }

    #[test]
    fn file_media_needs_f100() {
        let td = TempDir::new("kff");
        let raw = plain(&td, "raw", &pixels(1, 2, 3));
        let image = plain(&td, "img.png", &png(1, 2, 3));
        let mut s = Screen::new(20, 6);
        for keys in ["a=q,t=f,f=32,s=2,v=2,i=1", "a=q,t=f,f=24,s=1,v=1,i=1", "a=q,t=f,f=8,s=2,v=2,i=1", "a=q,t=f,f=16,s=2,v=2,i=1", "a=q,t=f,s=2,v=2,i=1", "a=q,t=f,f=99,i=1"] {
            refused_unprobed(&mut s, keys, raw.as_bytes());
            refused_unprobed(&mut s, keys, image.as_bytes());
        }
        loads(&mut s, "a=q,t=f,f=100,i=1", image.as_bytes());
    }

    #[test]
    fn file_media_refuses_compression() {
        let td = TempDir::new("kfz");
        let packed = plain(&td, "img.png.z", &zlib(&png(1, 2, 3)));
        let image = plain(&td, "img.png", &png(1, 2, 3));
        let mut s = Screen::new(20, 6);
        for keys in ["a=q,t=f,f=100,o=z,i=1", "a=q,t=f,f=100,o=x,i=1"] {
            refused_unprobed(&mut s, keys, packed.as_bytes());
            refused_unprobed(&mut s, keys, image.as_bytes());
        }
        loads(&mut s, "a=q,t=f,f=100,i=1", image.as_bytes());
    }

    #[test]
    fn file_media_refuses_offset_and_size() {
        let td = TempDir::new("kfs");
        let bytes = png(1, 2, 3);
        let image = plain(&td, "img.png", &bytes);
        let shifted = plain(&td, "shifted", &[b"12345678".to_vec(), bytes.clone()].concat());
        let mut s = Screen::new(20, 6);
        refused_unprobed(&mut s, "a=q,t=f,f=100,O=8,i=1", shifted.as_bytes());
        refused_unprobed(&mut s, "a=q,t=f,f=100,S=8,i=1", image.as_bytes());
        refused_unprobed(&mut s, &format!("a=q,t=f,f=100,S={},i=1", bytes.len()), image.as_bytes());
        refused_unprobed(&mut s, "a=q,t=f,f=100,O=1,S=1,i=1", image.as_bytes());
        loads(&mut s, "a=q,t=f,f=100,O=0,S=0,i=1", image.as_bytes());
    }

    /// The read itself refuses a file that does not begin with the PNG signature, whatever its
    /// size, so its contents are never taken in.
    #[test]
    fn non_png_file_is_refused_whatever_its_size() {
        let td = TempDir::new("kfp");
        let budget = 4096;
        let image = png(1, 2, 3);
        let files = [
            plain(&td, "small", b"hello"),
            plain(&td, "large", &vec![b'A'; budget * 2]),
            plain(&td, "empty", b""),
            plain(&td, "cut", &image[..7]),
            plain(&td, "nearly", &[b"\x89PNG\n\x1a\r\n".to_vec(), image[8..].to_vec()].concat()),
        ];
        let mut s = Screen::new(20, 6);
        s.kitty.budget = budget;
        for f in &files {
            assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", f.as_bytes()), READ_FAILED_1, "{f}");
            assert_eq!(read_media(f.as_bytes(), false, &ReadSpec::whole(budget as u64)), None, "{f}");
        }
        let ok = plain(&td, "img.png", &image);
        assert_eq!(read_media(ok.as_bytes(), false, &ReadSpec::whole(budget as u64)), Some(image));
    }

    #[test]
    fn png_over_the_budget_is_refused_after_the_signature() {
        let td = TempDir::new("kfb");
        let over = plain(&td, "over.png", &padded_png(4097));
        let exact = plain(&td, "exact.png", &padded_png(4096));
        let mut s = Screen::new(20, 6);
        s.kitty.budget = 4096;
        assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", over.as_bytes()), READ_FAILED_1);
        assert_eq!(send(&mut s, "a=q,t=f,f=100,i=1", exact.as_bytes()), OK_1);
    }

    #[test]
    fn whole_png_file_still_loads() {
        let td = TempDir::new("kfw");
        let image = plain(&td, "img.png", &png(1, 2, 3));
        for keys in ["a=t,t=f,f=100,i=1", "a=T,t=f,f=100,i=1", "a=t,t=f,f=100,i=1,m=1"] {
            let mut s = Screen::new(20, 6);
            loads(&mut s, keys, image.as_bytes());
            assert_eq!(stored(&s, 1), Some(pixels(1, 2, 3)), "{keys}");
        }
        loads(&mut Screen::new(20, 6), "a=q,t=f,f=100,i=1", image.as_bytes());
    }

    /// A shell that reports another host, as shell integration does.
    fn shell_on(host: &str) -> Screen {
        let mut s = Screen::new(20, 6);
        s.host_policy.local_names = vec!["pc".to_string()].into();
        s.feed(format!("\x1b]1337;RemoteHost=me@{host}\x07").as_bytes());
        s
    }

    #[test]
    fn remote_session_refuses_file_and_temp_media() {
        let td = TempDir::new("kfr-remote");
        let image = plain(&td, "img.png", &png(1, 2, 3));
        let temp = marked(&td, "remote", &pixels(1, 2, 3));
        let mut s = shell_on("elsewhere");
        assert_eq!(s.shell().host_local, Some(false));
        for action in ["q", "t", "T"] {
            for more in ["", ",m=1"] {
                refused_unprobed(&mut s, &format!("a={action},t=f,f=100,i=1{more}"), image.as_bytes());
                refused_unprobed(&mut s, &format!("a={action},t=t,f=32,s=2,v=2,i=1{more}"), temp.as_bytes());
            }
        }
        assert!(stored(&s, 1).is_none());
        assert!(std::path::Path::new(&temp).exists(), "a refused temporary file is not opened or deleted");
        // A chunked direct upload does not carry a later file command past the check.
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=1,m=1", &pixels(1, 2, 3)[..4]), "");
        refused_unprobed(&mut s, "a=t,t=f,f=100,i=1", image.as_bytes());
        // Direct data still loads.
        assert_eq!(send(&mut s, "a=t,f=100,i=1", &png(1, 2, 3)), OK_1);
        // The same requests load where the host is this computer, or none was reported.
        for mut local in [shell_on("pc"), Screen::new(20, 6)] {
            loads(&mut local, "a=q,t=f,f=100,i=1", image.as_bytes());
        }
        loads(&mut shell_on("pc"), "a=q,t=t,f=32,s=2,v=2,i=1", temp.as_bytes());
        // Back at this computer, the session reads files again.
        s.feed(b"\x1b]1337;RemoteHost=me@pc\x07");
        loads(&mut s, "a=q,t=f,f=100,i=1", image.as_bytes());
    }

    /// An animation frame reads a file only where an image would: never on a session on another
    /// computer, and no other animation command reads one anywhere.
    #[test]
    fn animation_frame_from_a_file_reads_only_on_this_computer() {
        let td = TempDir::new("kfa");
        let image = plain(&td, "frame.png", &png(1, 2, 3));
        for remote in [false, true] {
            let mut s = if remote { shell_on("elsewhere") } else { Screen::new(20, 6) };
            send(&mut s, "a=t,f=32,s=2,v=2,i=1,q=2", &pixels(9, 9, 9));
            for keys in ["a=a,i=1,t=f", "a=c,i=1,t=f", "a=p,i=1,t=f,q=2"] {
                let (_, judged, opened) = probed(&mut s, keys, image.as_bytes());
                assert_eq!((judged, opened), (0, 0), "{keys}");
            }
            for keys in ["a=f,i=1,t=f,f=100", "a=f,i=1,t=t,f=100", "a=f,i=1,t=f,f=100,m=1"] {
                let (reply, judged, opened) = probed(&mut s, keys, image.as_bytes());
                if remote {
                    assert_eq!((judged, opened), (0, 0), "{keys}");
                    assert!(reply.ends_with(";EBADF:Failed to read image file\x1b\\"), "{keys}: {reply}");
                } else if keys.contains("t=t") {
                    assert!(reply.contains("EBADF"), "no marker in its name: {reply}");
                    assert!(std::path::Path::new(&image).exists());
                } else {
                    assert!(reply.ends_with(";OK\x1b\\") && opened > 0, "{keys}: {reply}");
                }
            }
        }
    }

    #[test]
    fn shared_memory_stays_refused() {
        for mut s in [Screen::new(20, 6), shell_on("elsewhere")] {
            let (reply, judged, opened) = probed(&mut s, "a=q,t=s,f=100,i=1", b"/shm");
            assert_eq!((reply.as_str(), judged, opened), ("\x1b_Gi=1;EINVAL:Shared memory is not supported\x1b\\", 0, 0));
        }
    }

    #[test]
    fn temp_file_rules_unchanged() {
        let td = TempDir::new("kft");
        let both = [pixels(0, 0, 255), pixels(255, 0, 0)].concat();
        let mut s = Screen::new(20, 6);
        loads(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,O=16,S=16", marked(&td, "os", &both).as_bytes());
        assert_eq!(stored(&s, 1), Some(pixels(255, 0, 0)));
        loads(&mut s, "a=t,t=t,f=32,s=2,v=2,i=1,o=z", marked(&td, "z", &zlib(&pixels(1, 2, 3))).as_bytes());
        assert_eq!(stored(&s, 1), Some(pixels(1, 2, 3)));
    }

    #[cfg(windows)] // test: drive letters
    #[test]
    fn drive_absolute_path_is_accepted() {
        let td = TempDir::new("kfda");
        let image = plain(&td, "img.png", &png(1, 2, 3));
        assert_eq!(image.as_bytes()[1], b':');
        for name in [image.clone(), image.replace('\\', "/"), format!(r"\\?\{image}")] {
            loads(&mut Screen::new(20, 6), "a=q,t=f,f=100,i=1", name.as_bytes());
        }
    }

    #[cfg(windows)] // test: drive letters and device names
    #[test]
    fn drive_relative_path_is_refused() {
        if !crate::platform::windows_only("drive letters and device names") {
            return;
        }
        let file = format!("termurion-kitty-drive-{}.png", std::process::id());
        let cwd = std::env::current_dir().unwrap();
        let full = cwd.join(&file);
        std::fs::write(&full, png(1, 2, 3)).unwrap();
        let _gone = Gone(full.clone());
        let full = full.to_string_lossy().into_owned();
        let drive = &full[..2];
        let mut s = Screen::new(20, 6);
        // Relative to the drive's folder, rooted on no drive, and a bare device name.
        for name in [format!("{drive}{file}"), full[2..].to_string(), full[2..].replace('\\', "/"), "NUL".to_string()] {
            assert!(std::path::Path::new(&name).is_relative() || name == "NUL", "{name}");
            refused_unprobed(&mut s, "a=q,t=f,f=100,i=1", name.as_bytes());
        }
        // Absolute to Windows, and the judge still refuses them: shares and devices.
        let share = format!(r"\\localhost\{}$\{}", &full[..1], &full[3..]);
        for name in [share.clone(), share.replace('\\', "/"), format!(r"\\?\UNC\{}", &share[2..]), r"\\.\NUL".to_string(), r"\\.\pipe\x".to_string(), format!(r"{drive}\NUL")] {
            let (reply, _, opened) = probed(&mut s, "a=q,t=f,f=100,i=1", name.as_bytes());
            assert_eq!((reply.as_str(), opened), (READ_FAILED_1, 0), "{name}");
        }
        loads(&mut s, "a=q,t=f,f=100,i=1", full.as_bytes());
    }

    #[test]
    fn lowercase_delete_keeps_data_uppercase_frees() {
        let px = [1u8, 2, 3, 4];
        for (lower, upper, setup) in [
            ("d=a", "d=A", ""),
            ("d=c", "d=C", ""),
            ("d=p,x=1,y=1", "d=P,x=1,y=1", ""),
            ("d=q,x=1,y=1", "d=Q,x=1,y=1", ""),
            ("d=x,x=1", "d=X,x=1", ""),
            ("d=y,y=1", "d=Y,y=1", ""),
            ("d=i,i=10", "d=I,i=10", ""),
            ("d=r,x=10,y=10", "d=R,x=10,y=10", ""),
        ] {
            let _ = setup;
            let mut s = Screen::new(20, 6);
            s.set_cell_px(10, 20);
            assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=10,q=2", &px), "");
            assert_eq!(send(&mut s, "a=p,i=10,c=1,r=1,C=1,q=2", b""), "");
            send(&mut s, &format!("a=d,{lower},q=2"), b"");
            assert!(s.kitty.placements.is_empty(), "{lower} must remove placement");
            assert_eq!(send(&mut s, "a=p,i=10,c=1,r=1,C=1", b""), "\x1b_Gi=10;OK\x1b\\", "{lower} must keep image data");
            send(&mut s, &format!("a=d,{upper},q=2"), b"");
            assert!(s.kitty.placements.is_empty(), "{upper} must remove placement");
            assert_eq!(
                send(&mut s, "a=p,i=10,c=1,r=1", b""),
                "\x1b_Gi=10;ENOENT:Put command refers to non-existent image with id: 10 and number: 0\x1b\\",
                "{upper} must free image data"
            );
        }
        // d=n / d=N with image number I=77.
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let r = send(&mut s, "a=t,f=32,s=1,v=1,I=77", &px);
        let id: u32 = r.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        send(&mut s, "a=p,I=77,c=1,r=1,q=2", b"");
        send(&mut s, "a=d,d=n,I=77,q=2", b"");
        assert_eq!(send(&mut s, "a=p,I=77,c=1,r=1", b""), format!("\x1b_Gi={id},I=77;OK\x1b\\"));
        send(&mut s, "a=d,d=N,I=77,q=2", b"");
        assert_eq!(
            send(&mut s, "a=p,I=77,c=1,r=1", b""),
            "\x1b_GI=77;ENOENT:Put command refers to non-existent image with id: 0 and number: 77\x1b\\"
        );
    }

    /// A query that names no image id is ignored whatever is in progress (iTerm2's `execute`):
    /// it is no chunk of an upload, reads no file, and still ends a refused animation frame.
    #[test]
    fn an_idless_query_is_ignored_even_during_an_upload() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let td = crate::test_tmp::TempDir::new("kitty-idless-q");
        let file = td.path().join("px");
        std::fs::write(&file, png(1, 2, 3)).unwrap();
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,m=1", &[1u8, 2]), "");
        let (reply, judged, opened) = probed(&mut s, "a=q,f=100,t=f", file.to_string_lossy().as_bytes());
        assert_eq!((reply.as_str(), judged, opened), ("", 0, 0));
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1", &[9u8; 2]), "");
        assert!(s.kitty.pending.is_some(), "the upload is still in progress");
        assert_eq!(send(&mut s, "m=0", &[3u8, 4]), "\x1b_Gi=5;OK\x1b\\");
    }

    /// A query that takes a chunked upload past its limit is answered with its own keys and q, as
    /// iTerm2's `continueChunkedTransmission` keeps the first chunk's for other chunks only.
    #[test]
    fn a_query_chunk_past_the_limit_is_answered_with_its_own_q() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=5,m=1,q=2", &[1u8; 8]), "");
        assert_eq!(send(&mut s, "a=q,i=5", &[1u8; 8]), "\x1b_Gi=5;EFBIG:Too much data\x1b\\");
    }

    #[test]
    fn d_i_and_d_n_without_their_number_delete_nothing() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        // Id-less image survives d=i and d=I without an id.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=d,d=i", b""), "");
        assert_eq!(s.kitty.placements.len(), 1);
        assert_eq!(send(&mut s, "a=d,d=I", b""), "");
        assert_eq!(s.kitty.placements.len(), 1);
        // d=i,I=7 (no i=) must not look up by image number.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,I=7,c=1,r=1,q=2", &px), "");
        assert_eq!(s.kitty.placements.len(), 2);
        assert_eq!(send(&mut s, "a=d,d=i,I=7", b""), "");
        assert_eq!(s.kitty.placements.len(), 2, "d=i without i= must not delete by I=");
        // d=n,i=5 (no I=) must not look up by image id.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=5,c=1,r=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=6,c=1,r=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=d,d=n,i=5", b""), "");
        assert!(s.kitty.placements.iter().any(|p| p.0 == 5), "d=n without I= must not target i=5");
    }

    #[test]
    fn kitty_answers_animation() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=5,c=1,r=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,I=7,q=2", &px), "");
        assert_eq!(send(&mut s, "a=f,i=5,f=32,s=2,v=2", &[0u8; 16]), answer("i=5,r=2;EINVAL:Frame width 2 larger than image width: 1"));
        assert_eq!(send(&mut s, "a=f,i=5,f=32,s=1,v=1", &px), answer("i=5,r=2;OK"));
        assert_eq!(send(&mut s, "a=f,i=5,p=3,r=1,f=32,s=1,v=1", &px), answer("i=5,p=3,r=1;OK"));
        assert_eq!(send(&mut s, "a=f,i=5,r=7,f=32,s=1,v=1", &px), answer("i=5,r=3;OK"));
        assert_eq!(send(&mut s, "a=f,I=7,f=32,s=1,v=1", &px), answer("I=7,r=2;OK"));
        assert_eq!(send(&mut s, "a=c,i=5,r=1,c=2", b""), answer("i=5;OK"));
        assert_eq!(send(&mut s, "a=c,i=5,r=1,c=2,q=1", b""), "");
        assert_eq!(send(&mut s, "a=c,i=5,r=9,c=2,q=1", b""), answer("i=5;ENOENT:No source frame number 9 exists in image id: 5 "));
        assert_eq!(send(&mut s, "a=c,i=5,r=9,c=2,q=2", b""), "");
        assert_eq!(send(&mut s, "a=f,i=5,f=32,s=1,v=1,q=2", &px), "");
        // A chunked frame replies once, on the final chunk.
        assert_eq!(send(&mut s, "a=f,i=5,f=32,s=1,v=1,m=1", &px[..2]), "");
        assert_eq!(send(&mut s, "m=0", &px[2..]), answer("i=5,r=5;OK"));
        // A control command on an existing image gets no reply.
        assert_eq!(send(&mut s, "a=a,i=5,s=3", b""), "");
    }

    #[test]
    fn frame_load_direct_chunked_file_and_temp() {
        let td = TempDir::new("kanim");
        let mut s = white_image();
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=4,v=4", &fill(BLUE, 16)), answer("i=1,r=2;OK"));
        send(&mut s, "a=a,i=1,c=2", b"");
        assert_eq!(shown(&mut s, 0, 0), BLUE);
        let green = fill(GREEN, 16);
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=4,v=4,m=1", &green[..32]), "");
        assert_eq!(send(&mut s, "m=0", &green[32..]), answer("i=1,r=3;OK"));
        send(&mut s, "a=a,i=1,c=3", b"");
        assert_eq!(shown(&mut s, 0, 0), GREEN);
        // t=f takes only a whole PNG by its absolute path, as for an image.
        let red = {
            let img = image::RgbaImage::from_pixel(4, 4, image::Rgba(RED));
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            plain(&td, "red.png", &buf.into_inner())
        };
        assert_eq!(send(&mut s, "a=f,i=1,t=f,f=100", red.as_bytes()), answer("i=1,r=4;OK"));
        send(&mut s, "a=a,i=1,c=4", b"");
        assert_eq!(shown(&mut s, 0, 0), RED);
        let raw = plain(&td, "raw.bin", &fill(BLUE, 16));
        let refused = answer("i=1,r=5;EBADF:Failed to read image file");
        assert_eq!(send(&mut s, "a=f,i=1,t=f,f=32,s=4,v=4", raw.as_bytes()), refused);
        assert_eq!(send(&mut s, "a=f,i=1,t=f,f=100", b"red.png"), refused);
        assert_eq!(send(&mut s, "a=f,i=1,t=f,f=100,S=8", red.as_bytes()), refused);
        // A temporary file holds raw pixels and is deleted once read; too little data tells nothing.
        let short = marked(&td, "short", &[0u8; 10]);
        assert_eq!(send(&mut s, "a=f,i=1,t=t,f=32,s=4,v=4", short.as_bytes()), refused);
        let tmp = marked(&td, "frame", &fill(BLUE, 16));
        assert_eq!(send(&mut s, "a=f,i=1,t=t,f=32,s=4,v=4", tmp.as_bytes()), answer("i=1,r=5;OK"));
        assert!(!std::path::Path::new(&tmp).exists());
        // Compressed RGB, and too little direct data.
        assert_eq!(send(&mut s, "a=f,i=1,f=24,s=4,v=4,o=z", &zlib(&[7u8; 48])), answer("i=1,r=6;OK"));
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=4,v=4", &[0u8; 8]), answer("i=1,r=7;ENODATA:Insufficient image data 8 < 64"));
    }

    #[test]
    fn shared_memory_frames_stay_refused() {
        let mut s = white_image();
        assert_eq!(send(&mut s, "a=f,i=1,t=s,f=32,s=4,v=4", b"/name"), answer("i=1,r=2;EINVAL:Shared memory is not supported"));
    }

    #[test]
    fn compose_copies_a_rect_between_frames() {
        let mut s = white_image();
        // A still image has only its root frame: nothing is copied to answer this.
        let held = s.kitty.held;
        assert_eq!(send(&mut s, "a=c,i=1,r=2,c=1", b""), answer("i=1;ENOENT:No source frame number 2 exists in image id: 1 "));
        assert_eq!(send(&mut s, "a=c,i=1,r=1,c=2", b""), answer("i=1;ENOENT:No destination frame number 2 exists in image id: 1 "));
        assert_eq!(send(&mut s, "a=c,i=1,r=1,c=1,x=3,w=2,h=1", b""), answer("i=1;EINVAL:The destination rectangle is out of bounds"));
        assert_eq!(s.kitty.held, held, "a failed command keeps no copy");
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,q=2", &fill(BLUE, 16));
        assert_eq!(send(&mut s, "a=c,i=1,r=2,c=1,w=2,h=2,x=2,y=2", b""), answer("i=1;OK"));
        assert_eq!((shown(&mut s, 0, 0), shown(&mut s, 2, 2), shown(&mut s, 1, 2)), (WHITE, BLUE, WHITE));
        assert_eq!(send(&mut s, "a=c,i=1,r=2,c=1,w=4294967295,h=4294967295,x=4294967295,X=4294967295", b""), answer("i=1;EINVAL:The destination rectangle is out of bounds"));
    }

    #[test]
    fn control_starts_stops_and_loops() {
        let mut s = three_frames();
        let drawn = drawn(&mut s);
        send(&mut s, "a=a,i=1,r=1,z=10,s=3,v=3", b"");
        let t = crate::anim_refresh::now();
        let at = |s: &mut Screen, ms: u32| s.advance_kitty_animations(&drawn, t + f64::from(ms) / 1000.0);
        let (changed, next) = at(&mut s, 0);
        assert!(!changed && next.is_some(), "the root frame has 10 ms");
        for (ms, color) in [(20, BLUE), (70, GREEN), (120, WHITE), (140, BLUE), (190, GREEN)] {
            assert!(at(&mut s, ms).0, "{ms}");
            assert_eq!(shown(&mut s, 0, 0), color, "{ms}");
        }
        assert_eq!(at(&mut s, 1000), (false, None), "v=3 plays the frames twice");
        send(&mut s, "a=a,i=1,s=3,v=1", b"");
        assert!(at(&mut s, 2000).0);
        send(&mut s, "a=a,i=1,s=1", b"");
        assert_eq!(at(&mut s, 3000), (false, None), "s=1 stops it");
        // Loading waits at the last frame for more.
        send(&mut s, "a=a,i=1,c=3,s=2", b"");
        assert_eq!(at(&mut s, 4000), (false, None));
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,q=2", &fill(RED, 16));
        assert!(at(&mut s, 5000).0);
        assert_eq!(shown(&mut s, 0, 0), RED);
    }

    #[test]
    fn control_before_the_frames_is_kept() {
        let mut s = white_image();
        let held = s.kitty.held;
        send(&mut s, "a=a,i=1,s=3,r=1,z=100,c=1", b"");
        assert_eq!(s.kitty.held, held, "a still image gets no copy");
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,q=2", &fill(BLUE, 16));
        let drawn = drawn(&mut s);
        let t = crate::anim_refresh::now();
        assert!(!s.advance_kitty_animations(&drawn, t + 0.05).0);
        assert!(s.advance_kitty_animations(&drawn, t + 0.2).0);
        assert_eq!(shown(&mut s, 0, 0), BLUE);
        // The same during a chunked transmission.
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let white = fill(WHITE, 16);
        send(&mut s, "a=T,i=1,f=32,s=4,v=4,q=2,C=1,m=1", &white[..32]);
        assert_eq!(send(&mut s, "a=a,s=3,r=1,z=100", b""), "");
        send(&mut s, "m=0", &white[32..]);
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,q=2", &fill(BLUE, 16));
        let drawn = self::drawn(&mut s);
        let t = crate::anim_refresh::now();
        assert!(s.advance_kitty_animations(&drawn, t + 0.2).0);
        assert_eq!(shown(&mut s, 0, 0), BLUE);
    }

    #[test]
    fn delete_frames_lowercase_keeps_data_uppercase_frees() {
        let mut s = three_frames();
        let three = s.kitty.held;
        let no_third = answer("i=1;ENOENT:No source frame number 3 exists in image id: 1 ");
        assert_eq!(send(&mut s, "a=d,d=f,i=1,r=3", b""), "");
        assert_eq!(send(&mut s, "a=c,i=1,r=3,c=1", b""), no_third);
        assert!(s.kitty.held < three);
        send(&mut s, "a=d,d=f,i=1,r=2", b"");
        send(&mut s, "a=d,d=f,i=1", b"");
        assert!(s.kitty.images.contains_key(&1), "d=f leaves the root frame");
        assert_eq!(s.kitty.direct_placements.len(), 1);
        send(&mut s, "a=d,d=F,i=1", b"");
        assert!(!s.kitty.images.contains_key(&1));
        assert!(s.kitty.direct_placements.is_empty());
        assert_eq!(s.kitty.held, 0);
        // d=F with frames left deletes one frame; a still image is freed; by number too.
        let mut s = three_frames();
        send(&mut s, "a=d,d=F,i=1,r=1", b"");
        assert!(s.kitty.images.contains_key(&1));
        assert_eq!(shown(&mut s, 0, 0), BLUE, "the next frame took the root's place");
        send(&mut s, "a=t,I=4,f=32,s=1,v=1,q=2", &WHITE);
        let count = s.kitty.images.len();
        send(&mut s, "a=d,d=F,I=4", b"");
        assert_eq!(s.kitty.images.len(), count - 1);
    }

    #[test]
    fn feature_query_reports_animation_actions() {
        let one = |cmd: &str| -> String {
            let mut s = Screen::new(20, 6);
            send(&mut s, cmd, b"")
        };
        assert_eq!(
            one("a=q,i=1,e=f,t=f,o=z,f=32,s=10,v=20,S=30,O=40,N=1,x=3,y=4,c=9,r=10,z=-3,X=1,Y=8,w=5,h=6"),
            answer("i=1,e=f,t=f,o=z,f=32,s=10,v=20,S=30,O=40,x=3,y=4,c=9,r=10,z=-3,X=1,Y=8;OK")
        );
        assert_eq!(one("a=q,i=1,e=a,s=3,v=4,r=10,c=9,z=-3,x=1"), answer("i=1,e=a,s=3,v=4,r=10,c=9,z=-3;OK"));
        assert_eq!(one("a=q,i=1,e=a,s=4"), answer("i=1,e=a;OK"));
        assert_eq!(one("a=q,i=1,e=c,r=10,c=9,x=3,y=4,w=5,h=6,X=7,Y=8,C=1,z=1"), answer("i=1,e=c,r=10,c=9,x=3,y=4,w=5,h=6,X=7,Y=8,C=1;OK"));
        assert_eq!(one("a=q,i=81,e=f,r=1"), answer("i=81,e=f,r=1;OK"));
        assert_eq!(one("a=q,i=1,e=f,f=8"), answer("i=1,e=f;OK"));
        assert_eq!(one("a=q,i=1,e=f,t=s"), answer("i=1,e=f;OK"));
        assert_eq!(one("a=q,i=1,e=d,d=f"), answer("i=1,e=d,d=f;OK"));
        assert_eq!(one("a=q,i=1,e=d,d=F"), answer("i=1,e=d,d=F;OK"));
    }

    #[test]
    fn frames_count_against_the_store_budget() {
        let frame = 4 + crate::kitty_anim::FRAME_OVERHEAD;
        let root = 64 + crate::kitty_anim::FRAME_OVERHEAD;
        let mut s = white_image();
        s.kitty.budget = 64 + root + 10 * frame;
        for _ in 0..10 {
            assert_eq!(send(&mut s, "a=f,i=1,f=32,s=1,v=1,q=1", &BLUE), "");
        }
        assert_eq!(s.kitty.held, s.kitty.budget);
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=1,v=1,q=1", &BLUE), answer("i=1,r=12;ENOSPC:Cache size exceeded cannot add new frames"));
        // A frame still coming in chunks counts, and makes another image give way.
        let mut s = white_image();
        s.kitty.budget = 300;
        send(&mut s, "a=t,i=2,f=32,s=4,v=4,q=2", &fill(RED, 16));
        let held = s.kitty.held;
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=4,v=4,m=1", &[0u8; 32]), "");
        assert_eq!(s.kitty.held, held + 32);
        send(&mut s, "a=d,d=i,i=9", b"");
        assert_eq!(s.kitty.held, held, "an abandoned frame is let go");
        s.kitty.budget = 140;
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,m=1", &[0u8; 32]);
        assert!(!s.kitty.images.contains_key(&2) && s.kitty.held <= 140);
        // No room for the root frame's copy.
        let mut s = white_image();
        s.kitty.budget = 100;
        assert_eq!(send(&mut s, "a=f,i=1,r=1,f=32,s=1,v=1", &BLUE), answer("i=1,r=1;ENOSPC:Failed to cache data for image frame"));
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=1,v=1", &BLUE), answer("i=1,r=2;ENOSPC:Cache size exceeded cannot add new frames"));
        assert_eq!(send(&mut s, "a=c,i=1,r=1,c=1,x=1,w=1,h=1", b""), answer("i=1;ENOSPC:Failed to store image data in cache"));
        assert_eq!(s.kitty.held, 64);
    }

    #[test]
    fn frames_above_the_cap_get_enospc() {
        let mut s = white_image();
        for _ in 1..crate::kitty_anim::MAX_FRAMES {
            assert_eq!(send(&mut s, "a=f,i=1,f=32,s=1,v=1,q=1", &BLUE), "");
        }
        assert_eq!(
            send(&mut s, "a=f,i=1,f=32,s=1,v=1,q=1", &BLUE),
            answer(&format!("i=1,r={};ENOSPC:Cache size exceeded cannot add new frames", crate::kitty_anim::MAX_FRAMES + 1))
        );
        // A frame it already has can still be drawn on.
        assert_eq!(send(&mut s, "a=f,i=1,r=2,f=32,s=1,v=1", &RED), answer("i=1,r=2;OK"));
    }

    #[test]
    fn the_root_frame_is_what_is_saved() {
        let mut s = three_frames();
        send(&mut s, "a=a,i=1,c=2", b"");
        assert_eq!(shown(&mut s, 0, 0), BLUE);
        let first = |s: &Screen| {
            let saved = s.kitty.encode_store(0, true).unwrap();
            let k = Kitty::restore_store(saved, 0, (10, 20), &[0; 768], BUDGET);
            k.images[&1].2[..4].to_vec()
        };
        assert_eq!(first(&s), WHITE);
        send(&mut s, "a=c,i=1,r=3,c=1,q=2", b"");
        assert_eq!(first(&s), GREEN);
    }

    // Work limits (fix round 1).
    use crate::anim_refresh::HOLD_WORK;

    /// Image 1, `side` x `side`, shown, with `frames` whole frames in all.
    fn big(side: usize, frames: usize) -> Screen {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        // Compressed: one APC string holds at most a megabyte.
        let px = zlib(&vec![200u8; side * side * 4]);
        send(&mut s, &format!("a=T,i=1,f=32,o=z,s={side},v={side},q=2,C=1"), &px);
        for _ in 1..frames {
            send(&mut s, &format!("a=f,i=1,f=32,o=z,s={side},v={side},q=2"), &px);
        }
        s
    }

    fn apc(keys: &str) -> String {
        format!("\x1b_G{keys}\x1b\\")
    }

    /// Feeds `bytes` and then lets the screen go on until nothing is held: the replies, and the
    /// bytes each hold of the lock processed.
    fn feed_all(s: &mut Screen, bytes: &[u8]) -> (String, Vec<u64>) {
        let mut before = s.anim_meter.total;
        let mut reply = s.feed(bytes);
        let mut holds = vec![s.anim_meter.total - before];
        while s.work_held() {
            before = s.anim_meter.total;
            reply.extend(s.resume_work());
            holds.push(s.anim_meter.total - before);
            assert!(holds.len() < 100_000, "it must finish");
        }
        (String::from_utf8(reply).unwrap(), holds)
    }

    /// One command may pass the hold's budget by its own cost, never more.
    fn holds_bounded(holds: &[u64], one: usize) {
        let most = (HOLD_WORK + one) as u64;
        assert!(holds.iter().all(|&w| w <= most), "{holds:?} over {most}");
    }

    #[test]
    fn many_short_compositions_do_bounded_work_per_hold() {
        let mut s = big(1000, 2);
        let (reply, holds) = feed_all(&mut s, apc("a=c,i=1,r=2,c=1").repeat(100).as_bytes());
        assert_eq!(reply, answer("i=1;OK").repeat(100), "every command ran, in order");
        assert!(holds.len() > 20, "{}", holds.len());
        holds_bounded(&holds, 24 << 20);
    }

    #[test]
    fn output_after_a_held_command_waits_its_turn() {
        let mut s = big(1000, 2);
        let cell = |s: &Screen| s.term().grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(0)].c;
        s.feed(b"\x1b[H");
        let mut bytes = apc("a=c,i=1,r=2,c=1").repeat(10);
        bytes.push_str("\x1b[Hx");
        let mut reply = s.feed(bytes.as_bytes());
        assert!(s.work_held());
        assert_ne!(cell(&s), 'x');
        // More output while held goes behind what waits.
        reply.extend(s.feed(format!("\x1b[Hy{}", apc("a=c,i=1,r=9,c=1")).as_bytes()));
        assert_ne!(cell(&s), 'y');
        while s.work_held() {
            reply.extend(s.resume_work());
        }
        assert_eq!(cell(&s), 'y');
        let reply = String::from_utf8(reply).unwrap();
        assert_eq!(reply, answer("i=1;OK").repeat(10) + &answer("i=1;ENOENT:No source frame number 9 exists in image id: 1 "));
    }

    #[test]
    fn a_small_rectangle_costs_its_own_area() {
        let mut s = big(1000, 2);
        let (reply, holds) = feed_all(&mut s, apc("a=c,i=1,r=2,c=1,w=1,h=1").as_bytes());
        assert_eq!(reply, answer("i=1;OK"));
        assert!(holds[0] <= 64, "{holds:?}");
        let before = s.anim_meter.total;
        assert_eq!(send(&mut s, "a=f,i=1,r=2,f=32,s=1,v=1", &BLUE), answer("i=1,r=2;OK"));
        assert!(s.anim_meter.total - before <= 64);
        // A source drawn over a base is read by its rectangle alone too.
        send(&mut s, "a=f,i=1,c=1,f=32,s=1,v=1,q=2", &BLUE);
        let before = s.anim_meter.total;
        feed_all(&mut s, apc("a=c,i=1,r=3,c=1,w=1,h=1").as_bytes());
        assert!(s.anim_meter.total - before <= 64);
    }

    #[test]
    fn a_changed_picture_is_composed_once_when_it_is_drawn() {
        let mut s = three_frames();
        s.refresh_kitty_pictures();
        let key = s.kitty.image_entry(1).unwrap().3;
        let (_, holds) = feed_all(&mut s, (apc("a=a,i=1,c=2") + &apc("a=a,i=1,c=3")).repeat(500).as_bytes());
        assert_eq!(holds, vec![0], "choosing a frame processes no pixels");
        assert_eq!(s.kitty.image_entry(1).unwrap().3, key, "nothing composed before a draw");
        assert_eq!(shown(&mut s, 0, 0), GREEN);
        assert_eq!(s.kitty.image_entry(1).unwrap().3.1, key.1 + 1, "composed once");
    }

    #[test]
    fn deleting_a_base_of_many_frames_is_split_over_holds() {
        let mut s = big(1000, 1);
        for _ in 0..75 {
            send(&mut s, "a=f,i=1,c=1,f=32,s=1,v=1,q=2", &BLUE);
        }
        let (reply, holds) = feed_all(&mut s, (apc("a=d,d=f,i=1,r=1") + &apc("a=c,i=1,r=75,c=1")).as_bytes());
        assert_eq!(reply, answer("i=1;OK"));
        assert!(holds.len() > 5, "{}", holds.len());
        holds_bounded(&holds, 24 << 20);
        assert_eq!(shown(&mut s, 0, 0), BLUE);
        assert_eq!(send(&mut s, "a=c,i=1,r=76,c=1", b""), answer("i=1;ENOENT:No source frame number 76 exists in image id: 1 "));
    }

    #[test]
    fn a_spent_allowance_gets_the_no_room_replies() {
        let mut s = three_frames();
        s.anim_meter.allowance = 0;
        s.anim_meter.refill = 0.0;
        assert_eq!(send(&mut s, "a=c,i=1,r=2,c=1", b""), answer("i=1;ENOSPC:Failed to store image data in cache"));
        assert_eq!(send(&mut s, "a=f,i=1,r=2,f=32,s=1,v=1", &BLUE), answer("i=1,r=2;ENOSPC:Failed to cache data for image frame"));
        assert_eq!(send(&mut s, "a=f,i=1,f=32,s=1,v=1", &BLUE), answer("i=1,r=4;ENOSPC:Cache size exceeded cannot add new frames"));
        assert_eq!(send(&mut s, "a=d,d=f,i=1,r=2", b""), "");
        assert_eq!(send(&mut s, "a=c,i=1,r=3,c=1,q=2", b""), "");
        // Control costs nothing and goes on working.
        send(&mut s, "a=a,i=1,c=3", b"");
        assert_eq!(shown(&mut s, 0, 0), GREEN);
    }

    #[test]
    fn an_animation_built_by_composition_still_works() {
        let mut s = big(1000, 1);
        let mut bytes = String::new();
        for n in 2..=60 {
            bytes.push_str(&format!("\x1b_Ga=f,i=1,f=32,s=1,v=1,c=1;{}\x1b\\", b64(&BLUE)));
            bytes.push_str(&apc(&format!("a=c,i=1,r=1,c={n},w=999,h=999,x=1,y=1")));
        }
        let (reply, holds) = feed_all(&mut s, bytes.as_bytes());
        assert_eq!(reply.matches(";OK").count(), 118, "{}", &reply[..200]);
        holds_bounded(&holds, 32 << 20);
    }

    #[test]
    fn a_chunked_frame_in_progress_counts_against_the_frames() {
        let mut s = white_image();
        for _ in 0..8 {
            send(&mut s, "a=f,i=1,c=1,f=32,s=1,v=1,q=2", &BLUE);
        }
        send(&mut s, "a=t,i=2,f=32,s=4,v=4,q=2", &fill(RED, 16));
        s.kitty.budget = 1000;
        send(&mut s, "a=f,i=2,f=32,s=4,v=4,m=1", &[0u8; 48]);
        // Composing onto a frame drawn over another makes it whole, which takes room.
        for n in 2..=9 {
            send(&mut s, &format!("a=c,i=1,r=1,c={n},w=1,h=1,q=2"), b"");
            assert!(s.kitty.held <= s.kitty.budget, "{} over {}", s.kitty.held, s.kitty.budget);
        }
    }

    #[test]
    fn an_edited_frame_is_drawn() {
        let mut s = white_image();
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,z=-1,q=2", &fill(BLUE, 16));
        let ids = drawn(&mut s);
        // Loading: the animation goes from the root onto the gapless frame and waits there.
        send(&mut s, "a=a,i=1,r=1,z=10,s=2", b"");
        let t = crate::anim_refresh::now();
        assert!(!s.advance_kitty_animations(&ids, t + 1.0).0);
        send(&mut s, "a=f,i=1,r=1,f=32,s=4,v=4,q=2", &fill(GREEN, 16));
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,z=-1,q=2", &fill(RED, 16));
        s.refresh_kitty_pictures();
        send(&mut s, "a=a,i=1,s=3", b"");
        s.advance_kitty_animations(&ids, t + 2.0);
        assert_eq!(shown(&mut s, 0, 0), GREEN);
    }

    fn answer(body: &str) -> String {
        format!("\x1b_G{body}\x1b\\")
    }

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const RED: [u8; 4] = [255, 0, 0, 255];

    fn fill(color: [u8; 4], count: usize) -> Vec<u8> {
        color.repeat(count)
    }

    /// A screen with image 1, a 4x4 white square, placed at the top left.
    fn white_image() -> Screen {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        send(&mut s, "a=T,i=1,f=32,s=4,v=4,q=2,C=1", &fill(WHITE, 16));
        s
    }

    /// `white_image` with a blue frame 2 and a green frame 3, 40 ms each.
    fn three_frames() -> Screen {
        let mut s = white_image();
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,q=2", &fill(BLUE, 16));
        send(&mut s, "a=f,i=1,f=32,s=4,v=4,q=2", &fill(GREEN, 16));
        s
    }

    /// Image 1's pixel as it is drawn now.
    fn shown(s: &mut Screen, x: usize, y: usize) -> [u8; 4] {
        s.refresh_kitty_pictures();
        let at = (y * 4 + x) * 4;
        s.kitty.images[&1].2[at..at + 4].try_into().unwrap()
    }

    /// The animated images a frame of the screen draws.
    fn drawn(s: &mut Screen) -> Vec<u64> {
        let mut frame = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::draw_pane(&mut frame, s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        let mut out = Vec::new();
        crate::anim_refresh::drawn_in(&frame, &mut out);
        out
    }

    #[test]
    fn ten_thousand_px_is_allowed() {
        let mut s = Screen::new(20, 6);
        let raw_ok = vec![0u8; 10_000 * 4];
        assert_eq!(send(&mut s, "a=t,f=32,s=10000,v=1,i=1", &raw_ok), "\x1b_Gi=1;OK\x1b\\");
        let raw_bad = send(&mut s, "a=t,f=32,s=10001,v=1,i=2", &[0u8; 4]);
        assert!(raw_bad.starts_with("\x1b_Gi=2;EINVAL:"), "{raw_bad}");
        let make_png = |w: u32, h: u32| -> Vec<u8> {
            let img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 255]));
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        };
        assert_eq!(send(&mut s, "a=t,f=100,i=3", &make_png(10_000, 1)), "\x1b_Gi=3;OK\x1b\\");
        assert_eq!(
            send(&mut s, "a=t,f=100,i=4", &make_png(10_001, 1)),
            "\x1b_Gi=4;ENOMEM:PNG image is too large\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=t,f=100,i=5", &make_png(1, 10_001)),
            "\x1b_Gi=5;ENOMEM:PNG image is too large\x1b\\"
        );
    }

    #[test]
    fn name_over_2048_is_refused() {
        let over = format!("/{}", "a".repeat(2048)); // 2049 bytes
        let exact = format!("/{}", "a".repeat(2047)); // 2048 bytes
        assert_eq!(over.len(), 2049);
        assert_eq!(exact.len(), 2048);
        for (idx, medium) in ["f", "t", "s"].into_iter().enumerate() {
            let mut s = Screen::new(20, 6);
            let id = 3200 + idx;
            assert_eq!(
                send(&mut s, &format!("a=q,i={id},f=32,s=1,v=1,t={medium}"), over.as_bytes()),
                format!("\x1b_Gi={id};EINVAL:Filename too long\x1b\\"),
                "t={medium} over 2048"
            );
            let exact_reply = send(&mut s, &format!("a=q,i={id},f=32,s=1,v=1,t={medium}"), exact.as_bytes());
            let expected = if medium == "s" {
                format!("\x1b_Gi={id};EINVAL:Shared memory is not supported\x1b\\")
            } else {
                format!("\x1b_Gi={id};EBADF:Failed to read image file\x1b\\")
            };
            assert_eq!(exact_reply, expected, "t={medium} exact 2048");
        }
    }

    #[test]
    fn truncated_png_still_loads() {
        fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(12 + data.len());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            // Minimal CRC (not verified by our parser/png crate in basic chunk check, compute real CRC32 via flate2).
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
            out
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let compressed = zlib(&[0, 255, 0, 0, 255]);
        let mut cut_short_idat = Vec::new();
        cut_short_idat.extend_from_slice(&100u32.to_be_bytes());
        cut_short_idat.extend_from_slice(b"IDAT");
        cut_short_idat.extend_from_slice(&[0u8; 10]);

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        png.extend_from_slice(&png_chunk(b"IDAT", &compressed));
        png.extend_from_slice(&cut_short_idat);

        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=t,f=100,i=1", &png), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(send(&mut s, "a=p,i=1,c=1,r=1", b""), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(s.kitty.placements.len(), 1);

        // Cut short inside the IDAT chunk where the stream ends is still truncated.
        let half = compressed.len() / 2;
        let mut truncated = b"\x89PNG\r\n\x1a\n".to_vec();
        truncated.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        truncated.extend_from_slice(&png_chunk(b"IDAT", &compressed[..half]));
        let mut idat2 = png_chunk(b"IDAT", &compressed[half..]);
        idat2.truncate(idat2.len() - 2);
        truncated.extend_from_slice(&idat2);
        assert_eq!(
            send(&mut s, "a=t,f=100,i=2", &truncated),
            "\x1b_Gi=2;EBADPNG:PNG data is truncated: not enough bytes to satisfy read request\x1b\\"
        );

        // Stream ends before image pixels are complete (2x2 image with 1x1 compressed data).
        let mut ihdr2 = Vec::new();
        ihdr2.extend_from_slice(&2u32.to_be_bytes());
        ihdr2.extend_from_slice(&2u32.to_be_bytes());
        ihdr2.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut short_stream = b"\x89PNG\r\n\x1a\n".to_vec();
        short_stream.extend_from_slice(&png_chunk(b"IHDR", &ihdr2));
        short_stream.extend_from_slice(&png_chunk(b"IDAT", &compressed));
        short_stream.extend_from_slice(&cut_short_idat);
        assert_eq!(
            send(&mut s, "a=t,f=100,i=3", &short_stream),
            "\x1b_Gi=3;EBADPNG:Not enough image data\x1b\\"
        );
    }

    #[test]
    fn delete_spares_scrollback_and_abandons_pending_correctly() {
        let mut s = Screen::with_scrollback(20, 4, 20);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=1,c=1,r=1,q=2", &px), "");
        for _ in 0..8 {
            s.feed(b"\r\n");
        }
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,i=2,c=1,r=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=T,U=1,f=32,s=1,v=1,i=3,c=1,r=1,q=2", &px), "");
        // d=A deletes on-screen placement (i=2) and frees i=2, sparing scrollback (i=1) and virtual (i=3).
        send(&mut s, "a=d,d=A,q=2", b"");
        assert!(s.kitty.placements.iter().any(|p| p.0 == 1));
        assert!(!s.kitty.placements.iter().any(|p| p.0 == 2));
        assert!(s.kitty.images.contains_key(&1));
        assert!(!s.kitty.images.contains_key(&2));
        assert_eq!(s.kitty.virtual_placements.len(), 1);
        assert!(s.kitty.images.contains_key(&3));

        // Unknown delete letter (d=b) does not abandon pending upload; known delete (d=i) does.
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=9,m=1", &[1u8; 8]), "");
        assert!(s.kitty.pending.is_some());
        send(&mut s, "a=d,d=b", b"");
        assert!(s.kitty.pending.is_some(), "unknown delete letter keeps pending upload");
        send(&mut s, "a=d,d=i,i=55", b"");
        assert!(s.kitty.pending.is_none(), "known delete abandons pending upload");
        assert_eq!(send(&mut s, "m=0", &[1u8; 8]), "");
        assert!(!s.kitty.images.contains_key(&9));
    }

    #[test]
    fn idless_placement_id_ignored_and_unloaded_number_lookup() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8, 2, 3, 4];
        // Two id-less images with p=1 keep separate placements.
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,p=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=T,f=32,s=1,v=1,p=1,q=2", &px), "");
        assert_eq!(s.kitty.placements.len(), 2);
        // d=n,I=0,p=3 does not match id-less placement; d=n,I=0 removes newest id-less placement.
        send(&mut s, "a=d,d=n,I=0,p=3,q=2", b"");
        assert_eq!(s.kitty.placements.len(), 2);
        send(&mut s, "a=d,d=n,I=0,q=2", b"");
        assert_eq!(s.kitty.placements.len(), 1);

        // Unloaded image by failed retransmission is visible to I= lookups in put, animation, d=N.
        let r1 = send(&mut s, "a=t,f=32,s=1,v=1,I=7", &px);
        let id1: u32 = r1.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        let r2 = send(&mut s, "a=t,f=32,s=1,v=1,I=7", &px);
        let id2: u32 = r2.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        let _ = send(&mut s, &format!("a=t,f=100,i={id2},q=2"), b"not a png");
        assert_eq!(send(&mut s, "a=a,I=7", b""), "");
        assert_eq!(
            send(&mut s, "a=p,I=7", b""),
            format!("\x1b_Gi={id2},I=7;ENOENT:Put command refers to image with id: 0 that could not load its data\x1b\\")
        );
        send(&mut s, "a=d,d=N,I=7", b"");
        assert_eq!(send(&mut s, "a=p,I=7,c=1,r=1", b""), format!("\x1b_Gi={id1},I=7;OK\x1b\\"));

        // d=N with a non-matching p= must leave an unplaced image intact.
        let r3 = send(&mut s, "a=t,f=32,s=1,v=1,I=88", &px);
        let id3: u32 = r3.strip_prefix("\x1b_Gi=").unwrap().split(',').next().unwrap().parse().unwrap();
        send(&mut s, "a=d,d=N,I=88,p=99", b"");
        assert!(s.kitty.images.contains_key(&id3), "d=N,I=88,p=99 must leave unplaced image intact");
    }

    #[test]
    fn chunked_upload_and_frame_replies_match_kitty() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [1u8; 16]; // 2x2 RGBA
        // Middle chunk q=2 silences final reply.
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=1,m=1", &px[..4]), "");
        assert_eq!(send(&mut s, "m=1,q=2", &px[4..8]), "");
        assert_eq!(send(&mut s, "m=0", &px[8..]), "");
        assert!(s.kitty.images.contains_key(&1));

        // Direct raw pixels > size + 10 return EFBIG.
        assert_eq!(send(&mut s, "a=t,f=24,s=1,v=1,i=2", &[0u8; 14]), "\x1b_Gi=2;EFBIG:Too much data\x1b\\");
        assert_eq!(send(&mut s, "a=t,f=100,S=400000001,i=3", &[]), "\x1b_Gi=3;EINVAL:PNG data size too large\x1b\\");

        // Query finishing an upload stores/places first chunk's image and replies with query id only.
        assert_eq!(send(&mut s, "a=T,f=32,s=2,v=2,i=5,c=1,r=1,m=1", &px[..8]), "");
        assert_eq!(send(&mut s, "a=q,i=7", &px[8..]), "\x1b_Gi=7;OK\x1b\\");
        assert_eq!(s.kitty.placements.len(), 1);
        assert_eq!(s.kitty.placements[0].0, 5);

        // Query with m=1 interrupts upload -> next chunk gets EILSEQ with first chunk's keys.
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=8,m=1", &px[..4]), "");
        assert_eq!(send(&mut s, "a=q,i=9,m=1", &px[4..8]), "");
        assert_eq!(send(&mut s, "m=0", &px[8..]), "\x1b_Gi=8;EILSEQ:More payload loading refers to non-existent image\x1b\\");

        // Chunked frame errors at offending chunk, and deleted image between frame chunks.
        assert_eq!(
            send(&mut s, "a=f,i=5,s=0,v=2,m=1", &px[..4]),
            "\x1b_Gi=5,r=2;EINVAL:Zero width/height not allowed\x1b\\"
        );
        assert_eq!(send(&mut s, "a=f,i=5,f=32,s=2,v=2,m=1", &px[..8]), "");
        // Middle chunk exceeding frame capacity returns EFBIG immediately.
        assert_eq!(send(&mut s, "m=1", &[0u8; 20]), "\x1b_Gi=5,r=2;EFBIG:Too much data\x1b\\");

        // a=f,m=1 continuing an upload preserves q= and never mixes first chunk id with chunk I=.
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=10,m=1", &px[..4]), "");
        assert_eq!(send(&mut s, "a=f,q=2,m=1", &px[4..8]), "");
        assert_eq!(send(&mut s, "m=0", &px[8..]), "");
        assert!(s.kitty.images.contains_key(&10));
        assert_eq!(send(&mut s, "a=t,f=32,s=2,v=2,i=11,m=1", &px[..4]), "");
        assert_eq!(
            send(&mut s, "a=f,I=7,m=1", &[0u8; 30]),
            "\x1b_GI=7,r=2;EFBIG:Too much data\x1b\\"
        );

        // a=d abandons a pending chunked animation frame without a reply (bf904c0ff).
        assert_eq!(send(&mut s, "a=f,i=5,f=32,s=2,v=2,m=1", &px[..8]), "");
        send(&mut s, "a=d,d=i,i=5,p=4", b"");
        assert!(s.kitty.frame_load.is_none());
        assert_eq!(send(&mut s, "m=0", &px[8..]), "");

        // Image freed outside a=d between frame chunks (786be555c): implicit chunks stay in progress
        // with no reply; explicit a=f,i=5 gets ENOENT; explicit a=t ends the frame with EILSEQ.
        let mut s2 = Screen::new(20, 6);
        assert_eq!(send(&mut s2, "a=t,f=32,s=2,v=2,i=5,q=2", &px), "");
        assert_eq!(send(&mut s2, "a=f,i=5,f=32,s=2,v=2,m=1", &px[..8]), "");
        s2.kitty.free_image(5);
        assert!(!s2.kitty.images.contains_key(&5));
        assert_eq!(send(&mut s2, "m=1", &px[4..8]), "");
        assert_eq!(send(&mut s2, "m=0", &px[8..]), "");
        assert_eq!(
            send(&mut s2, "a=f,i=5,m=0", &px[8..]),
            "\x1b_Gi=5;ENOENT:Animation command refers to non-existent image with id: 5 and number: 0\x1b\\"
        );
        assert_eq!(
            send(&mut s2, "a=t,m=1", &px[8..]),
            "\x1b_Gi=5,r=2;EILSEQ:More payload loading refers to non-existent image\x1b\\"
        );
        assert!(s2.kitty.frame_load.is_none());
    }

    #[test]
    fn feature_query_e_key_answers() {
        let one = |cmd: &str| -> String {
            let mut s = Screen::new(20, 6);
            send(&mut s, cmd, b"")
        };
        assert_eq!(one("a=q,i=31,e=T,U=1,C=1"), "\x1b_Gi=31,e=T,C=1,U=1;OK\x1b\\");
        let all_keys = "t=f,o=z,f=100,s=10,v=20,S=30,O=40,N=1,p=2,x=3,y=4,w=5,h=6,X=7,Y=8,c=9,r=10,C=1,U=1,z=-3,P=11,Q=12,H=-2,V=5";
        assert_eq!(
            one(&format!("a=q,i=1,e=p,{all_keys}")),
            "\x1b_Gi=1,e=p,p=2,x=3,y=4,w=5,h=6,X=7,Y=8,c=9,r=10,C=1,U=1,z=-3,P=11,Q=12,H=-2,V=5;OK\x1b\\"
        );
        assert_eq!(
            one(&format!("a=q,i=1,e=T,{all_keys}")),
            "\x1b_Gi=1,e=T,t=f,o=z,f=100,s=10,v=20,S=30,O=40,p=2,x=3,y=4,w=5,h=6,X=7,Y=8,c=9,r=10,C=1,U=1,z=-3,P=11,Q=12,H=-2,V=5;OK\x1b\\"
        );
        assert_eq!(
            one(&format!("a=q,i=1,e=t,{all_keys}")),
            "\x1b_Gi=1,e=t,t=f,o=z,f=100,s=10,v=20,S=30,O=40;OK\x1b\\"
        );
        assert_eq!(one("a=q,i=1,e=q,t=d,f=24,s=10,v=20"), "\x1b_Gi=1,e=q,t=d,f=24,s=10,v=20;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=t,f=8"), "\x1b_Gi=1,e=t,f=8;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=T,f=16"), "\x1b_Gi=1,e=T,f=16;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=q,f=8"), "\x1b_Gi=1,e=q,f=8;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=f,f=8"), "\x1b_Gi=1,e=f;OK\x1b\\");
        assert_eq!(
            one("a=q,i=1,e=d,d=I,p=2,x=3,y=4,z=-5,w=5,h=6,c=9,r=10"),
            "\x1b_Gi=1,e=d,d=I,p=2,x=3,y=4,z=-5;OK\x1b\\"
        );
        for d in "aAiInNpPqQrRxXyYzZcCfF".chars() {
            assert_eq!(one(&format!("a=q,i=1,e=d,d={d}")), format!("\x1b_Gi=1,e=d,d={d};OK\x1b\\"));
        }
        assert_eq!(one("a=q,i=31,e=z,U=1"), "\x1b_Gi=31;OK\x1b\\");
        assert_eq!(one("a=q,i=31,e=Q"), "\x1b_Gi=31;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=T,C=2,U=2,N=2"), "\x1b_Gi=1,e=T;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=t,f=99"), "\x1b_Gi=1,e=t;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=t,f=0"), "\x1b_Gi=1,e=t;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=t,s=10001,v=10000"), "\x1b_Gi=1,e=t,v=10000;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=t,f=32"), "\x1b_Gi=1,e=t,f=32;OK\x1b\\");
        assert_eq!(one("a=q,i=1,e=t,t=d,o=z"), "\x1b_Gi=1,e=t,t=d,o=z;OK\x1b\\");
        // Shared memory (t=s) is not supported, so t=s is omitted.
        assert_eq!(one("a=q,i=1,e=q,t=s,f=24,s=10,v=20"), "\x1b_Gi=1,e=q,f=24,s=10,v=20;OK\x1b\\");
        assert_eq!(one("a=q,i=31,p=3,e=T,U=1"), "\x1b_Gi=31,e=T,p=3,U=1;OK\x1b\\");
        assert_eq!(one("a=q,i=31,p=7,e=t,f=24"), "\x1b_Gi=31,e=t,f=24;OK\x1b\\");
        // Missing id, both id and number, quiet levels, and e on transmission.
        assert_eq!(one("a=q,e=T,U=1"), "");
        assert_eq!(one("a=q,I=5,e=T,U=1"), "");
        let both = "\x1b_Gi=1,I=5;EINVAL:Must not specify both image id and image number\x1b\\";
        assert_eq!(one("a=q,i=1,I=5,e=T,U=1"), both);
        assert_eq!(one("a=q,i=1,I=5,e=T,U=1,q=1"), both);
        assert_eq!(one("a=q,i=1,I=5,e=T,U=1,q=2"), "");
        assert_eq!(one("a=q,i=31,e=T,U=1,q=1"), "");
        assert_eq!(one("a=q,i=31,e=T,U=1,q=2"), "");
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,i=50,e=T,U=1,f=24,s=1,v=1", &[1, 2, 3]), "\x1b_Gi=50;OK\x1b\\");
        // Payload and m=1 are ignored, and uploads/frames in progress stay untouched.
        let mut u = Screen::new(20, 6);
        u.set_cell_px(10, 20);
        assert_eq!(send(&mut u, "a=q,i=31,e=t,f=24,s=1,v=1", &[1, 2, 3]), "\x1b_Gi=31,e=t,f=24,s=1,v=1;OK\x1b\\");
        assert_eq!(send(&mut u, "a=q,i=31,e=t,m=1,f=24", b""), "\x1b_Gi=31,e=t,f=24;OK\x1b\\");
        assert!(u.kitty.images.is_empty());
        let px = [1u8; 12];
        assert_eq!(send(&mut u, "a=t,i=40,f=24,s=2,v=2,m=1", &px[..6]), "");
        assert_eq!(send(&mut u, "a=q,e=T,U=1", b""), "");
        assert_eq!(send(&mut u, "a=q,i=41,e=T,U=1,m=1", b"xyz"), "\x1b_Gi=41,e=T,U=1;OK\x1b\\");
        assert_eq!(send(&mut u, "m=0", &px[6..]), "\x1b_Gi=40;OK\x1b\\");
        assert_eq!(send(&mut u, "a=p,i=40,q=0,c=1,r=1", b""), "\x1b_Gi=40;OK\x1b\\");
        assert_eq!(send(&mut u, "a=f,i=40,f=32,s=1,v=1,m=1", &[1, 2]), "");
        assert_eq!(send(&mut u, "a=q,i=81,e=f,r=1", b""), "\x1b_Gi=81,e=f,r=1;OK\x1b\\");
        assert_eq!(send(&mut u, "a=f,m=0", &[3, 4]), "\x1b_Gi=40,r=2;OK\x1b\\");
    }

    #[test]
    fn f8_indexed_decodes_with_palette() {
        use crate::palette::{Palette, rgb};
        let mut s = Screen::new(40, 10);
        s.set_cell_px(10, 20);
        let mut pal = Palette::default();
        pal.ansi[1] = rgb(101, 0, 50);
        pal.bg = rgb(1, 2, 3);
        pal.fg = rgb(200, 201, 202);
        pal.selection = rgb(4, 5, 6);
        pal.selected_text = Some(rgb(7, 8, 9));
        pal.cursor = rgb(10, 11, 12);
        pal.cursor_text = rgb(13, 14, 15);
        pal.link = rgb(16, 17, 18);
        s.set_palette(pal);
        s.feed(b"\x1b]4;2;rgb:12/34/56\x07\x1b]4;200;rgb:ab/cd/ef\x07\x1b]4;255;rgb:ff/00/ff\x07");

        let indices = [1u8, 2, 200, 248, 249, 250, 251, 252, 253, 254, 255];
        let reply = send(&mut s, "a=T,i=9,f=8,s=11,v=1,C=1", &indices);
        assert_eq!(reply, "\x1b_Gi=9;OK\x1b\\");
        let expected: Vec<u8> = [
            [101, 0, 50, 255],
            [0x12, 0x34, 0x56, 255],
            [0xab, 0xcd, 0xef, 255],
            [1, 2, 3, 255],
            [200, 201, 202, 255],
            [4, 5, 6, 255],
            [7, 8, 9, 255],
            [10, 11, 12, 255],
            [13, 14, 15, 255],
            [16, 17, 18, 255],
            [200, 201, 202, 255],
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(&*s.kitty.images.get(&9).unwrap().2, &expected);
        let draw_once = |sc: &Screen| {
            let mut f = crate::scene::Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 400.0, h: 200.0 };
            let look = crate::cursor_look::CursorLook::shown(false);
            crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
            f.images_over.into_iter().next().unwrap()
        };
        let q_before = draw_once(&s);
        let uid_before = q_before.key.0;
        assert_eq!(&*q_before.pixels, &expected);

        // OSC 4 recolors existing indexed image and bumps texture uid.
        s.feed(b"\x1b]4;2;rgb:99/88/77\x07");
        let q_after = draw_once(&s);
        assert_eq!(&q_after.pixels[4..8], &[0x99, 0x88, 0x77, 255]);
        assert_ne!(q_after.key.0, uid_before);
    }

    #[test]
    fn f16_indexed_decodes() {
        use crate::palette::{Palette, rgb};
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let mut pal = Palette::default();
        pal.ansi[5] = rgb(5, 250, 7);
        pal.ansi[6] = rgb(6, 249, 7);
        pal.bg = rgb(248, 7, 7);
        pal.fg = rgb(255, 0, 7);
        s.set_palette(pal);

        assert_eq!(s.feed(b"\x1b_Ga=T,i=62,f=16,s=2,v=2,C=1,m=1;BQA=\x1b\\"), b"");
        let r2 = String::from_utf8(s.feed(format!("\x1b_Gm=0;{}\x1b\\", b64(&[6, 128, 255, 255, 248, 1])).as_bytes())).unwrap();
        assert_eq!(r2, "\x1b_Gi=62;OK\x1b\\");
        let expected: Vec<u8> = [
            5, 250, 7, 0,
            6, 249, 7, 128,
            255, 0, 7, 255,
            248, 7, 7, 1,
        ]
        .to_vec();
        assert_eq!(&*s.kitty.images.get(&62).unwrap().2, &expected);
        // Animation on an indexed image gets kitty's exact error text.
        assert_eq!(
            send(&mut s, "a=f,i=62,f=24,s=1,v=1", &[1, 2, 3]),
            "\x1b_Gi=62;EINVAL:Animation is not supported for indexed color images\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=c,i=62,r=1,c=1", b""),
            "\x1b_Gi=62;EINVAL:Composition is not supported for indexed color images\x1b\\"
        );
    }

    #[test]
    fn kitty_query_flood_answers_each_once() {
        let mut s = Screen::new(20, 6);
        let mut batch = Vec::new();
        for k in 1..=10_000u32 {
            batch.extend_from_slice(format!("\x1b_Ga=q,i={k},e=T,U=1\x1b\\").as_bytes());
        }
        let out = String::from_utf8(s.feed(&batch)).unwrap();
        let count = out.matches("\x1b_Gi=").count();
        assert_eq!(count, 10_000);
        assert!(out.starts_with("\x1b_Gi=1,e=T,U=1;OK\x1b\\"));
        assert!(out.ends_with("\x1b_Gi=10000,e=T,U=1;OK\x1b\\"));
        assert!(s.replies.is_empty(), "replies buffer drained after feed");
        assert!(s.kitty.images.is_empty());
        assert!(s.kitty.meta.is_empty());
        assert!(s.kitty.pending.is_none());
    }

    /// A session save compresses an image once: the next save reuses its bytes, and an image
    /// with new pixels (a new uid) is compressed again.
    #[test]
    fn a_save_reuses_the_compressed_pixels_of_an_unchanged_image() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=T,i=1,f=32,s=2,v=1", &[1, 2, 3, 255, 4, 5, 6, 255]), "\x1b_Gi=1;OK\x1b\\");
        let first = s.kitty.encode_store(0, true).expect("saved");
        let uid = s.kitty.image_entry(1).unwrap().3.0;
        assert_eq!(s.kitty.saved_zlib.0.lock().unwrap().keys().copied().collect::<Vec<_>>(), vec![uid]);
        // A cached entry is what the next save writes, so a planted one shows it was not compressed again.
        s.kitty.saved_zlib.0.lock().unwrap().insert(uid, Zlib::from(&b"cached"[..]));
        assert_eq!(s.kitty.encode_store(0, true).unwrap().images[0].pixels_zlib[..], b"cached"[..]);
        // New data under the id: a new uid, compressed afresh, and the old entry is gone.
        assert_eq!(send(&mut s, "a=T,i=1,f=32,s=2,v=1", &[1, 2, 3, 255, 4, 5, 6, 255]), "\x1b_Gi=1;OK\x1b\\");
        let again = s.kitty.encode_store(0, true).unwrap();
        assert_eq!(again.images[0].pixels_zlib, first.images[0].pixels_zlib);
        assert!(!s.kitty.saved_zlib.0.lock().unwrap().contains_key(&uid));
    }

    /// The save cache shares its bytes with the save (no copy of each image per save) and keeps
    /// no more than its cap between saves; an image past the cap is still saved.
    #[test]
    fn the_save_cache_is_shared_and_capped() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        for i in 1..=3u32 {
            let px: Vec<u8> = (0..64u32).flat_map(|n| [(n * 7 + i) as u8, (n * 13) as u8, (n * 31 + i) as u8, 255]).collect();
            assert_eq!(send(&mut s, &format!("a=T,i={i},f=32,s=8,v=8"), &px), format!("\x1b_Gi={i};OK\x1b\\"));
        }
        let saved = s.kitty.encode_store(0, true).expect("saved");
        let cache = s.kitty.saved_zlib.0.lock().unwrap().clone();
        assert_eq!(cache.len(), 3);
        for img in &saved.images {
            let uid = s.kitty.meta[&img.id].uid;
            assert!(std::sync::Arc::ptr_eq(&cache[&uid], &img.pixels_zlib), "image {}: the save holds the cached bytes, not a copy", img.id);
        }
        let one = saved.images[0].pixels_zlib.len();
        s.kitty.save_cache_cap = one;
        s.kitty.saved_zlib.0.lock().unwrap().clear();
        let capped = s.kitty.encode_store(0, true).expect("saved");
        assert_eq!(capped.images.len(), 3, "every image is saved");
        let kept: usize = s.kitty.saved_zlib.0.lock().unwrap().values().map(|z| z.len()).sum();
        assert!(kept <= one, "cached {kept} bytes past the cap {one}");
        // Over the cap the first image stays cached, save after save.
        let first_uid = s.kitty.meta[&saved.images[0].id].uid;
        for _ in 0..5 {
            s.kitty.encode_store(0, true).expect("saved");
            assert_eq!(s.kitty.saved_zlib.0.lock().unwrap().keys().copied().collect::<Vec<_>>(), vec![first_uid]);
        }
    }

    /// A program can put one tiny image again and again without moving the cursor. The store
    /// stays at its caps, the bottom row is not rescanned on every put, and a frame stays small.
    #[test]
    fn kitty_put_flood_stays_bounded() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        assert_eq!(send(&mut s, "a=t,i=1,f=32,s=1,v=1", &[1, 2, 3, 255]), "\x1b_Gi=1;OK\x1b\\");
        let mut batch = Vec::new();
        for _ in 0..100_000 {
            batch.extend_from_slice(b"\x1b_Ga=p,i=1,C=1,q=2\x1b\\");
        }
        BOTTOM_SCANS.with(|c| c.set(0));
        s.feed(&batch);
        let held = s.kitty.direct_placements.len();
        assert!(held <= MAX_PLACEMENTS_PER_IMAGE && held > 0, "held {held}");
        assert_eq!(s.kitty.placements.len(), held);
        assert_eq!(s.kitty.store_pair.len(), held);
        assert_eq!(s.kitty.placed.get(&1).copied(), Some(held as u32));
        let scanned = BOTTOM_SCANS.with(|c| c.get());
        assert!(scanned < 100_000 * 16, "rescanned {scanned} placements for 100k puts");
        let mut f = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::pane_with(&mut f, &s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(f.images_over.len() <= MAX_PLACEMENTS_PER_IMAGE);
        // The newest put is always kept.
        assert_eq!(s.kitty.direct_placements.last().map(|p| p.ref_id), s.kitty.store_pair.keys().max().copied());
    }

    /// Many images with many placement ids each: no image passes its cap, and the screen stays at its own.
    #[test]
    fn kitty_put_flood_of_many_images_stays_at_the_screen_cap() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let mut batch = Vec::new();
        for img in 1..=8u32 {
            assert_eq!(send(&mut s, &format!("a=t,i={img},f=32,s=1,v=1"), &[1, 2, 3, 255]), format!("\x1b_Gi={img};OK\x1b\\"));
        }
        for p in 1..=2_000u32 {
            for img in 1..=8u32 {
                batch.extend_from_slice(format!("\x1b_Ga=p,i={img},p={p},C=1,q=2\x1b\\").as_bytes());
            }
        }
        s.feed(&batch);
        assert!(s.kitty.direct_placements.len() <= MAX_DIRECT_PLACEMENTS);
        for img in 1..=8u32 {
            assert!(s.kitty.placed.get(&img).copied().unwrap_or(0) as usize <= MAX_PLACEMENTS_PER_IMAGE);
        }
        // Oldest first: the last round of puts is all still there.
        for img in 1..=8u32 {
            assert!(s.kitty.by_pair.contains_key(&(img, 2_000, Some(false))), "image {img} lost its newest placement");
        }
        let mut virt = Vec::new();
        for p in 1..=(MAX_DIRECT_PLACEMENTS as u32 + 500) {
            virt.extend_from_slice(format!("\x1b_Ga=p,i=1,U=1,p={p},c=1,r=1,q=2\x1b\\").as_bytes());
        }
        s.feed(&virt);
        assert!(s.kitty.virtual_placements.len() <= MAX_DIRECT_PLACEMENTS);
    }

    #[test]
    fn indexed_recolors_virtual_cropped_and_osc_colors() {
        use crate::palette::{Palette, rgb};
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let mut pal = Palette::default();
        pal.bg = rgb(10, 20, 30);
        pal.fg = rgb(40, 50, 60);
        pal.cursor = rgb(70, 80, 90);
        pal.cursor_text = rgb(100, 110, 120);
        pal.selected_text = None;
        pal.smart_cursor = true;
        s.set_palette(pal.clone());

        // 2x1 f=8 image: pixel 0 is index 251 (selected_text -> bg), pixel 1 is index 252 (smart_cursor -> fg).
        assert_eq!(send(&mut s, "a=t,i=10,f=8,s=2,v=1", &[251, 252]), "\x1b_Gi=10;OK\x1b\\");
        // Direct cropped placement (x=1, w=1, h=1) and virtual U=1 placement.
        assert_eq!(send(&mut s, "a=p,i=10,p=1,x=1,y=0,w=1,h=1,c=1,r=1", b""), "\x1b_Gi=10,p=1;OK\x1b\\");
        assert_eq!(send(&mut s, "a=p,i=10,U=1,p=2,c=1,r=1", b""), "\x1b_Gi=10,p=2;OK\x1b\\");
        let draw_crop = |sc: &Screen| {
            let mut f = crate::scene::Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
            let look = crate::cursor_look::CursorLook::shown(false);
            crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
            f.images_over.into_iter().next().unwrap()
        };
        let q0 = draw_crop(&s);
        assert_eq!(q0.uv, [0.5, 0.0, 1.0, 1.0]);
        assert_eq!(&q0.pixels[4..8], &[40, 50, 60, 255]);
        let crop_uid = q0.key.0;
        let virt_uid = s.kitty.image_entry(10).unwrap().3;

        // OSC 10 changes default fg -> smart_cursor 252 and cropped placement recolor, uid bumps.
        s.feed(b"\x1b]10;#112233\x07");
        let q1 = draw_crop(&s);
        assert_eq!(&q1.pixels[4..8], &[0x11, 0x22, 0x33, 255]);
        assert_ne!(q1.key.0, crop_uid);
        assert_ne!(s.kitty.image_entry(10).unwrap().3, virt_uid);
        assert_eq!(&s.kitty.image_entry(10).unwrap().2[..4], &[10, 20, 30, 255]);

        // OSC 11 changes default bg -> index 251 (selected_text=None) and 253 (smart_cursor) follow bg.
        s.feed(b"\x1b]11;#445566\x07");
        assert_eq!(&s.kitty.image_entry(10).unwrap().2[..4], &[0x44, 0x55, 0x66, 255]);

        // OSC 110 resets fg back to profile palette fg.
        s.feed(b"\x1b]110\x07");
        let q2 = draw_crop(&s);
        assert_eq!(&q2.pixels[4..8], &[40, 50, 60, 255]);

        // Turning smart_cursor off and setting selected_text uses cursor & selected_text colors.
        pal.smart_cursor = false;
        pal.selected_text = Some(rgb(1, 2, 3));
        s.set_palette(pal);
        assert_eq!(&s.kitty.image_entry(10).unwrap().2[..8], &[1, 2, 3, 255, 70, 80, 90, 255]);

        // Replacing indexed image with RGBA removes it from indexed tracking.
        assert_eq!(send(&mut s, "a=t,i=10,f=32,s=1,v=1", &[9, 8, 7, 255]), "\x1b_Gi=10;OK\x1b\\");
        assert!(!s.kitty.indexed.contains_key(&10));
    }

    /// An indexed image holds its index bytes too, and they count against the budget, as in
    /// iTerm2's store (`KittyImageController` image size: the bitmap plus the index bytes).
    #[test]
    fn an_indexed_image_counts_its_index_bytes() {
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,i=9,f=8,s=2,v=1,q=2", &[1, 2]), "");
        assert_eq!(s.kitty.held, 2 * 4 + 2, "the bitmap and the index bytes");
        assert_eq!(send(&mut s, "a=t,i=10,f=16,s=2,v=1,q=2", &[1, 255, 2, 255]), "");
        assert_eq!(s.kitty.held, 10 + 2 * 4 + 4);
        send(&mut s, "a=d,d=I,i=9,q=2", b"");
        assert_eq!(s.kitty.held, 12, "freeing gives both back");
    }

    #[test]
    fn indexed_errors_compression_and_animation_match_kitty() {
        let mut s = Screen::new(20, 6);
        // Validation errors for f=8 and f=16.
        assert_eq!(send(&mut s, "a=q,i=1,f=8,s=2,v=2", &[0, 1, 2]), "\x1b_Gi=1;ENODATA:Insufficient image data: 3 < 4\x1b\\");
        assert_eq!(send(&mut s, "a=q,i=1,f=16,s=2,v=2", &[0; 7]), "\x1b_Gi=1;ENODATA:Insufficient image data: 7 < 8\x1b\\");
        assert_eq!(send(&mut s, "a=q,i=1,f=8,s=2,v=2", &[0; 8]), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(send(&mut s, "a=q,i=1,f=8,v=2", &[0; 4]), "\x1b_Gi=1;EINVAL:Zero width/height not allowed\x1b\\");
        assert_eq!(
            send(&mut s, "a=q,i=1,f=8,s=10001,v=1", &[0; 4]),
            "\x1b_Gi=1;EINVAL:Image too large, width or height greater than 10000\x1b\\"
        );
        // Compressed o=z for f=8 and f=16.
        assert_eq!(send(&mut s, "a=q,i=1,f=8,o=z,s=2,v=2", &zlib(&[0, 1, 2, 3])), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(send(&mut s, "a=q,i=1,f=16,o=z,s=2,v=1", &zlib(&[0, 1, 2, 3])), "\x1b_Gi=1;OK\x1b\\");
        assert_eq!(
            send(&mut s, "a=q,i=1,f=8,o=z,s=2,v=2", &zlib(&[0, 1, 2])),
            "\x1b_Gi=1;EINVAL:Image data size post inflation does not match expected size\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=q,i=1,f=8,o=z,s=2,v=2", &zlib(&[0, 1, 2, 3, 4])),
            "\x1b_Gi=1;EINVAL:Failed to inflate image data with error: Z_BUF_ERROR\x1b\\"
        );
        assert!(!s.kitty.images.contains_key(&1));

        // Animation on indexed image (by i= or I=) or with f=8/16 on an RGB image.
        assert_eq!(send(&mut s, "a=t,i=71,f=24,s=1,v=1,q=2", &[1, 2, 3]), "");
        assert_eq!(send(&mut s, "a=t,I=9,f=8,s=2,v=1,q=2", &[1, 2]), "");
        assert_eq!(
            send(&mut s, "a=f,I=9,f=24,s=1,v=1", &[1, 2, 3]),
            "\x1b_GI=9;EINVAL:Animation is not supported for indexed color images\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=f,i=71,f=8,s=1,v=1", &[1]),
            "\x1b_Gi=71;EINVAL:Animation is not supported for indexed color images\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=f,i=71,f=16,r=1,s=1,v=1", &[1, 2]),
            "\x1b_Gi=71,r=1;EINVAL:Animation is not supported for indexed color images\x1b\\"
        );
        assert_eq!(
            send(&mut s, "a=c,I=9,r=1,c=1", b""),
            "\x1b_GI=9;EINVAL:Composition is not supported for indexed color images\x1b\\"
        );
        // Chunked frame on indexed image replies on chunk 1 and does not leave a frame load.
        assert_eq!(
            send(&mut s, "a=f,I=9,f=24,s=1,v=1,m=1", &[1]),
            "\x1b_GI=9;EINVAL:Animation is not supported for indexed color images\x1b\\"
        );
        assert!(s.kitty.frame_load.is_none());
        // The frame was refused at its first chunk and nothing is in progress, so this chunk
        // starts a new transmission; it names no image, so it gets no reply.
        assert_eq!(send(&mut s, "m=0", &[2, 3]), "");

        // Invalid e= key is dropped silently.
        assert_eq!(send(&mut s, "a=q,i=71,e=1", b""), "");
    }

    #[test]
    fn cursor_moves_after_image_unless_c1() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = vec![0xffu8; 30 * 40 * 4]; // 3x2 cells at 10x20
        assert_eq!(send(&mut s, "a=t,f=32,s=30,v=40,i=1,q=2", &px), "");

        // Moves right by 3 cols and down by 1 row (rows - 1).
        s.feed(b"\x1b[1;1H");
        assert_eq!(send(&mut s, "a=p,i=1,q=2", b""), "");
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (1, 3), "3x2 image from (0,0) leaves cursor at (1,3)");

        // C=1 leaves the cursor untouched.
        s.feed(b"\x1b[2;5H");
        assert_eq!(send(&mut s, "a=p,i=1,C=1,q=2", b""), "");
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (1, 4), "C=1 must not move cursor");

        // Wrapping at the right edge (col 17 + 3 == 20 >= 20 -> wraps to col 0, next row).
        s.feed(b"\x1b[3;18H");
        assert_eq!(send(&mut s, "a=p,i=1,q=2", b""), "");
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (4, 0), "exact right edge wraps to col 0 next row");

        // Relative placement (P=) and virtual placement (U=1) never move the cursor.
        s.feed(b"\x1b[1;1H");
        assert_eq!(send(&mut s, "a=p,i=1,p=9,C=1,q=2", b""), "");
        s.feed(b"\x1b[4;6H");
        assert_eq!(send(&mut s, "a=p,i=1,P=1,Q=9,H=1,q=2", b""), "");
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (3, 5), "relative placement must not move cursor");
        assert_eq!(send(&mut s, "a=p,i=1,p=8,U=1,q=2", b""), "");
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (3, 5), "virtual placement must not move cursor");

        // Put on the last row scrolls by 1 and leaves cursor on last row at col 3.
        s.feed(b"\x1b[6;1H");
        assert_eq!(send(&mut s, "a=p,i=1,q=2", b""), "");
        let c = s.term().grid().cursor.point;
        assert_eq!((c.line.0, c.column.0), (5, 3), "bottom-row put scrolls and ends at (5,3)");
    }

    #[test]
    fn replacing_direct_and_virtual_parent_keeps_relative_children() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = vec![0xffu8; 10 * 20 * 4];
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=2,q=2", &px), "");
        // Direct parent (1,1) at (0,0) with relative child (2,1) at H=2,V=1.
        assert_eq!(send(&mut s, "a=p,i=1,p=1,C=1,q=2", b""), "");
        assert_eq!(send(&mut s, "a=p,i=2,p=1,P=1,Q=1,H=2,V=1,q=2", b""), "");
        // Replace direct parent (1,1) at (1,3).
        s.feed(b"\x1b[2;4H");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,C=1,q=2", b""), "");
        s.prune_tags();
        let draw_over = |sc: &Screen| {
            let mut f = crate::scene::Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
            let look = crate::cursor_look::CursorLook::shown(false);
            crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
            f.images_over
        };
        let quads = draw_over(&s);
        assert_eq!(quads.len(), 2, "relative child must stay alive after direct parent replacement + prune_tags");
        assert_eq!(quads[1].rect, crate::layout::Rect { x: 50.0, y: 40.0, w: 10.0, h: 20.0 });

        // Virtual parent (1,2) with relative child (2,2) at H=1,V=1, then replace virtual parent (1,2).
        assert_eq!(send(&mut s, "a=p,i=1,p=2,U=1,c=1,r=1,q=2", b""), "");
        assert_eq!(send(&mut s, "a=p,i=2,p=2,P=1,Q=2,H=1,V=1,q=2", b""), "");
        s.feed("\x1b[1;1H\x1b[38;2;0;0;1m\u{10EEEE}\x1b[38:2::0:0:2m\x1b[0m".as_bytes());
        assert_eq!(send(&mut s, "a=p,i=1,p=2,U=1,c=1,r=1,q=2", b""), "");
        s.prune_tags();
        // Also place pure placeholder with underline color 2 on (0,0).
        s.feed("\x1b[1;1H\x1b[38;2;0;0;1;58;2;0;0;2m\u{10EEEE}\x1b[0m".as_bytes());
        let quads2 = draw_over(&s);
        assert!(quads2.iter().any(|q| q.rect == crate::layout::Rect { x: 10.0, y: 20.0, w: 10.0, h: 20.0 }), "relative child must follow replaced virtual parent");
    }

    #[test]
    fn primary_and_alt_screen_direct_placements_stay_isolated() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px_main = [10u8, 20, 30, 255].repeat(10 * 20);
        let px_alt = [40u8, 50, 60, 255].repeat(10 * 20);
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=1,q=2", &px_main), "");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,C=1,q=2", b""), "");

        let draw_over = |sc: &Screen| {
            let mut f = crate::scene::Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
            let look = crate::cursor_look::CursorLook::shown(false);
            crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
            f.images_over
        };
        assert_eq!(draw_over(&s).len(), 1);

        // Entering alt screen hides primary placement and shields it from alt-screen deletes.
        s.feed(b"\x1b[?1049h");
        assert!(draw_over(&s).is_empty(), "primary placement must not render on alt screen");
        send(&mut s, "a=d,d=a,q=2", b"");
        send(&mut s, "a=d,d=i,i=1,q=2", b"");
        send(&mut s, "a=d,d=z,z=0,q=2", b"");
        assert_eq!(s.kitty.direct_placements.len(), 1, "alt-screen deletes must not touch primary placement");

        // Alt placement transmits and draws only on alt screen, and clears on ED2 and alt-screen exit.
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=2,q=2", &px_alt), "");
        assert_eq!(send(&mut s, "a=p,i=2,p=1,C=1,q=2", b""), "");
        let alt_q = draw_over(&s);
        assert_eq!(alt_q.len(), 1);
        assert_eq!(alt_q[0].pixels[0], 40);
        s.feed(b"\x1b[2J");
        assert!(draw_over(&s).is_empty(), "ED2 on alt screen must drop alt-screen placements");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,p=1,C=1,q=2", &px_alt), "");
        assert_eq!(draw_over(&s).len(), 1);

        s.feed(b"\x1b[?1049l");
        let main_q = draw_over(&s);
        assert_eq!(main_q.len(), 1, "leaving alt screen drops alt placement and restores primary placement");
        assert_eq!(main_q[0].pixels[0], 10);
        assert_eq!(s.kitty.direct_placements.len(), 1);
    }

    #[test]
    fn covered_cells_single_axis_with_offsets_and_zero_crop() {
        let base = DirectPlacement {
            ref_id: 1,
            image_id: 1,
            placement_id: 0,
            image_seq: 1,
            z_index: 0,
            pixel_offset: (6, 8),
            clamped_at_put: true,
            source_rect: (0, 0, 20, 20),
            columns: None,
            rows: Some(1),
            covered_cols: 0,
            covered_rows: 0,
            cursor_at_put: (0, 0),
            origin: PlacementOrigin::Absolute { abs_line: 0, col: 0 },
            rows_clipped_at_region_top: 0,
            visible_rows: None,
            alt_screen: false,
            alt_epoch: 0,
            in_primary_history: false,
        };
        let cell = (10.0, 20.0);
        // r=1, oy=8 -> h = 20 - 8 = 12 -> w = 12 -> ox + w = 6 + 12 = 18 -> ceil(18/10) = 2 cols.
        assert_eq!(base.drawn_pixel_size(cell), (12.0, 12.0));
        assert_eq!(base.covered_cells(cell), (2, 1));

        // c=1, ox=6 -> w = 10 - 6 = 4 -> h = 4 -> oy + h = 8 + 4 = 12 -> ceil(12/20) = 1 row.
        let mut col_only = base.clone();
        col_only.columns = Some(1);
        col_only.rows = None;
        assert_eq!(col_only.drawn_pixel_size(cell), (4.0, 4.0));
        assert_eq!(col_only.covered_cells(cell), (1, 1));

        // Zero-sized crop with nonzero offsets returns (0, 0) when dimensions are omitted.
        let mut zero_crop = base;
        zero_crop.rows = None;
        zero_crop.source_rect = (30, 0, 0, 20);
        assert_eq!(zero_crop.covered_cells(cell), (0, 0));
    }

    #[test]
    fn top_anchored_decstbm_pins_below_region_and_clips_straddling() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px_below = [77u8, 0, 0, 255].repeat(10 * 20);
        let px_tall = [88u8, 0, 0, 255].repeat(10 * 60);
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=1,q=2", &px_below), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=60,i=2,q=2", &px_tall), "");

        // Put i=1 on row 5 (1-based line 5 -> y=80) below DECSTBM 1;4.
        s.feed(b"\x1b[5;1H");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,C=1,q=2", b""), "");
        s.feed(b"\x1b[1;4r\x1b[3;1H");
        assert_eq!(send(&mut s, "a=p,i=2,p=2,q=2", b""), "");

        let mut f = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::pane_with(&mut f, &s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        let below_quad = f.images_over.iter().find(|q| q.pixels[0] == 77).expect("below-region placement");
        assert_eq!(below_quad.rect.y, 80.0, "placement below top-anchored DECSTBM must stay pinned");

        // With scrollback_with_region off, a straddling placement starting in 1;4 (row 4 -> abs 3..=5)
        // scrolls up by 1 to abs 2..=4 and clips at region bottom (abs 3) -> visible_rows = Some(0..2).
        let mut s2 = Screen::new(20, 6);
        s2.set_cell_px(10, 20);
        s2.term_mut().set_scrollback_with_region(false);
        assert_eq!(send(&mut s2, "a=t,f=32,s=10,v=60,i=2,q=2", &px_tall), "");
        s2.feed(b"\x1b[1;4r\x1b[4;1H");
        assert_eq!(send(&mut s2, "a=p,i=2,p=1,C=1,q=2", b""), "");
        s2.feed(b"\x1b[3;1H");
        assert_eq!(send(&mut s2, "a=p,i=2,p=2,q=2", b""), "");
        let p1 = s2.kitty.direct_placements.iter().find(|p| p.placement_id == 1).unwrap();
        assert_eq!(p1.visible_rows, Some(0..2), "straddling placement starting in region must scroll and clip at region bottom");
    }

    fn draw_pane_rects(sc: &Screen, cols: usize, rows: usize) -> Vec<crate::scene::ImageQuad> {
        let mut f = crate::scene::Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: cols as f32 * 10.0, h: rows as f32 * 20.0 };
        let look = crate::cursor_look::CursorLook::shown(false);
        crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        f.images_over
    }

    #[test]
    fn alt_screen_has_its_own_kitty_store() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px_main = [10u8, 20, 30, 255].repeat(10 * 20);
        let px_alt = [40u8, 50, 60, 255].repeat(10 * 20);
        let px_hist = [70u8, 80, 90, 255].repeat(10 * 20);
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,C=1,q=2", &px_main), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=7,q=2", &px_main), "");
        assert_eq!(draw_pane_rects(&s, 20, 6).len(), 1);

        // Entering alt screen gives its own image id namespace and store.
        s.feed(b"\x1b[?1049h");
        assert!(draw_pane_rects(&s, 20, 6).is_empty());
        // Image id=7 transmitted on primary does not exist on alternate.
        assert!(send(&mut s, "a=p,i=7,C=1", b"").contains("ENOENT"));
        // Same id=1 on alt screen does not overwrite primary's id=1.
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,C=1,q=2", &px_alt), "");
        let alt_q = draw_pane_rects(&s, 20, 6);
        assert_eq!(alt_q.len(), 1);
        assert_eq!(alt_q[0].pixels[0], 40);
        // Uppercase delete all on alt screen frees alt images without touching primary.
        send(&mut s, "a=d,d=A,q=2", b"");
        assert!(send(&mut s, "a=p,i=1,C=1", b"").contains("ENOENT"));

        // Alt scrollback placement survives leaving alt screen and renders when scrolled back.
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,C=1,q=2", &px_hist), "");
        s.feed(b"\x1b[6;1H\r\n\r\n\r\n\r\n\r\n\r\n");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=3,C=1,q=2", &px_alt), "");
        s.feed(b"\x1b[?1049l");

        let main_q = draw_pane_rects(&s, 20, 6);
        assert_eq!(main_q.len(), 1);
        assert_eq!(main_q[0].pixels[0], 10, "primary image must keep its original pixels");
        assert_eq!(send(&mut s, "a=p,i=7,C=1", b""), "\x1b_Gi=7;OK\x1b\\", "primary unplaced image must survive");
        assert!(send(&mut s, "a=p,i=2,C=1", b"").contains("ENOENT"), "alt image id stays on alt screen");

        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(6));
        let hist_q = draw_pane_rects(&s, 20, 6);
        assert!(hist_q.iter().any(|q| q.pixels[0] == 70), "alt scrollback placement must render in shared scrollback");
        assert!(!hist_q.iter().any(|q| q.pixels[0] == 40), "hidden alt on-screen placement must not render");
    }

    /// A scroll down earlier in the same batch moves the image's rows, and ED 2 still pushes
    /// through the image's bottom row, no further. A scrollback clear is held apart from the rest
    /// of its batch (`PreventEscapeSequenceFromClearingHistory`), so the bottom is read again.
    #[test]
    fn ed2_after_a_scroll_down_or_a_clear_in_the_same_batch_keeps_to_the_image() {
        let px_two = [15u8, 25, 35, 255].repeat(10 * 40);
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.feed(b"\x1b[2;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[1;1H\x1b[2T\x1b[2J");
        assert_eq!(s.term().grid().history_size(), 5, "the image moved to rows 3 and 4");
        let mut s = Screen::new(20, 6);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        s.set_cell_px(10, 20);
        // Three rows of history over a blank screen (ED 0 erases without pushing).
        s.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\nh\r\ni\x1b[H\x1b[J\x1b[2;1H");
        assert_eq!(s.term().grid().history_size(), 3);
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[3J\x1b[1;1H\x1b[2J");
        assert_eq!(s.term().grid().history_size(), 3, "ED 2 pushes rows 0 to 2 only");
    }

    #[test]
    fn ed2_clears_visible_kitty_images() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px_two = [15u8, 25, 35, 255].repeat(10 * 40);
        let px_tall = [55u8, 65, 75, 255].repeat(10 * 160);
        // Image on rows 2..=3 (0-based) with no text on the screen, plus unplaced i=2.
        s.feed(b"\x1b[3;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px_two), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=40,i=2,q=2", &px_two), "");
        s.feed(b"\x1b[1;1H\x1b[2J");
        assert!(draw_pane_rects(&s, 20, 6).is_empty(), "visible screen must be clear after ED 2");
        assert_eq!(s.term().grid().history_size(), 4, "ED 2 pushes through image bottom row");
        assert!(send(&mut s, "a=p,i=2,C=1", b"").contains("ENOENT"), "unplaced image freed by ED 2");

        // Scrolling back reveals the image that moved into history with its text.
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(4));
        let hist_q = draw_pane_rects(&s, 20, 6);
        assert_eq!(hist_q.len(), 1);
        assert_eq!(hist_q[0].rect.y, 40.0);
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Bottom);

        // Placement reaching past the bottom of the screen cannot fit in history whole and is deleted.
        s.feed(b"\x1b[5;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=160,i=4,C=1,q=2", &px_tall), "");
        s.feed(b"\x1b[2J");
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(6));
        assert!(!draw_pane_rects(&s, 20, 6).iter().any(|q| q.pixels[0] == 55));

        // Alternate screen ED 2 deletes placements before scrolling (even with alt_scrollback=true).
        s.feed(b"\x1b[?1049h\x1b[3;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=3,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[2J");
        assert!(draw_pane_rects(&s, 20, 6).is_empty());
        assert!(send(&mut s, "a=p,i=3,C=1", b"").contains("ENOENT"));
    }

    #[test]
    fn ed3_clips_scrollback_images() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        let px_two = [11u8, 22, 33, 255].repeat(10 * 40);
        let px_four = [44u8, 55, 66, 255].repeat(10 * 80);

        // i=1 wholly in scrollback, i=2 on screen row 2.
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[6;1H\r\n\r\n\r\n\r\n\r\n\r\n");
        s.feed(b"\x1b[3;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=2,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[3J");
        assert!(!s.kitty.direct_placements.iter().any(|p| p.image_id == 1), "scrollback-only placement must be removed");
        let on_screen = draw_pane_rects(&s, 20, 6);
        assert_eq!(on_screen.len(), 1);
        assert_eq!(on_screen[0].rect.y, 40.0, "on-screen placement must stay at row 2");

        // Now place a 4-row image straddling scrollback (top 2 rows) and screen (bottom 2 rows).
        send(&mut s, "a=d,d=A,q=2", b"");
        s.feed(b"\x1b[3;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=80,i=3,C=1,q=2", &px_four), "");
        s.feed(b"\x1b[6;1H\r\n\r\n\r\n\r\n");
        s.feed(b"\x1b[3J");
        let clipped = draw_pane_rects(&s, 20, 6);
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped[0].rect, crate::layout::Rect { x: 0.0, y: 0.0, w: 10.0, h: 40.0 });
        assert!((clipped[0].uv[1] - 0.5).abs() < 1e-4 && (clipped[0].uv[3] - 1.0).abs() < 1e-4, "uv={:?}", clipped[0].uv);

        // Scrolling down further must not bring back the erased scrollback rows.
        s.feed(b"\x1b[6;1H\r\n\r\n");
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(2));
        let scrolled_back = draw_pane_rects(&s, 20, 6);
        assert_eq!(scrolled_back.len(), 1);
        assert_eq!(scrolled_back[0].rect.h, 40.0, "clipped scrollback rows must stay gone");
    }

    #[test]
    fn ris_clears_all_kitty_images() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px = [12u8, 34, 56, 255].repeat(10 * 20);
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,C=1,q=2", &px), "");
        s.feed(b"\x1b[6;1H\r\n\r\n");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,C=1,q=2", &px), "");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=4,U=1,c=1,r=1,q=2", &px), "");
        s.feed(b"\x1b[?1049h");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=3,C=1,q=2", &px), "");

        s.feed(b"\x1bc");
        assert!(!s.alt_screen());
        assert!(draw_pane_rects(&s, 20, 6).is_empty());
        assert!(s.kitty.images.is_empty());
        assert!(s.kitty.direct_placements.is_empty());
        assert!(s.kitty.virtual_placements.is_empty());
        for id in [1, 2, 3, 4] {
            assert!(send(&mut s, &format!("a=p,i={id},C=1"), b"").contains("ENOENT"), "id={id} must be freed by RIS");
        }
    }

    #[test]
    fn scroll_moves_placements() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px_one = [1u8, 2, 3, 255].repeat(10 * 20);
        let px_three = [4u8, 5, 6, 255].repeat(10 * 60);

        // SD and RI at top move placements down; IL and DL do not.
        s.feed(b"\x1b[2;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,C=1,q=2", &px_one), "");
        s.feed(b"\x1b[2T");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 60.0, "SD 2 moves row 1 -> row 3");
        s.feed(b"\x1b[1;1H\x1bM");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 80.0, "RI at top moves row 3 -> row 4");
        s.feed(b"\x1b[1;1H\x1b[L");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 80.0, "IL must not move placement");
        s.feed(b"\x1b[1;1H\x1b[M");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 80.0, "DL must not move placement");

        // Scroll region clips a placement scrolling across its top margin.
        send(&mut s, "a=d,d=A,q=2", b"");
        s.feed(b"\x1b[2;5r\x1b[2;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=60,i=2,C=1,q=2", &px_three), "");
        s.feed(b"\x1b[5;1H\n");
        let clipped = draw_pane_rects(&s, 20, 6);
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped[0].rect, crate::layout::Rect { x: 0.0, y: 20.0, w: 10.0, h: 40.0 });

        // Left/right margins leave placements in place.
        s.feed(b"\x1b[r\x1b[?69h\x1b[2;10s\x1b[1S");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 20.0, "DECLRMM scroll must not move placement");
    }

    #[test]
    fn fold_hides_and_unfold_shows_images() {
        let mut s = Screen::new(20, 8);
        s.set_cell_px(10, 20);
        let px_two = [10u8, 20, 30, 255].repeat(10 * 40);
        let px_idless = [90u8, 80, 70, 255].repeat(10 * 20);
        s.feed(b"r0\r\nr1\r\nr2\r\nr3\r\nr4\r\nr5\r\nr6\r\nr7");
        s.feed(b"\x1b[3;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px_two), "");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,C=1,q=2", &px_idless), "");
        s.feed(b"\x1b[6;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=2,C=1,q=2", &px_two), "");
        assert_eq!(draw_pane_rects(&s, 20, 8).len(), 3);

        // Fold rows 1..=3 (hides i=1 and idless image; below-fold rows stay pinned on Termurion's Grid::splice).
        let fid = s.fold(1, 3).expect("fold");
        // Transmitting a new image while folded must not free the held idless image.
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=20,i=9,q=2", &px_idless), "");
        let folded_q = draw_pane_rects(&s, 20, 8);
        assert_eq!(folded_q.len(), 1, "only below-fold image should remain visible");
        assert_eq!(folded_q[0].rect.y, 100.0, "below-fold image stays pinned on its row");

        assert!(s.unfold(fid));
        let unfolded_q = draw_pane_rects(&s, 20, 8);
        assert_eq!(unfolded_q.len(), 3, "unfolding restores held images");
        assert!(unfolded_q.iter().any(|q| q.pixels[0] == 90 && (q.rect.y - 40.0).abs() < 1e-3));
        assert!(unfolded_q.iter().any(|q| q.pixels[0] == 10 && (q.rect.y - 100.0).abs() < 1e-3));
    }

    #[test]
    fn width_change_keeps_placement() {
        let mut s = Screen::new(40, 10);
        s.set_cell_px(10, 20);
        let px = [21u8, 22, 23, 255].repeat(10 * 40);
        // Long 30-char lines fit on 1 row at 40 cols, wrap to 2 rows at 20 cols.
        for i in 0..8 {
            let line = format!("history {i}");
            let dots = ".".repeat(30 - line.len());
            s.feed(format!("{line}{dots}\r\n").as_bytes());
        }
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px), "");
        for i in 0..12 {
            let line = format!("middle {i}");
            let dots = ".".repeat(30 - line.len());
            s.feed(format!("{line}{dots}\r\n").as_bytes());
        }
        s.feed(b"\x1b[6;7H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=2,C=1,q=2", &px), "");
        let before = draw_pane_rects(&s, 40, 10);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].rect, crate::layout::Rect { x: 60.0, y: 100.0, w: 10.0, h: 40.0 });
        let base_before = s.abs_base();

        s.resize(20, 10);
        assert!(s.abs_base() > base_before, "rewrapping must push abs_base down");
        let narrower = draw_pane_rects(&s, 20, 10);
        assert_eq!(narrower.len(), 1);
        assert_eq!(narrower[0].rect, before[0].rect, "on-screen placement keeps its screen row after width shrink");

        s.resize(40, 10);
        let wider = draw_pane_rects(&s, 40, 10);
        assert_eq!(wider.len(), 1);
        assert_eq!(wider[0].rect, before[0].rect, "on-screen placement keeps its screen row after width grow");
    }

    #[test]
    fn image_survives_cursor_up_after_prompt() {
        let mut s = Screen::new(20, 10);
        s.set_cell_px(10, 20);
        let px_two = [31u8, 32, 33, 255].repeat(10 * 40);
        let px_four = [41u8, 42, 43, 255].repeat(10 * 80);

        // Part A: showing an image as a command's first output prevents cursor-up from saving the screen.
        s.feed(b"old1\r\nold2\r\n\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07");
        s.feed(b"\x1b[6;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=1,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[1;1H");
        assert_eq!(s.term().grid().history_size(), 0, "image counts as output so screen is not saved");
        assert_eq!(draw_pane_rects(&s, 20, 10)[0].rect.y, 100.0);

        // Part B: earlier command's image moves whole into scrollback (and oversized image placement is
        // deleted while keeping its image id) when the next command moves cursor above output before printing.
        s.feed(b"\x1b[3;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,i=2,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[9;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=80,i=3,C=1,q=2", &px_four), "");
        s.feed(b"\x1b[8;1H\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07cmd2\x1b]133;C\x07");
        assert_eq!(send(&mut s, "a=t,f=32,s=10,v=40,i=4,q=2", &px_two), "");
        s.feed(b"\x1b[1;1H");

        // Screen was saved into scrollback; i=3 placement reaching past bottom was deleted, i=3 & i=4 kept.
        assert!(draw_pane_rects(&s, 20, 10).is_empty());
        assert_eq!(send(&mut s, "a=p,i=3,C=1", b""), "\x1b_Gi=3;OK\x1b\\");
        assert_eq!(send(&mut s, "a=p,i=4,C=1", b""), "\x1b_Gi=4;OK\x1b\\");
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(10));
        let hist_q = draw_pane_rects(&s, 20, 10);
        assert!(hist_q.iter().any(|q| q.pixels[0] == 31), "i=1 and i=2 moved whole into scrollback");
        assert!(!hist_q.iter().any(|q| q.pixels[0] == 41), "oversized i=3 placement deleted on save");
    }

    #[test]
    fn alt_screen_scroll_without_alt_scrollback_does_not_double_scroll() {
        let mut s = Screen::with_look(
            20,
            6,
            crate::palette::Palette::default(),
            crate::screen::Look { alt_scrollback: false, ..crate::screen::Look::default() },
        );
        s.set_cell_px(10, 20);
        let px_one = [11u8, 22, 33, 255].repeat(10 * 20);
        s.feed(b"\x1b[?1049h\x1b[4;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,C=1,q=2", &px_one), "");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 60.0);

        // Full-screen SU by 1 line must move row 3 -> row 2 (y=40), never double-scroll to row 1.
        s.feed(b"\x1b[1S");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 40.0);

        // Top-anchored partial scroll region keeps a placement below it (row 5 -> y=100) pinned.
        send(&mut s, "a=d,d=A,q=2", b"");
        s.feed(b"\x1b[6;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,C=1,q=2", &px_one), "");
        s.feed(b"\x1b[1;4r\x1b[1S");
        assert_eq!(draw_pane_rects(&s, 20, 6)[0].rect.y, 100.0);
    }

    #[test]
    fn height_only_and_combined_resize_keep_placements() {
        let mut s = Screen::new(40, 10);
        s.set_cell_px(10, 20);
        let px = [21u8, 22, 23, 255].repeat(10 * 20);
        for i in 0..8 {
            let line = format!("hist {i}");
            let dots = ".".repeat(30 - line.len());
            s.feed(format!("{line}{dots}\r\n").as_bytes());
        }
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,C=1,q=2", &px), "");
        s.feed(b"\r\nafter1\r\nafter2");
        let abs_before = match s.kitty.direct_placements[0].origin {
            PlacementOrigin::Absolute { abs_line, .. } => abs_line,
            _ => panic!("expected absolute"),
        };

        // Height-only shrink and grow keep every placement's abs_line invariant.
        s.resize(40, 6);
        let abs_shrunk = match s.kitty.direct_placements[0].origin {
            PlacementOrigin::Absolute { abs_line, .. } => abs_line,
            _ => panic!("expected absolute"),
        };
        assert_eq!(abs_shrunk, abs_before, "vertical shrink must not shift placement abs_line");
        s.resize(40, 12);
        let abs_grown = match s.kitty.direct_placements[0].origin {
            PlacementOrigin::Absolute { abs_line, .. } => abs_line,
            _ => panic!("expected absolute"),
        };
        assert_eq!(abs_grown, abs_before, "vertical grow must not shift placement abs_line");
        assert_eq!(draw_pane_rects(&s, 40, 12).len(), 1);

        // Combined width + height resize keeps the on-screen placement aligned to its screen row.
        s.feed(b"\x1b[10;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,C=1,q=2", &px), "");
        s.resize(20, 7);
        assert_eq!(draw_pane_rects(&s, 20, 7).len(), 2);
    }

    #[test]
    fn remap_parent_updates_children_in_fold_and_sd_drops_bottom() {
        let mut s = Screen::new(20, 8);
        s.set_cell_px(10, 20);
        let px_p = [15u8, 25, 35, 255].repeat(10 * 20);
        let px_c = [45u8, 55, 65, 255].repeat(10 * 20);
        let px_two = [75u8, 85, 95, 255].repeat(10 * 40);
        s.feed(b"r0\r\nr1\r\nr2\r\nr3\r\nr4\r\nr5\r\nr6\r\nr7");
        s.feed(b"\x1b[1;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,p=1,C=1,q=2", &px_p), "");
        // Child placed with V=3 so its resolved row falls inside fold 2..=4.
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,p=1,P=1,Q=1,H=1,V=3,q=2", &px_c), "");
        let fid = s.fold(2, 4).expect("fold");
        // Replace parent at row 1 (line 0-based 1) while child is held inside the fold.
        s.feed(b"\x1b[2;1H");
        assert_eq!(send(&mut s, "a=p,i=1,p=1,C=1,q=2", b""), "");
        assert!(s.unfold(fid));
        let q = draw_pane_rects(&s, 20, 8);
        // After unfold, 2 pad rows entered history (abs_base=2), so parent at abs 1 puts child (V=3) at abs 4 (row 2, y=40).
        assert!(q.iter().any(|r| r.pixels[0] == 45 && (r.rect.x - 10.0).abs() < 1e-3 && (r.rect.y - 40.0).abs() < 1e-3), "{q:?}");

        // Downward scroll (SD) clips partial overhang at bottom and drops placements pushed off bottom.
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        s.feed(b"\x1b[3J");
        send(&mut s, "a=d,d=I,i=1,q=2", b"");
        send(&mut s, "a=d,d=I,i=2,q=2", b"");
        s.feed(b"\x1b[6;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=40,C=1,q=2", &px_two), "");
        s.feed(b"\x1b[2T");
        let after_sd = draw_pane_rects(&s, 20, 8);
        assert_eq!(after_sd.len(), 1);
        assert_eq!(after_sd[0].rect, crate::layout::Rect { x: 0.0, y: 140.0, w: 10.0, h: 20.0 });
        s.feed(b"\x1b[1T");
        assert!(draw_pane_rects(&s, 20, 8).is_empty());
        assert!(s.kitty.direct_placements.is_empty());
        assert!(s.kitty.images.is_empty(), "idless image pushed off bottom by SD must be freed");
    }

    #[test]
    fn relative_placement_lifecycle_uses_parent_bounds() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        let px = [81u8, 82, 83, 255].repeat(10 * 20);
        s.feed(b"row0\r\n");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=1,p=1,C=1,q=2", &px), "");
        // Scroll parent into history, then place child while cursor sits on screen row 5 (cursor_at_put != parent).
        s.feed(b"\x1b[6;1H\r\n\r\n\r\n\r\n\r\n\r\n");
        s.feed(b"\x1b[6;1H");
        assert_eq!(send(&mut s, "a=T,f=32,s=10,v=20,i=2,p=1,P=1,Q=1,H=1,V=0,q=2", &px), "");

        // ED 2 clears only on-screen placements; parent and child in scrollback must survive.
        s.feed(b"\x1b[2J");
        assert_eq!(s.kitty.direct_placements.len(), 2, "history child must survive ED 2 even if cursor_at_put was on screen");

        // ED 3 removes scrollback placements, taking both history parent and history child.
        s.feed(b"\x1b[3J");
        assert!(s.kitty.direct_placements.is_empty());
    }
}
