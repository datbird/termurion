//! Kitty animation frames and their checks, as iTerm2's KittyAnimation.swift (kitty's graphics.c).
//! Every key and pixel here comes from program output.

use std::borrow::Cow;

/// The gap, in milliseconds, of a new frame whose `z` key is absent or 0.
pub const DEFAULT_GAP_MS: u32 = 40;
/// A frame drawn over a longer chain of base frames than this is not composed.
pub const MAX_CHAIN: usize = 32;
/// What a frame counts for besides its pixels.
pub const FRAME_OVERHEAD: usize = std::mem::size_of::<Frame>();
/// Most frames of one image: its root and 10,000 more. Upstream sets no number, so millions of
/// 1x1 frames would fit the budget. Pixel work is bounded apart from this (`work`, and a deletion
/// is split over holds); the cap bounds what is not counted there: the scans, the moves and the
/// chain lookups over the frames, a few milliseconds at this count.
pub const MAX_FRAMES: usize = 10_001;

/// The most an image may be on a side, as `kitty.rs` allows.
const MAX_SIDE: u32 = 10_000;
/// Clock readings past this (seconds) are ignored, so that adding a gap still moves time on.
const MAX_TIME: f64 = 1e12;

const NO_ROOM_NEW: &str = "ENOSPC:Cache size exceeded cannot add new frames";
const NO_ROOM_EDIT: &str = "ENOSPC:Failed to cache data for image frame";
const NO_ROOM_COMPOSE: &str = "ENOSPC:Failed to store image data in cache";

/// One frame: a rectangle of RGBA pixels drawn over a color or over another frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: u32,
    pub pixels: Vec<u8>,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// Milliseconds shown. 0 is a gapless frame, skipped when running.
    pub gap: u32,
    /// The id of the frame underneath, or 0 for the background color.
    pub base: u32,
    /// 0xRRGGBBAA.
    pub bg: u32,
    pub blends: bool,
    pub opaque: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Stopped,
    /// Running, but waits at the last frame for more.
    Loading,
    Running,
}

/// The frames of one image and where its animation is. Frame number n is `frames[n - 1]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    width: u32,
    height: u32,
    frames: Vec<Frame>,
    current: usize,
    state: State,
    max_loops: u32,
    loop_no: u32,
    shown_at: f64,
    bytes: usize,
    last_id: u32,
    /// The sum of the gaps. Nothing runs while it is 0.
    duration: u64,
    /// Pixel bytes commands processed since `take_work`, blended ones weighted.
    work: usize,
}

/// The `a=f` keys: `x`, `y`, `z`, `c`, `r`, `Y`, `X`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameKeys {
    pub x: u32,
    pub y: u32,
    pub gap: i64,
    pub base_frame: u32,
    pub frame: u32,
    pub bg: u32,
    pub blend: u32,
}

/// The `a=c` keys: `r`, `c`, `X`, `Y`, `w`, `h`, `x`, `y`, `C`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ComposeKeys {
    pub src_frame: u32,
    pub dst_frame: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub w: u32,
    pub h: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub blend: u32,
}

/// The `a=a` keys: `s`, `v`, `c`, `r`, `z`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ControlKeys {
    pub state: Option<u32>,
    pub loops: Option<u32>,
    pub current: Option<u32>,
    pub gap_frame: Option<u32>,
    pub gap: Option<i64>,
}

/// Which pixels a command may have changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub root_changed: bool,
    pub current_changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteResult {
    /// Nothing to delete. `d=F` frees the image then.
    OnlyRootFrame,
    /// The frames drawn over it could not be kept, so nothing changed.
    Refused,
    /// The work limit was reached: ask again to go on. Nothing shows differently yet.
    More,
    Deleted(Change),
}

/// A whole image as one frame shows it.
pub struct Canvas<'a> {
    pub pixels: Cow<'a, [u8]>,
    pub opaque: bool,
}

impl Frame {
    /// What the frame counts against the budget.
    fn cost(&self) -> usize {
        self.pixels.len() + FRAME_OVERHEAD
    }
}

impl Animation {
    /// An animation of an image's own pixels, frame 1. None when the size is zero or too large,
    /// the pixels are short, or the frame does not fit in `byte_limit`. The caller must tell
    /// "no pixels" from "no room" itself.
    pub fn new(pixels: Vec<u8>, w: u32, h: u32, opaque: bool, byte_limit: usize) -> Option<Animation> {
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
            return None;
        }
        let needed = rgba_len(w, h)?;
        if pixels.len() < needed || needed.checked_add(FRAME_OVERHEAD)? > byte_limit {
            return None;
        }
        let pixels = trimmed(pixels, needed, opaque);
        let root = Frame { id: 1, pixels, x: 0, y: 0, w, h, gap: 0, base: 0, bg: 0, blends: false, opaque };
        Some(Animation {
            width: w,
            height: h,
            bytes: root.cost(),
            frames: vec![root],
            current: 0,
            state: State::Stopped,
            max_loops: 0,
            loop_no: 0,
            shown_at: 0.0,
            last_id: 1,
            duration: 0,
            work: 0,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// The index of the current frame.
    pub fn current(&self) -> usize {
        self.current
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The pixel bytes processed since the last call.
    pub fn take_work(&mut self) -> usize {
        std::mem::take(&mut self.work)
    }

    /// The frame an `a=f` with `r` goes to: `r` if it exists, else a new one after the last.
    pub fn resolved_frame_number(&self, r: u32) -> u32 {
        let new = u32::try_from(self.frames.len()).unwrap_or(u32::MAX).saturating_add(1);
        if r == 0 || r > new { new } else { r }
    }

    /// Adds a frame, or draws onto an existing one. `byte_limit` is the most all this
    /// animation's frames may hold, those already held included (upstream's frameByteLimit).
    /// It counts stored bytes only, not temporary canvases or allocator overhead.
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        &mut self,
        pixels: Vec<u8>,
        w: u32,
        h: u32,
        opaque: bool,
        keys: &FrameKeys,
        byte_limit: usize,
        now: f64,
    ) -> Result<Change, String> {
        if w == 0 || h == 0 {
            return Err("EINVAL:Zero width/height not allowed".into());
        }
        if w > self.width {
            return Err(format!("EINVAL:Frame width {w} larger than image width: {}", self.width));
        }
        if h > self.height {
            return Err(format!("EINVAL:Frame height {h} larger than image height: {}", self.height));
        }
        let needed = rgba_len(w, h).ok_or(NO_ROOM_NEW)?;
        if pixels.len() < needed {
            return Err(format!("ENODATA:Insufficient image data {} < {needed}", pixels.len()));
        }
        let number = self.resolved_frame_number(keys.frame);
        let new = number as usize > self.frames.len();
        if new && (self.frames.len() >= MAX_FRAMES || !self.fits(needed + FRAME_OVERHEAD, 0, byte_limit)) {
            return Err(NO_ROOM_NEW.into());
        }
        let frame = Frame {
            id: 0,
            pixels: trimmed(pixels, needed, opaque),
            x: keys.x,
            y: keys.y,
            w,
            h,
            gap: match keys.gap {
                0 => DEFAULT_GAP_MS,
                z => clamp_gap(z),
            },
            base: 0,
            bg: keys.bg,
            blends: keys.blend != 1 && !opaque,
            opaque,
        };
        if new {
            self.add(frame, number, keys.base_frame, byte_limit)?;
            return Ok(Change::default());
        }
        let index = number as usize - 1;
        if self.chain(index).is_none() {
            return Err(format!("EINVAL:No data associated with frame number: {number}"));
        }
        if !self.fits(self.whole(), self.frames[index].cost(), byte_limit) {
            return Err(NO_ROOM_EDIT.into());
        }
        self.ensure_whole(index).ok_or(NO_ROOM_EDIT)?;
        if keys.gap != 0 {
            self.set_gap(index, frame.gap);
        }
        let (width, height) = (self.width, self.height);
        let under = &mut self.frames[index];
        let region = Rect { x: 0, y: 0, w: width, h: height };
        self.work += draw_region(&mut under.pixels, under.opaque, &frame, width, height, region);
        if index == self.current && valid_time(now) {
            self.shown_at = now;
        }
        Ok(self.touched(index))
    }

    fn add(&mut self, mut frame: Frame, number: u32, base_number: u32, byte_limit: usize) -> Result<(), String> {
        let mut under = None;
        if base_number != 0 {
            let base = self
                .index_of_number(base_number)
                .ok_or_else(|| format!("EINVAL:No frame with number: {base_number} found"))?;
            if self.frames[base].base != 0 && self.chain_too_long(base) {
                // As kitty, a frame that would take a long chain to draw is made whole now.
                let unreadable = || format!("EINVAL:Failed to get data from frame referenced by frame: {number}");
                self.chain(base).ok_or_else(unreadable)?;
                if !self.fits(self.whole(), 0, byte_limit) {
                    return Err(NO_ROOM_NEW.into());
                }
                self.work += self.canvas_cost(base).ok_or_else(unreadable)? + frame.pixels.len() * weight(frame.blends);
                let (pixels, opaque) = self.drawn_over(base, &frame).ok_or_else(unreadable)?;
                frame = Frame { pixels, opaque, x: 0, y: 0, w: self.width, h: self.height, ..frame };
            } else {
                under = Some(base);
            }
        }
        if self.last_id == u32::MAX {
            self.renumber();
        }
        self.last_id += 1;
        frame.id = self.last_id;
        if let Some(base) = under {
            frame.base = self.frames[base].id;
        }
        self.bytes += frame.cost();
        self.duration += u64::from(frame.gap);
        self.frames.push(frame);
        Ok(())
    }

    /// Numbers the frames 1 to n in order, so that an id is never used twice.
    fn renumber(&mut self) {
        let bases: Vec<u32> = self
            .frames
            .iter()
            .map(|f| self.index_of_id(f.base).map_or(0, |i| i as u32 + 1))
            .collect();
        for (i, (frame, base)) in self.frames.iter_mut().zip(bases).enumerate() {
            frame.id = i as u32 + 1;
            frame.base = base;
        }
        self.last_id = self.frames.len() as u32;
    }

    /// Draws a rectangle of one frame onto another (`a=c`). `byte_limit` as for `load`.
    pub fn compose(
        &mut self,
        keys: &ComposeKeys,
        image_id: u32,
        byte_limit: usize,
        now: f64,
    ) -> Result<Change, String> {
        let (src_n, dst_n) = (keys.src_frame, keys.dst_frame);
        let src = self
            .index_of_number(src_n)
            .ok_or_else(|| format!("ENOENT:No source frame number {src_n} exists in image id: {image_id}"))?;
        let dst = self
            .index_of_number(dst_n)
            .ok_or_else(|| format!("ENOENT:No destination frame number {dst_n} exists in image id: {image_id}"))?;
        // u64, so that no sum of two keys can overflow.
        let (width, height) = (u64::from(self.width), u64::from(self.height));
        let w = if keys.w != 0 { u64::from(keys.w) } else { width };
        let h = if keys.h != 0 { u64::from(keys.h) } else { height };
        let (sx, sy) = (u64::from(keys.src_x), u64::from(keys.src_y));
        let (dx, dy) = (u64::from(keys.dst_x), u64::from(keys.dst_y));
        if dx + w > width || dy + h > height {
            return Err("EINVAL:The destination rectangle is out of bounds".into());
        }
        if sx + w > width || sy + h > height {
            return Err("EINVAL:The source rectangle is out of bounds".into());
        }
        if src == dst && sx.max(dx) < sx.min(dx) + w && sy.max(dy) < sy.min(dy) + h {
            return Err("EINVAL:The source and destination rectangles overlap and the src and destination frames are the same".into());
        }
        let no_src = || format!("EINVAL:Failed to get data for src frame: {}", src_n - 1);
        let no_dst = || format!("EINVAL:Failed to get data for destination frame: {}", dst_n - 1);
        self.chain(src).ok_or_else(no_src)?;
        self.chain(dst).ok_or_else(no_dst)?;
        if !self.fits(self.whole(), self.frames[dst].cost(), byte_limit) {
            return Err(NO_ROOM_COMPOSE.into());
        }
        // A source's pixels are read by its rectangle, and a destination that is whole is written
        // in place, so a small rectangle costs its own area.
        let region = Rect { x: sx as u32, y: sy as u32, w: w as u32, h: h as u32 };
        let (source, source_opaque) = self.region(src, region).ok_or_else(no_src)?;
        self.ensure_whole(dst).ok_or_else(no_dst)?;
        let blends = keys.blend == 0 && !source_opaque;
        let stride = self.width as usize * 4;
        let row_len = w as usize * 4;
        let target = &mut self.frames[dst];
        let opaque = target.opaque;
        for row in 0..h as usize {
            let to = (dy as usize + row) * stride + dx as usize * 4;
            combine_row(&mut target.pixels[to..to + row_len], &source[row * row_len..(row + 1) * row_len], blends, opaque);
        }
        self.work += source.len() * weight(blends);
        if dst == self.current && valid_time(now) {
            self.shown_at = now;
        }
        Ok(self.touched(dst))
    }

    /// Makes frame `index` hold its whole picture, which changes nothing it shows.
    fn ensure_whole(&mut self, index: usize) -> Option<()> {
        let f = &self.frames[index];
        if f.base == 0 && f.x == 0 && f.y == 0 && f.w == self.width && f.h == self.height {
            return Some(());
        }
        let cost = self.canvas_cost(index)?;
        let canvas = self.canvas(index)?;
        let (pixels, opaque) = (canvas.pixels.into_owned(), canvas.opaque);
        self.work += cost;
        self.make_whole(index, pixels, opaque);
        Some(())
    }

    /// What composing frame `index` processes.
    fn canvas_cost(&self, index: usize) -> Option<usize> {
        let area = self.width as usize * self.height as usize * 4;
        let chain = self.chain(index)?;
        let above = chain.iter().rev().skip(1).map(|&i| {
            let f = &self.frames[i];
            let w = self.width.saturating_sub(f.x).min(f.w) as usize;
            let h = self.height.saturating_sub(f.y).min(f.h) as usize;
            w * h * 4 * weight(f.blends && !f.opaque)
        });
        Some(above.sum::<usize>() + area)
    }

    /// The pixels of `region`, inside the image, as frame `index` shows them, and whether they
    /// are opaque.
    fn region(&mut self, index: usize, region: Rect) -> Option<(Vec<u8>, bool)> {
        let chain = self.chain(index)?;
        let (&bottom, above) = chain.split_last()?;
        let (width, height) = (self.width, self.height);
        let f = &self.frames[bottom];
        let opaque = f.opaque;
        let row_len = region.w as usize * 4;
        let mut out = vec![0; row_len * region.h as usize];
        let mut work = out.len();
        if f.x == 0 && f.y == 0 && f.w == width && f.h == height {
            for (row, to) in out.chunks_exact_mut(row_len.max(1)).enumerate() {
                let from = ((region.y as usize + row) * width as usize + region.x as usize) * 4;
                to.copy_from_slice(&f.pixels[from..from + row_len]);
            }
        } else {
            if f.bg != 0 || opaque {
                let [r, g, b, a] = f.bg.to_be_bytes();
                let color = [r, g, b, if opaque { 255 } else { a }];
                out.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&color));
            }
            work += draw_region(&mut out, opaque, f, width, height, region);
        }
        for &i in above.iter().rev() {
            work += draw_region(&mut out, opaque, &self.frames[i], width, height, region);
        }
        self.work += work;
        Some((out, opaque))
    }

    /// Animation control (`a=a`).
    pub fn control(&mut self, keys: &ControlKeys, now: f64) -> Change {
        let mut change = Change::default();
        if let (Some(n), Some(z)) = (keys.gap_frame, keys.gap)
            && z != 0
            && let Some(index) = self.index_of_number(n)
        {
            self.set_gap(index, clamp_gap(z));
        }
        if let Some(index) = keys.current.and_then(|n| self.index_of_number(n))
            && index != self.current
        {
            self.current = index;
            if valid_time(now) {
                self.shown_at = now;
            }
            change.current_changed = true;
        }
        if let Some(s) = keys.state.filter(|&s| s != 0) {
            let previous = self.state;
            self.state = match s {
                1 => State::Stopped,
                2 => State::Loading,
                3 => State::Running,
                _ => previous,
            };
            if previous == State::Stopped && self.state != State::Stopped && valid_time(now) {
                self.shown_at = now;
            }
            self.loop_no = 0;
        }
        if let Some(v) = keys.loops.filter(|&v| v != 0) {
            self.max_loops = v - 1;
        }
        change
    }

    /// Deletes frame `r` (`d=f`, `d=F`): 0 is the root and past the end is the last. The frames
    /// drawn over it are made whole first. `byte_limit` as for `load`.
    pub fn delete_frame(&mut self, r: u32, byte_limit: usize, now: f64) -> DeleteResult {
        self.delete_frame_within(r, byte_limit, now, usize::MAX)
    }

    /// `delete_frame` that stops with `More` once it has processed `work_limit` pixel bytes.
    pub fn delete_frame_within(&mut self, r: u32, byte_limit: usize, now: f64, work_limit: usize) -> DeleteResult {
        if self.frames.len() <= 1 {
            return DeleteResult::OnlyRootFrame;
        }
        let index = (r.max(1) as usize).min(self.frames.len()) - 1;
        let victim = self.frames[index].id;
        let dependents: Vec<usize> = (0..self.frames.len()).filter(|&i| self.frames[i].base == victim).collect();
        let added = dependents.len().saturating_mul(self.whole());
        let removed = self.frames[index].cost() + dependents.iter().map(|&i| self.frames[i].cost()).sum::<usize>();
        if !self.fits(added, removed, byte_limit) || dependents.iter().any(|&i| self.chain(i).is_none()) {
            return DeleteResult::Refused;
        }
        // Made whole one by one: no dependent is drawn over another, and each shows the same
        // before and after, so this can stop anywhere and be asked again.
        let started = self.work;
        for i in dependents {
            if self.work - started >= work_limit {
                return DeleteResult::More;
            }
            self.ensure_whole(i);
        }
        let gone = self.frames.remove(index);
        self.bytes -= gone.cost();
        self.duration -= u64::from(gone.gap);
        let mut change = Change { root_changed: index == 0, current_changed: false };
        // As kitty, the current index stays unless it is past the end or after the deleted one.
        if self.current >= self.frames.len() || self.current == index {
            self.current = self.current.min(self.frames.len() - 1);
            change.current_changed = true;
            if valid_time(now) {
                self.shown_at = now;
            }
        } else if self.current > index {
            self.current -= 1;
        }
        DeleteResult::Deleted(change)
    }

    /// When `advance` next has something to do, or None until a command changes that.
    pub fn next_due(&self) -> Option<f64> {
        let waiting = self.state == State::Loading && self.current + 1 == self.frames.len();
        (self.runs() && !waiting).then(|| self.due())
    }

    /// Moves on to the frame to show at `now`, skipping gapless ones. True when it shows another.
    /// It can also move `current` onto a gapless frame and return false, so redraw only on true.
    pub fn advance(&mut self, now: f64) -> bool {
        if !self.runs() || !valid_time(now) {
            return false;
        }
        // A clock that went back must not leave the frame up until it catches up.
        self.shown_at = self.shown_at.min(now);
        if now < self.due() {
            return false;
        }
        for _ in 0..self.frames.len() {
            let next = (self.current + 1) % self.frames.len();
            if next == 0 {
                if self.state == State::Loading {
                    return false;
                }
                self.loop_no = self.loop_no.saturating_add(1);
                if self.max_loops != 0 && self.loop_no >= self.max_loops {
                    return false;
                }
            }
            self.current = next;
            if self.frames[next].gap != 0 {
                self.shown_at = now;
                return true;
            }
        }
        false
    }

    /// The whole image as frame `index` shows it. None when a base is missing or the chain is
    /// longer than `MAX_CHAIN`.
    pub fn canvas(&self, index: usize) -> Option<Canvas<'_>> {
        let chain = self.chain(index)?;
        let (&bottom, above) = chain.split_last()?;
        let mut canvas = self.standalone(&self.frames[bottom])?;
        for &i in above.iter().rev() {
            draw(canvas.pixels.to_mut(), canvas.opaque, &self.frames[i], self.width, self.height);
        }
        Some(canvas)
    }

    fn standalone<'a>(&self, frame: &'a Frame) -> Option<Canvas<'a>> {
        let opaque = frame.opaque;
        if frame.x == 0 && frame.y == 0 && frame.w == self.width && frame.h == self.height {
            return Some(Canvas { pixels: Cow::Borrowed(&frame.pixels), opaque });
        }
        let mut pixels = vec![0; rgba_len(self.width, self.height)?];
        if frame.bg != 0 || opaque {
            let [r, g, b, a] = frame.bg.to_be_bytes();
            let color = [r, g, b, if opaque { 255 } else { a }];
            pixels.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&color));
        }
        draw(&mut pixels, opaque, frame, self.width, self.height);
        Some(Canvas { pixels: Cow::Owned(pixels), opaque })
    }

    /// The indexes from frame `index` down to the one with no base.
    fn chain(&self, index: usize) -> Option<Vec<usize>> {
        let mut chain = vec![index];
        let mut base = self.frames.get(index)?.base;
        while base != 0 {
            if chain.len() >= MAX_CHAIN {
                return None;
            }
            let i = self.index_of_id(base)?;
            chain.push(i);
            base = self.frames[i].base;
        }
        Some(chain)
    }

    /// kitty's reference_chain_too_large: five or more frames, or twice the image's area.
    fn chain_too_long(&self, mut index: usize) -> bool {
        let area = |f: &Frame| u64::from(f.w) * u64::from(f.h);
        let limit = u64::from(self.width) * u64::from(self.height) * 2;
        let (mut drawn, mut count) = (area(&self.frames[index]), 1);
        while drawn < limit && count < 5 && self.frames[index].base != 0 {
            let Some(below) = self.index_of_id(self.frames[index].base) else { break };
            index = below;
            drawn += area(&self.frames[index]);
            count += 1;
        }
        count >= 5 || drawn >= limit
    }

    /// The canvas of frame `under` with `frame` drawn on it, as pixels of its own.
    fn drawn_over(&self, under: usize, frame: &Frame) -> Option<(Vec<u8>, bool)> {
        let canvas = self.canvas(under)?;
        let opaque = canvas.opaque;
        let mut pixels = canvas.pixels.into_owned();
        draw(&mut pixels, opaque, frame, self.width, self.height);
        Some((pixels, opaque))
    }

    fn make_whole(&mut self, index: usize, pixels: Vec<u8>, opaque: bool) {
        let (w, h) = (self.width, self.height);
        let frame = &mut self.frames[index];
        self.bytes = self.bytes - frame.pixels.len() + pixels.len();
        *frame = Frame { id: frame.id, gap: frame.gap, pixels, x: 0, y: 0, w, h, base: 0, bg: 0, blends: false, opaque };
    }

    fn touched(&self, index: usize) -> Change {
        Change { root_changed: index == 0, current_changed: index == self.current }
    }

    /// Ids rise with the frame order.
    fn index_of_id(&self, id: u32) -> Option<usize> {
        self.frames.binary_search_by_key(&id, |f| f.id).ok()
    }

    fn index_of_number(&self, number: u32) -> Option<usize> {
        (number as usize).checked_sub(1).filter(|&i| i < self.frames.len())
    }

    /// What a whole frame counts for. The size was checked in `new`.
    fn whole(&self) -> usize {
        self.width as usize * self.height as usize * 4 + FRAME_OVERHEAD
    }

    /// Whether trading `removed` held bytes for `added` ones stays in budget, or grows nothing.
    fn fits(&self, added: usize, removed: usize, byte_limit: usize) -> bool {
        added <= removed
            || self
                .bytes
                .checked_sub(removed)
                .and_then(|kept| kept.checked_add(added))
                .is_some_and(|total| total <= byte_limit)
    }

    fn set_gap(&mut self, index: usize, gap: u32) {
        self.duration = self.duration - u64::from(self.frames[index].gap) + u64::from(gap);
        self.frames[index].gap = gap;
    }

    fn runs(&self) -> bool {
        self.state != State::Stopped
            && self.frames.len() > 1
            && self.duration > 0
            && (self.max_loops == 0 || self.loop_no < self.max_loops)
    }

    fn due(&self) -> f64 {
        self.shown_at + f64::from(self.frames[self.current].gap) / 1000.0
    }
}

fn valid_time(now: f64) -> bool {
    now.abs() < MAX_TIME
}

/// A negative `z` is gapless. kitty's `z` is 32 bits.
fn clamp_gap(z: i64) -> u32 {
    z.clamp(0, i64::from(i32::MAX)) as u32
}

fn rgba_len(w: u32, h: u32) -> Option<usize> {
    (w as usize).checked_mul(h as usize)?.checked_mul(4)
}

/// Exactly `len` bytes of pixels and no spare room. An opaque frame has an alpha of 255.
fn trimmed(mut pixels: Vec<u8>, len: usize, opaque: bool) -> Vec<u8> {
    pixels.truncate(len);
    pixels.shrink_to_fit();
    if opaque {
        pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    pixels
}

/// A rectangle of the image.
#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn weight(blends: bool) -> usize {
    if blends { crate::anim_refresh::BLEND_WEIGHT } else { 1 }
}

/// Draws a frame at its offset onto a canvas the size of the image, clipped to it.
fn draw(under: &mut [u8], under_opaque: bool, frame: &Frame, width: u32, height: u32) {
    draw_region(under, under_opaque, frame, width, height, Rect { x: 0, y: 0, w: width, h: height });
}

/// `draw` onto a buffer that holds only `region` of the image. Returns the bytes processed.
fn draw_region(under: &mut [u8], under_opaque: bool, frame: &Frame, width: u32, height: u32, region: Rect) -> usize {
    let left = frame.x.max(region.x);
    let right = frame.x.saturating_add(frame.w).min(width).min(region.x + region.w);
    let top = frame.y.max(region.y);
    let bottom = frame.y.saturating_add(frame.h).min(height).min(region.y + region.h);
    if left >= right || top >= bottom {
        return 0;
    }
    let columns = (right - left) as usize * 4;
    let blends = frame.blends && !frame.opaque;
    for row in top..bottom {
        let to = ((row - region.y) as usize * region.w as usize + (left - region.x) as usize) * 4;
        let from = ((row - frame.y) as usize * frame.w as usize + (left - frame.x) as usize) * 4;
        combine_row(&mut under[to..to + columns], &frame.pixels[from..from + columns], blends, under_opaque);
    }
    columns * (bottom - top) as usize * weight(blends)
}

/// kitty's COPY_PIXELS. Over an opaque canvas only the color changes.
fn combine_row(under: &mut [u8], over: &[u8], blends: bool, under_opaque: bool) {
    for (u, o) in under.chunks_exact_mut(4).zip(over.chunks_exact(4)) {
        // `as u8` truncates as kitty's casts do, and saturates.
        if !blends {
            u.copy_from_slice(o);
            if under_opaque {
                u[3] = 255;
            }
        } else if o[3] == 255 {
            // What the sums below give, without them.
            u.copy_from_slice(o);
        } else if under_opaque {
            if o[3] == 0 {
                continue;
            }
            let alpha = f32::from(o[3]) / 255.0;
            for i in 0..3 {
                u[i] = (f32::from(o[i]) * alpha + f32::from(u[i]) * (1.0 - alpha)) as u8;
            }
        } else if o[3] != 0 {
            let below = f32::from(u[3]) / 255.0;
            let above = f32::from(o[3]) / 255.0;
            let alpha = above + below * (1.0 - above);
            u[3] = (255.0 * alpha) as u8;
            if u[3] == 0 {
                u[..3].fill(0);
                continue;
            }
            for i in 0..3 {
                u[i] = ((f32::from(o[i]) * above + f32::from(u[i]) * below * (1.0 - above)) / alpha) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANY: usize = usize::MAX;
    const O: usize = FRAME_OVERHEAD;

    fn fill(c: [u8; 4], count: usize) -> Vec<u8> {
        c.repeat(count)
    }
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const RED: [u8; 4] = [255, 0, 0, 255];

    fn white() -> Animation {
        Animation::new(fill(WHITE, 16), 4, 4, false, ANY).unwrap()
    }

    fn keys() -> FrameKeys {
        FrameKeys::default()
    }

    fn add(a: &mut Animation, c: [u8; 4], w: u32, h: u32, k: FrameKeys) -> Result<Change, String> {
        a.load(fill(c, (w * h) as usize), w, h, false, &k, ANY, 0.0)
    }

    /// A white root, then a blue and a green whole frame.
    fn three() -> Animation {
        let mut a = white();
        add(&mut a, BLUE, 4, 4, keys()).unwrap();
        add(&mut a, GREEN, 4, 4, keys()).unwrap();
        a
    }

    fn pixel(a: &Animation, frame: usize, x: usize, y: usize) -> [u8; 4] {
        let c = a.canvas(frame).expect("canvas");
        let at = (y * a.width() as usize + x) * 4;
        c.pixels[at..at + 4].try_into().unwrap()
    }

    fn run(a: &mut Animation, now: f64) {
        a.control(&ControlKeys { state: Some(3), ..Default::default() }, now);
    }

    fn set_gap(a: &mut Animation, frame: u32, gap: i64) {
        a.control(&ControlKeys { gap_frame: Some(frame), gap: Some(gap), ..Default::default() }, 0.0);
    }

    /// Advances at `ms` and returns the current frame number.
    fn at(a: &mut Animation, ms: u32) -> usize {
        a.advance(f64::from(ms) / 1000.0);
        a.current() + 1
    }

    fn sum(a: &Animation) -> usize {
        a.frames().iter().map(|f| f.pixels.len() + O).sum()
    }

    #[test]
    fn constructor_checks_sizes() {
        let px = || fill(WHITE, 16);
        assert!(Animation::new(px(), 4, 4, false, 64 + O).is_some());
        assert!(Animation::new(px(), 4, 4, false, 64 + O - 1).is_none());
        assert!(Animation::new(px(), 0, 4, false, ANY).is_none());
        assert!(Animation::new(px(), 4, 0, false, ANY).is_none());
        assert!(Animation::new(px(), 4, 5, false, ANY).is_none());
        assert!(Animation::new(px(), u32::MAX, u32::MAX, false, ANY).is_none());
        assert!(Animation::new(fill(WHITE, 10_000), 10_000, 1, false, ANY).is_some());
        assert!(Animation::new(fill(WHITE, 10_001), 10_001, 1, false, ANY).is_none());
        let long = Animation::new(fill(WHITE, 20), 4, 4, false, ANY).unwrap();
        assert_eq!(long.bytes(), 64 + O);
        assert_eq!(long.frames()[0].pixels.capacity(), 64);
    }

    #[test]
    fn frame_over_the_byte_limit_gets_enospc() {
        let mut a = white();
        let limit = 2 * (64 + O);
        let before = a.clone();
        assert_eq!(
            a.load(fill(BLUE, 16), 4, 4, false, &keys(), limit - 1, 0.0),
            Err("ENOSPC:Cache size exceeded cannot add new frames".into())
        );
        assert_eq!(a, before);
        assert!(a.load(fill(BLUE, 16), 4, 4, false, &keys(), limit, 0.0).is_ok());
        assert_eq!(a.bytes(), limit);
    }

    #[test]
    fn frames_count_against_the_shared_budget() {
        let mut a = white();
        assert_eq!(a.bytes(), 64 + O);
        let limit = 64 + O + 10 * (4 + O);
        for _ in 0..10 {
            a.load(fill(BLUE, 1), 1, 1, false, &keys(), limit, 0.0).unwrap();
        }
        assert!(a.load(fill(BLUE, 1), 1, 1, false, &keys(), limit, 0.0).is_err());
        assert_eq!((a.frames().len(), a.bytes()), (11, limit));
        assert_eq!(sum(&a), limit);
    }

    #[test]
    fn frame_rect_outside_the_image_is_clipped_or_refused() {
        let mut a = white();
        assert_eq!(add(&mut a, BLUE, 5, 1, keys()), Err("EINVAL:Frame width 5 larger than image width: 4".into()));
        assert_eq!(add(&mut a, BLUE, 1, 5, keys()), Err("EINVAL:Frame height 5 larger than image height: 4".into()));
        assert_eq!(a.frames().len(), 1);
        add(&mut a, BLUE, 4, 4, keys()).unwrap();
        // x + w past the width is clipped, not refused.
        add(&mut a, BLUE, 2, 2, FrameKeys { x: 3, y: 3, ..keys() }).unwrap();
        assert_eq!(pixel(&a, 2, 3, 3), BLUE);
        assert_eq!(pixel(&a, 2, 2, 3), [0; 4]);
        add(&mut a, BLUE, 4, 4, FrameKeys { x: u32::MAX, y: u32::MAX, ..keys() }).unwrap();
        assert_eq!(pixel(&a, 3, 3, 3), [0; 4]);
        add(&mut a, RED, 4, 4, FrameKeys { x: u32::MAX, y: u32::MAX, frame: 1, ..keys() }).unwrap();
        assert_eq!(pixel(&a, 0, 3, 3), WHITE);
    }

    #[test]
    fn zero_sizes_and_short_pixels_are_refused() {
        let mut a = white();
        for (w, h) in [(0, 1), (1, 0), (0, 0)] {
            assert_eq!(add(&mut a, BLUE, w, h, keys()), Err("EINVAL:Zero width/height not allowed".into()));
        }
        assert_eq!(
            a.load(vec![0; 63], 4, 4, false, &keys(), ANY, 0.0),
            Err("ENODATA:Insufficient image data 63 < 64".into())
        );
        assert!(a.load(vec![0; 64], u32::MAX, u32::MAX, false, &keys(), ANY, 0.0).is_err());
        assert_eq!(a.frames().len(), 1);
        a.load(vec![0; 90], 4, 4, false, &keys(), ANY, 0.0).unwrap();
        assert_eq!(a.bytes(), 2 * (64 + O));
        assert_eq!(a.frames()[1].pixels.capacity(), 64);
    }

    #[test]
    fn unknown_frame_number_errors_name_the_number() {
        let mut a = three();
        let before = a.clone();
        assert_eq!(
            add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: 9, ..keys() }),
            Err("EINVAL:No frame with number: 9 found".into())
        );
        let k = ComposeKeys { src_frame: 9, dst_frame: 1, ..Default::default() };
        assert_eq!(a.compose(&k, 7, ANY, 0.0), Err("ENOENT:No source frame number 9 exists in image id: 7".into()));
        let k = ComposeKeys { src_frame: 1, dst_frame: 0, ..Default::default() };
        assert_eq!(a.compose(&k, 7, ANY, 0.0), Err("ENOENT:No destination frame number 0 exists in image id: 7".into()));
        assert_eq!(a, before);
        add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: 3, ..keys() }).unwrap();
        assert_eq!(a.frames().len(), 4);
    }

    #[test]
    fn frame_number_picks_an_existing_frame_or_a_new_one() {
        let mut a = three();
        assert_eq!(
            [0, 1, 3, 4, 5, u32::MAX].map(|r| a.resolved_frame_number(r)),
            [4, 1, 3, 4, 4, 4]
        );
        add(&mut a, RED, 1, 1, FrameKeys { frame: 2, x: 3, y: 3, ..keys() }).unwrap();
        assert_eq!(a.frames().len(), 3);
        assert_eq!((pixel(&a, 1, 3, 3), pixel(&a, 1, 0, 0)), (RED, BLUE));
    }

    fn depth(a: &Animation, mut i: usize) -> usize {
        let mut n = 1;
        while a.frames()[i].base != 0 {
            i = a.frames().iter().position(|f| f.id == a.frames()[i].base).unwrap();
            n += 1;
        }
        n
    }

    #[test]
    fn base_chain_past_32_is_made_whole() {
        let mut a = white();
        for n in 1..=40u32 {
            add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: n, x: n % 4, ..keys() }).unwrap();
        }
        let deepest = (0..a.frames().len()).map(|i| depth(&a, i)).max().unwrap();
        assert!(deepest > 1 && deepest <= 5 && deepest <= MAX_CHAIN, "{deepest}");
        let whole = a.frames().iter().filter(|f| f.pixels.len() == 64).count();
        assert!(whole > 1 && whole <= 10, "{whole}");
        assert_eq!(a.bytes(), sum(&a));
        for i in 0..a.frames().len() {
            assert!(a.canvas(i).is_some(), "{i}");
        }
        assert_eq!(pixel(&a, 40, 0, 0), BLUE);
        assert_eq!(pixel(&a, 40, 0, 1), WHITE);
    }

    #[test]
    fn flattening_a_chain_counts_against_the_budget() {
        let mut a = white();
        for n in 1..=4u32 {
            add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: n, ..keys() }).unwrap();
        }
        let before = a.clone();
        let k = FrameKeys { base_frame: 5, ..keys() };
        let limit = a.bytes() + 64 + O;
        assert_eq!(
            a.load(fill(RED, 1), 1, 1, false, &k, limit - 1, 0.0),
            Err("ENOSPC:Cache size exceeded cannot add new frames".into())
        );
        assert_eq!(a, before);
        a.load(fill(RED, 1), 1, 1, false, &k, limit, 0.0).unwrap();
        assert_eq!(a.frames()[5].pixels.len(), 64);
        assert_eq!(a.bytes(), limit);
    }

    #[test]
    fn compose_rects_are_bounds_checked() {
        let mut a = three();
        let base = ComposeKeys { src_frame: 2, dst_frame: 1, w: 2, h: 1, ..Default::default() };
        let dst = "EINVAL:The destination rectangle is out of bounds";
        let src = "EINVAL:The source rectangle is out of bounds";
        let lap = "EINVAL:The source and destination rectangles overlap and the src and destination frames are the same";
        let same = ComposeKeys { dst_frame: 2, w: 2, h: 2, ..base };
        let before = a.clone();
        for (k, err) in [
            (ComposeKeys { dst_x: 3, ..base }, dst),
            (ComposeKeys { dst_y: 4, ..base }, dst),
            (ComposeKeys { dst_x: u32::MAX, w: u32::MAX, ..base }, dst),
            (ComposeKeys { src_x: 3, ..base }, src),
            (ComposeKeys { src_y: u32::MAX, h: u32::MAX, w: 1, ..base }, dst),
            (ComposeKeys { src_y: u32::MAX, ..base }, src),
            (ComposeKeys { dst_x: 1, ..same }, lap),
        ] {
            assert_eq!(a.compose(&k, 1, ANY, 0.0), Err(err.into()), "{k:?}");
        }
        assert_eq!(a, before);
        // Just inside each limit.
        a.compose(&ComposeKeys { dst_x: 2, dst_y: 3, src_x: 2, src_y: 3, ..base }, 1, ANY, 0.0).unwrap();
        assert_eq!((pixel(&a, 0, 3, 3), pixel(&a, 0, 1, 3)), (BLUE, WHITE));
        a.compose(&ComposeKeys { dst_x: 2, ..same }, 1, ANY, 0.0).unwrap();
        // w and h of 0 are the whole image.
        let k = ComposeKeys { src_frame: 3, dst_frame: 1, ..Default::default() };
        assert_eq!(a.compose(&k, 1, ANY, 0.0), Ok(Change { root_changed: true, current_changed: true }));
        assert_eq!(pixel(&a, 0, 0, 0), GREEN);
    }

    #[test]
    fn a_change_that_would_outgrow_the_budget_is_refused() {
        let mut a = white();
        add(&mut a, BLUE, 1, 1, keys()).unwrap();
        let before = a.clone();
        let limit = 2 * (64 + O);
        let k = ComposeKeys { src_frame: 1, dst_frame: 2, ..Default::default() };
        assert_eq!(a.compose(&k, 1, limit - 1, 0.0), Err("ENOSPC:Failed to store image data in cache".into()));
        let edit = FrameKeys { frame: 2, gap: 500, ..keys() };
        assert_eq!(
            a.load(fill(RED, 1), 1, 1, false, &edit, limit - 1, 0.0),
            Err("ENOSPC:Failed to cache data for image frame".into())
        );
        assert_eq!(a, before);
        a.clone().compose(&k, 1, limit, 0.0).unwrap();
        a.load(fill(RED, 1), 1, 1, false, &edit, limit, 0.0).unwrap();
        assert_eq!((a.bytes(), a.frames()[1].gap), (limit, 500));
        // A change that does not grow passes even over the limit.
        a.compose(&k, 1, 0, 0.0).unwrap();
    }

    #[test]
    fn absent_gap_is_40() {
        let mut a = three();
        assert_eq!(a.frames()[1].gap, DEFAULT_GAP_MS);
        assert_eq!(a.frames()[0].gap, 0);
        set_gap(&mut a, 2, 100);
        add(&mut a, RED, 1, 1, FrameKeys { frame: 2, ..keys() }).unwrap();
        assert_eq!(a.frames()[1].gap, 100, "0 leaves an existing frame's gap");
    }

    #[test]
    fn negative_gap_is_gapless() {
        let mut a = white();
        for gap in [-1, i64::MIN, i64::MAX, i64::from(i32::MAX) - 1] {
            add(&mut a, BLUE, 1, 1, FrameKeys { gap, ..keys() }).unwrap();
        }
        let gaps: Vec<u32> = a.frames().iter().map(|f| f.gap).collect();
        assert_eq!(gaps, [0, 0, 0, i32::MAX as u32, i32::MAX as u32 - 1]);
        set_gap(&mut a, 4, i64::MIN);
        assert_eq!(a.frames()[3].gap, 0);
    }

    #[test]
    fn gap_zero_frame_is_skipped_when_running() {
        let mut a = white();
        add(&mut a, BLUE, 4, 4, FrameKeys { gap: -1, ..keys() }).unwrap();
        add(&mut a, GREEN, 4, 4, keys()).unwrap();
        set_gap(&mut a, 1, 10);
        run(&mut a, 0.0);
        assert_eq!(at(&mut a, 9), 1);
        assert_eq!(at(&mut a, 10), 3);
        assert_eq!(at(&mut a, 49), 3);
        assert_eq!(at(&mut a, 50), 1);
    }

    #[test]
    fn control_loops_and_stops_at_the_last_loop() {
        let mut a = three();
        set_gap(&mut a, 1, 10);
        a.control(&ControlKeys { state: Some(3), loops: Some(3), ..Default::default() }, 0.0);
        assert_eq!(
            [10, 50, 90, 100, 140].map(|t| at(&mut a, t)),
            [2, 3, 1, 2, 3]
        );
        assert_eq!(at(&mut a, 1000), 3);
        assert_eq!(a.next_due(), None);
        // A new frame does not revive it, starting it again does.
        add(&mut a, RED, 4, 4, keys()).unwrap();
        assert_eq!(a.next_due(), None);
        run(&mut a, 1.0);
        assert!(a.next_due().is_some());
        // v=1 loops forever.
        a.control(&ControlKeys { loops: Some(1), ..Default::default() }, 1.0);
        for n in 1..100 {
            assert!(a.advance(1.0 + f64::from(n)));
        }
    }

    #[test]
    fn control_sets_the_current_frame_and_stops() {
        let mut a = three();
        let c = |n| ControlKeys { current: Some(n), ..Default::default() };
        assert_eq!(a.control(&c(3), 0.0), Change { root_changed: false, current_changed: true });
        for n in [0, 3, 4, u32::MAX] {
            assert_eq!(a.control(&c(n), 0.0), Change::default());
        }
        assert_eq!(a.current(), 2);
        assert_eq!(a.state(), State::Stopped);
        assert_eq!(a.next_due(), None);
        run(&mut a, 5.0);
        assert_eq!((a.state(), a.next_due()), (State::Running, Some(5.04)));
        a.control(&ControlKeys { state: Some(1), ..Default::default() }, 6.0);
        assert_eq!((a.state(), a.next_due()), (State::Stopped, None));
        assert!(!a.advance(100.0));
        a.control(&ControlKeys { state: Some(99), ..Default::default() }, 6.0);
        assert_eq!(a.state(), State::Stopped);
    }

    #[test]
    fn loading_state_waits_at_the_last_frame() {
        let mut a = three();
        set_gap(&mut a, 1, 10);
        a.control(&ControlKeys { state: Some(2), ..Default::default() }, 0.0);
        assert_eq!(at(&mut a, 10), 2);
        assert_eq!(at(&mut a, 50), 3);
        assert_eq!(a.next_due(), None);
        assert_eq!(at(&mut a, 500), 3);
        add(&mut a, RED, 4, 4, keys()).unwrap();
        assert_eq!(at(&mut a, 501), 4);
    }

    /// Calls advance whenever it says a frame is due, and fails on two past times in a row.
    fn no_spin(a: &mut Animation, mut now: f64) {
        let mut past = false;
        for _ in 0..200 {
            let Some(due) = a.next_due() else { return };
            assert!(!(past && due <= now), "spin at {now}: due {due}");
            past = due <= now;
            now = now.max(due);
            a.advance(now);
        }
    }

    #[test]
    fn ten_thousand_gapless_frames_never_spin() {
        let mut a = Animation::new(fill(WHITE, 1), 1, 1, false, ANY).unwrap();
        for _ in 0..10_000 {
            add(&mut a, BLUE, 1, 1, FrameKeys { gap: -1, ..keys() }).unwrap();
        }
        run(&mut a, 0.0);
        assert_eq!(a.next_due(), None, "all gapless");
        for state in [3, 2] {
            for loops in [1, 2, 3] {
                let mut b = a.clone();
                set_gap(&mut b, 1, 10);
                b.control(&ControlKeys { state: Some(state), loops: Some(loops), ..Default::default() }, 0.0);
                no_spin(&mut b, 0.0);
                let mut c = a.clone();
                set_gap(&mut c, 5_000, 10);
                c.control(&ControlKeys { state: Some(state), loops: Some(loops), ..Default::default() }, 0.0);
                no_spin(&mut c, 0.0);
            }
        }
    }

    #[test]
    fn next_due_after_clock_jumps_and_bad_times() {
        let mut one = white();
        set_gap(&mut one, 1, 10);
        run(&mut one, 0.0);
        assert_eq!(one.next_due(), None);

        let mut a = three();
        run(&mut a, 10.0);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX, -f64::MAX] {
            assert!(!a.advance(bad));
            a.control(&ControlKeys { current: Some(3), ..Default::default() }, bad);
            assert!(a.next_due().unwrap().is_finite());
        }
        // Far forward moves one frame, and the next is due after it.
        let mut a = three();
        run(&mut a, 0.0);
        assert!(a.advance(1e9));
        assert_eq!(a.current(), 1);
        assert!(a.next_due().unwrap() > 1e9);
        // A clock that went back does not leave the frame waiting for it to catch up.
        assert!(!a.advance(5.0));
        assert_eq!(a.next_due(), Some(5.04));
    }

    #[test]
    fn deleting_a_base_frame_keeps_the_frames_over_it() {
        let mut a = white();
        add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: 1, ..keys() }).unwrap();
        add(&mut a, GREEN, 1, 1, FrameKeys { base_frame: 2, x: 1, ..keys() }).unwrap();
        assert!(matches!(a.delete_frame(2, ANY, 0.0), DeleteResult::Deleted(_)));
        assert_eq!(a.frames().len(), 2);
        assert_eq!([0, 1, 2].map(|x| pixel(&a, 1, x, 0)), [BLUE, GREEN, WHITE]);
        assert_eq!(a.bytes(), sum(&a));
        assert!(matches!(a.delete_frame(0, ANY, 0.0), DeleteResult::Deleted(c) if c.root_changed));
        assert_eq!(pixel(&a, 0, 1, 0), GREEN);
        assert_eq!(a.delete_frame(1, ANY, 0.0), DeleteResult::OnlyRootFrame);
        assert_eq!(a.bytes(), 64 + O);
    }

    #[test]
    fn deletion_that_would_outgrow_the_budget_is_refused() {
        let mut a = white();
        for _ in 0..3 {
            add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: 1, ..keys() }).unwrap();
        }
        let before = a.clone();
        let limit = a.bytes() + 180 - 64 - O;
        assert_eq!(a.delete_frame(1, limit - 1, 0.0), DeleteResult::Refused);
        assert_eq!(a, before);
        assert!(matches!(a.delete_frame(1, limit, 0.0), DeleteResult::Deleted(_)));
        assert_eq!(a.bytes(), limit);
    }

    #[test]
    fn deleting_frames_keeps_the_current_frame() {
        let current = |at: u32, victim: u32| {
            let mut a = three();
            a.control(&ControlKeys { current: Some(at), ..Default::default() }, 0.0);
            let DeleteResult::Deleted(c) = a.delete_frame(victim, ANY, 1.0) else { panic!() };
            (a.current() + 1, c.current_changed, pixel(&a, a.current(), 0, 0))
        };
        assert_eq!(current(3, 1), (2, true, GREEN));
        assert_eq!(current(2, 1), (1, false, BLUE));
        assert_eq!(current(3, u32::MAX), (2, true, BLUE), "past the last is the last");
        assert_eq!(current(2, 2), (2, true, GREEN));
        assert_eq!(current(2, 3), (2, false, BLUE));
    }

    #[test]
    fn partial_frame_is_composed_over_its_background() {
        let mut a = white();
        add(&mut a, BLUE, 1, 1, FrameKeys { x: 1, y: 1, ..keys() }).unwrap();
        add(&mut a, BLUE, 1, 1, FrameKeys { bg: 0x00ff_00ff, ..keys() }).unwrap();
        a.load(vec![255, 0, 0, 0], 1, 1, true, &keys(), ANY, 0.0).unwrap();
        assert_eq!((pixel(&a, 1, 1, 1), pixel(&a, 1, 0, 0)), (BLUE, [0; 4]));
        assert_eq!(pixel(&a, 2, 3, 3), GREEN);
        assert_eq!((pixel(&a, 3, 0, 0), pixel(&a, 3, 3, 3)), (RED, [0, 0, 0, 255]));
    }

    #[test]
    fn alpha_blend_matches_kitty() {
        let over = |root: [u8; 4], opaque: bool, px: [u8; 4], blend: u32| {
            let mut a = Animation::new(root.to_vec(), 1, 1, opaque, ANY).unwrap();
            a.load(px.to_vec(), 1, 1, false, &FrameKeys { frame: 1, blend, ..keys() }, ANY, 0.0).unwrap();
            pixel(&a, 0, 0, 0)
        };
        assert_eq!(over(RED, false, [0, 0, 255, 128], 0), [126, 0, 128, 255]);
        assert_eq!(over([255, 0, 0, 128], false, [0, 0, 255, 128], 0), [84, 0, 170, 191]);
        assert_eq!(over(RED, true, [0, 0, 255, 0], 1), [0, 0, 255, 255]);
    }

    /// Ids rise with the frame order, so every base is an earlier frame.
    fn sound(a: &Animation) {
        let ids: Vec<u32> = a.frames().iter().map(|f| f.id).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
        for (i, f) in a.frames().iter().enumerate() {
            assert!(f.base == 0 || ids[..i].contains(&f.base), "frame {i} {ids:?} base {}", f.base);
        }
    }

    #[test]
    fn a_wrapping_id_counter_keeps_ids_unique_and_bases_earlier() {
        let mut a = white();
        for n in 1..=4u32 {
            add(&mut a, BLUE, 1, 1, FrameKeys { base_frame: n, x: n % 4, ..keys() }).unwrap();
        }
        add(&mut a, GREEN, 1, 1, FrameKeys { base_frame: 1, ..keys() }).unwrap();
        a.delete_frame(2, ANY, 0.0);
        let shown: Vec<Vec<u8>> = (0..a.frames().len()).map(|i| a.canvas(i).unwrap().pixels.into_owned()).collect();
        a.last_id = u32::MAX;
        add(&mut a, RED, 1, 1, FrameKeys { base_frame: 3, y: 1, ..keys() }).unwrap();
        sound(&a);
        let ids: Vec<u32> = a.frames().iter().map(|f| f.id).collect();
        assert_eq!(ids, (1..=a.frames().len() as u32).collect::<Vec<_>>());
        for (i, pixels) in shown.iter().enumerate() {
            assert_eq!(a.canvas(i).unwrap().pixels.as_ref(), pixels.as_slice(), "{i}");
        }
        assert_eq!(a.frames().last().unwrap().base, a.frames()[2].id);
        add(&mut a, RED, 1, 1, FrameKeys { base_frame: 1, ..keys() }).unwrap();
        sound(&a);
        // A refused load renumbers nothing.
        a.last_id = u32::MAX;
        let before = a.clone();
        assert!(add(&mut a, RED, 1, 1, FrameKeys { base_frame: 99, ..keys() }).is_err());
        assert_eq!(a, before);
    }

    #[test]
    fn a_frame_never_becomes_its_own_base_after_a_wrap() {
        let mut a = Animation::new(fill(WHITE, 100), 10, 10, false, ANY).unwrap();
        add(&mut a, BLUE, 1, 1, keys()).unwrap();
        a.delete_frame(1, ANY, 0.0);
        a.last_id = u32::MAX;
        add(&mut a, BLUE, 1, 1, keys()).unwrap();
        a.delete_frame(2, ANY, 0.0);
        add(&mut a, BLUE, 1, 2, FrameKeys { base_frame: 1, ..keys() }).unwrap();
        // The frame the unchecked counter made its own base: deleting it underflowed.
        assert!(matches!(a.delete_frame(2, ANY, 0.0), DeleteResult::Deleted(_)));
        assert_eq!((a.frames().len(), a.bytes()), (1, sum(&a)));
        add(&mut a, BLUE, 1, 2, FrameKeys { base_frame: 1, ..keys() }).unwrap();
        sound(&a);
        assert!(a.canvas(1).is_some());
    }

    /// Frame 2 (gap 40) current and running since 0.
    fn on_frame_two() -> Animation {
        let mut a = three();
        a.control(&ControlKeys { current: Some(2), state: Some(3), ..Default::default() }, 0.0);
        assert_eq!(a.next_due(), Some(0.04));
        a
    }

    #[test]
    fn composing_onto_the_current_frame_restarts_its_timer() {
        let onto = |dst_frame, src_frame, now| {
            let mut a = on_frame_two();
            a.compose(&ComposeKeys { src_frame, dst_frame, ..Default::default() }, 1, ANY, now).unwrap();
            a.next_due()
        };
        assert_eq!(onto(2, 3, 10.0), Some(10.04));
        assert_eq!(onto(3, 2, 10.0), Some(0.04), "another frame");
        assert_eq!(onto(2, 3, f64::NAN), Some(0.04));
    }

    #[test]
    fn editing_the_current_frame_restarts_its_timer() {
        let edit = |frame| {
            let mut a = on_frame_two();
            a.load(fill(RED, 1), 1, 1, false, &FrameKeys { frame, ..keys() }, ANY, 10.0).unwrap();
            a.next_due()
        };
        assert_eq!(edit(2), Some(10.04));
        assert_eq!(edit(3), Some(0.04));
    }

    #[test]
    fn deleting_the_current_frame_restarts_the_timer() {
        let mut a = on_frame_two();
        a.delete_frame(2, ANY, 10.0);
        assert_eq!(a.next_due(), Some(10.04));
    }

    /// Upstream's testDeletingAnotherFrameKeepsTheCurrentFramesTime.
    #[test]
    fn deleting_another_frame_keeps_the_current_frames_time() {
        let mut a = three();
        add(&mut a, RED, 4, 4, keys()).unwrap();
        run(&mut a, 0.0);
        assert_eq!(at(&mut a, 0), 2);
        assert_eq!(at(&mut a, 40), 3);
        let DeleteResult::Deleted(c) = a.delete_frame(2, ANY, 0.06) else { panic!() };
        assert_eq!((a.current() + 1, c.current_changed, a.next_due()), (2, false, Some(0.08)));
        assert_eq!(at(&mut a, 80), 3);
        assert_eq!(pixel(&a, a.current(), 0, 0), RED);
    }

    #[test]
    fn a_chain_of_twice_the_area_is_made_whole() {
        let base_after = |h| {
            let mut a = white();
            add(&mut a, BLUE, 4, h, FrameKeys { base_frame: 1, ..keys() }).unwrap();
            add(&mut a, RED, 1, 1, FrameKeys { base_frame: 2, ..keys() }).unwrap();
            (a.frames()[2].base != 0, a.frames()[2].pixels.len())
        };
        assert_eq!(base_after(4), (false, 64), "16 and 16 pixels");
        assert_eq!(base_after(3), (true, 4), "12 and 16 pixels");
    }

    /// Frames set by hand, each drawn over the one before. `add` never builds such a chain.
    fn chained(n: u32) -> Animation {
        let mut a = white();
        for id in 2..=n {
            add(&mut a, BLUE, 1, 1, keys()).unwrap();
            a.frames[id as usize - 1].base = id - 1;
        }
        a
    }

    #[test]
    fn a_chain_past_max_chain_is_not_composed() {
        let a = chained(33);
        assert!(a.canvas(31).is_some(), "32 frames");
        assert!(a.canvas(32).is_none(), "33 frames");
        let mut own = chained(2);
        own.frames[1].base = own.frames[1].id;
        assert!(own.canvas(1).is_none());
    }

    #[test]
    fn unreadable_frames_are_named_in_errors() {
        let mut a = three();
        a.frames[1].base = a.frames[1].id;
        let before = a.clone();
        assert_eq!(
            add(&mut a, RED, 1, 1, FrameKeys { base_frame: 2, ..keys() }),
            Err("EINVAL:Failed to get data from frame referenced by frame: 4".into())
        );
        assert_eq!(
            add(&mut a, RED, 1, 1, FrameKeys { frame: 2, ..keys() }),
            Err("EINVAL:No data associated with frame number: 2".into())
        );
        let k = ComposeKeys { src_frame: 2, dst_frame: 1, ..Default::default() };
        assert_eq!(a.compose(&k, 1, ANY, 0.0), Err("EINVAL:Failed to get data for src frame: 1".into()));
        let k = ComposeKeys { src_frame: 1, dst_frame: 2, ..Default::default() };
        assert_eq!(a.compose(&k, 1, ANY, 0.0), Err("EINVAL:Failed to get data for destination frame: 1".into()));
        assert_eq!(a, before);
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        /// Mostly small values, sometimes the extremes.
        fn key(&mut self) -> u32 {
            match self.next() % 12 {
                0 => u32::MAX,
                1 => u32::MAX - 1,
                2 => 1 << 31,
                _ => (self.next() % 7) as u32,
            }
        }
        /// Mostly a value that fits a 4x4 image, so that commands often go through.
        fn mild(&mut self) -> u32 {
            if self.next() % 10 == 0 { self.key() } else { (self.next() % 3) as u32 }
        }
        fn gap(&mut self) -> i64 {
            match self.next() % 8 {
                0 => i64::MAX,
                1 => i64::MIN,
                2 => -1,
                _ => (self.next() % 60) as i64,
            }
        }
        fn time(&mut self) -> f64 {
            match self.next() % 10 {
                0 => f64::NAN,
                1 => f64::INFINITY,
                2 => -1e300,
                _ => (self.next() % 1000) as f64 / 10.0,
            }
        }
        fn opt(&mut self) -> Option<u32> {
            (self.next() % 2 == 0).then(|| self.key())
        }
    }

    #[test]
    fn random_operations_never_panic_or_break_the_budget() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let fresh = || Animation::new(fill(WHITE, 16), 4, 4, false, ANY).unwrap();
        let mut a = fresh();
        let (mut loaded, mut composed) = (0, 0);
        for step in 0..6000 {
            if step % 700 == 699 {
                a = fresh();
            }
            let limit = match r.next() % 6 {
                0 => 0,
                1 => ANY,
                _ => (r.next() % 3000) as usize,
            };
            if r.next() % 50 == 0 {
                // Only upward, as the real counter goes.
                a.last_id = a.last_id.max(u32::MAX - (r.next() % 2) as u32);
            }
            let before = a.clone();
            let mut failed = false;
            match r.next() % 14 {
                0..=6 => {
                    let k = FrameKeys {
                        x: r.mild(),
                        y: r.mild(),
                        gap: r.gap(),
                        base_frame: r.mild(),
                        frame: r.key(),
                        bg: r.key(),
                        blend: r.key(),
                    };
                    let (w, h) = (r.mild().saturating_add(1), r.mild().saturating_add(1));
                    let len = (r.next() % 80) as usize;
                    failed = a.load(vec![7; len], w, h, r.next() % 2 == 0, &k, limit, r.time()).is_err();
                    loaded += usize::from(!failed);
                }
                7 | 8 => {
                    let k = ComposeKeys {
                        src_frame: r.mild().saturating_add(1),
                        dst_frame: r.mild().saturating_add(1),
                        src_x: r.mild(),
                        src_y: r.mild(),
                        w: r.mild(),
                        h: r.mild(),
                        dst_x: r.mild(),
                        dst_y: r.mild(),
                        blend: r.key(),
                    };
                    // A w or h of 0 is the whole image, which fits only at 0, 0.
                    failed = a.compose(&k, r.key(), limit, 0.0).is_err();
                    composed += usize::from(!failed);
                }
                9 | 10 => {
                    let k = ControlKeys {
                        state: r.opt(),
                        loops: r.opt(),
                        current: r.opt(),
                        gap_frame: r.opt(),
                        gap: (r.next() % 2 == 0).then(|| r.gap()),
                    };
                    a.control(&k, r.time());
                }
                11 => failed = !matches!(a.delete_frame(r.key(), limit, r.time()), DeleteResult::Deleted(_)),
                _ => {
                    a.advance(r.time());
                }
            }
            if failed {
                assert_eq!(a, before, "step {step}");
            }
            assert_eq!(a.bytes(), sum(&a), "step {step}");
            assert!(a.bytes() <= before.bytes().max(limit), "step {step}");
            assert!(a.current() < a.frames().len(), "step {step}");
            sound(&a);
            assert!(a.next_due().is_none_or(f64::is_finite), "step {step}");
            let gaps: u64 = a.frames().iter().map(|f| u64::from(f.gap)).sum();
            assert_eq!(a.duration, gaps, "step {step}");
            for f in a.frames() {
                assert_eq!(f.pixels.len(), (f.w * f.h) as usize * 4, "step {step}");
            }
            for i in 0..a.frames().len() {
                assert_eq!(a.canvas(i).map(|c| c.pixels.len()), Some(64), "step {step}");
            }
        }
        assert!(loaded > 100 && composed > 5, "{loaded} {composed}");
    }
}
