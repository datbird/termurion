//! What one frame draws, built on the CPU (`Renderer::prepare`) and run by a GPU backend. Nothing
//! here names a GPU type, so every backend runs the same list.

use std::ops::Range;

/// glyphon's CPU half makes these (atlas texture changes, row buffer writes and draws, glyph
/// instances); every backend applies the same ones.
pub use glyphon::{AtlasOp, GlyphDraws, RowDraws};

/// The persistent vertex buffers a frame draws from. Each keeps its bytes between frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuadBuf {
    Under,
    Over,
    Pops,
    Picture,
    PictureBelow,
    PictureOver,
    Backdrop,
    Cover,
}

impl QuadBuf {
    pub const ALL: [QuadBuf; 8] = [
        QuadBuf::Under,
        QuadBuf::Over,
        QuadBuf::Pops,
        QuadBuf::Picture,
        QuadBuf::PictureBelow,
        QuadBuf::PictureOver,
        QuadBuf::Backdrop,
        QuadBuf::Cover,
    ];

    pub fn index(self) -> usize {
        self as usize
    }
}

/// Bytes per quad vertex (position, color) and per image vertex (position, uv).
pub const QUAD_STRIDE: u64 = 6 * 4;
pub const IMAGE_STRIDE: u64 = 4 * 4;

/// One change to a persistent buffer, applied in order before the frame draws.
#[derive(Clone, Debug, PartialEq)]
pub enum BufferWrite {
    /// The buffer is made again with room for `size` bytes; what it held is gone, so a full
    /// `Quads` write at offset 0 always follows.
    Grow { which: QuadBuf, size: u64 },
    /// `bytes` index [`Uploads::bytes`].
    Quads { which: QuadBuf, offset: u64, bytes: Range<usize> },
}

/// Everything a frame sends to the GPU besides the draw calls.
#[derive(Debug, Default)]
pub struct Uploads {
    pub buffers: Vec<BufferWrite>,
    pub atlas: Vec<AtlasOp>,
    /// The bytes of every `Quads` write, in one list kept between frames as long as recent
    /// frames needed it (`glyphon::HighWater`), so no write allocates and a burst is let go.
    pub bytes: Vec<u8>,
    keep: glyphon::HighWater,
}

impl Uploads {
    /// Empties the lists for the next frame, keeping their storage.
    pub fn reset(&mut self) {
        self.keep.note(self.bytes.len());
        self.buffers.clear();
        self.bytes.clear();
        self.keep.trim(&mut self.bytes);
        self.atlas.clear();
    }

    /// The bytes a write's range names.
    pub fn bytes_of(&self, range: &Range<usize>) -> &[u8] {
        &self.bytes[range.clone()]
    }

    fn push_quads(&mut self, which: QuadBuf, offset: u64, from: &[u8]) {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(from);
        self.buffers.push(BufferWrite::Quads { which, offset, bytes: start..self.bytes.len() });
    }
}

/// Whether a texture kept under `old` is stale once `new` is made: a browser stream and an
/// animated image keep only their newest picture, so their frames do not pile up on the card.
pub fn stale_picture(old: (u64, usize), new: (u64, usize)) -> bool {
    let newest_only = crate::platform::browser::STREAM_IMAGE_TAG | crate::anim_refresh::ANIMATED_IMAGE_TAG;
    new.0 & newest_only != 0 && old.0 == new.0 && old.1 != new.1
}

/// One picture: the texture it samples (kept by the backend by `key` and `repeat`) and its six
/// vertices in the `Picture` or `Backdrop` buffer.
#[derive(Clone, Debug)]
pub struct ImageDraw {
    pub key: (u64, usize),
    pub repeat: bool,
    pub size: (u32, u32),
    pub pixels: std::sync::Arc<Vec<u8>>,
    pub vertices: Range<u32>,
}

/// A clip rectangle in whole pixels: left, top, right, bottom.
pub type Bounds = [i32; 4];

impl Default for DrawList {
    fn default() -> DrawList {
        DrawList {
            clear: [0.0; 4],
            size: (0, 0),
            quad_uniform: [0.0; 4],
            backdrop: Vec::new(),
            picture_below: Vec::new(),
            under: 0..0,
            picture: Vec::new(),
            pops: 0..0,
            rows: RowDraws::default(),
            glyphs: GlyphDraws::default(),
            picture_over: Vec::new(),
            over: 0..0,
            fade: None,
            hdr: crate::hdr::FrameHdr::default(),
        }
    }
}

/// One frame, in draw order: clear, backdrop images, images below cell backgrounds, quads under
/// the pictures, pictures, popup boxes, text rows and box glyphs, images over text, the strokes
/// and overlay, then the fade pass. `rows` also carries the row buffer writes, applied before
/// anything draws.
#[derive(Clone, Debug)]
pub struct DrawList {
    pub clear: [f32; 4],
    pub size: (u32, u32),
    /// The quad and image shaders' screen uniform: width, height, then `quad_flags` (0 draws as
    /// before), then unused.
    pub quad_uniform: [f32; 4],
    pub backdrop: Vec<ImageDraw>,
    pub picture_below: Vec<ImageDraw>,
    /// Vertex ranges in the `Under`, `Pops` and `Over` buffers; an empty one draws nothing.
    pub under: Range<u32>,
    pub picture: Vec<ImageDraw>,
    pub pops: Range<u32>,
    pub rows: RowDraws,
    pub glyphs: GlyphDraws,
    pub picture_over: Vec<ImageDraw>,
    pub over: Range<u32>,
    /// The fade (0 to 1) the whole target is scaled by, drawn with the six `Cover` vertices.
    pub fade: Option<f32>,
    /// The headroom and P3 output the text shader reads (`Viewport::update_hdr`).
    pub hdr: crate::hdr::FrameHdr,
}

/// The flags word of `DrawList::quad_uniform` (a whole number in a float): `output_p3` reads the
/// target as Display P3 (quads and images convert their linear color), `encoded` says quad
/// colors are extended sRGB encoded, not linear. The vertex rgb is the quad's own color, not
/// multiplied by alpha: the pipeline's alpha blend does that after the shader, so the shader
/// decodes rgb as it is. For callers that hold gamma-encoded extended colors; linear frames
/// leave it off.
pub fn quad_flags(output_p3: bool, encoded: bool) -> f32 {
    (output_p3 as u32 | (encoded as u32) << 1) as f32
}

const CHUNK: usize = 4096;

/// What one persistent vertex buffer holds, so a frame uploads only the 4 KB chunks that changed
/// and a run of changed chunks goes up as one write.
#[derive(Debug)]
pub struct Shadow {
    which: QuadBuf,
    cap: u64,
    last: Vec<u8>,
    /// Bytes uploaded so far (tests).
    pub written: u64,
}

impl Shadow {
    pub fn new(which: QuadBuf) -> Shadow {
        Shadow { which, cap: CHUNK as u64, last: Vec::new(), written: 0 }
    }

    /// The capacity a new buffer starts with.
    pub const START: u64 = CHUNK as u64;

    /// Forgets what the buffer holds, so the next write sends every byte.
    pub fn forget(&mut self) {
        self.last.clear();
    }

    /// Brings the buffer to `bytes`. An empty list writes nothing and keeps what the buffer holds.
    pub fn write(&mut self, bytes: &[u8], out: &mut Uploads) {
        if bytes.is_empty() {
            return;
        }
        let which = self.which;
        let len = bytes.len() as u64;
        if len > self.cap {
            while self.cap < len {
                self.cap *= 2;
            }
            out.buffers.push(BufferWrite::Grow { which, size: self.cap });
            out.push_quads(which, 0, bytes);
            self.written += len;
        } else {
            let mut run: Option<usize> = None;
            let mut flush = |from: usize, to: usize, written: &mut u64| {
                out.push_quads(which, from as u64, &bytes[from..to]);
                *written += (to - from) as u64;
            };
            for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
                let start = i * CHUNK;
                // A chunk past the old end, or a different length, counts as changed.
                if self.last.get(start..start + chunk.len()) != Some(chunk) {
                    run.get_or_insert(start);
                } else if let Some(from) = run.take() {
                    flush(from, start, &mut self.written);
                }
            }
            if let Some(from) = run {
                flush(from, bytes.len(), &mut self.written);
            }
        }
        self.last.clear();
        self.last.extend_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_list_has_no_gpu_types() {
        let src = include_str!("draw_list.rs");
        for name in [concat!("wg", "pu"), concat!("obj", "c2")] {
            assert!(!src.contains(name), "draw_list.rs names {name}");
        }
    }

    fn offsets(out: &Uploads) -> Vec<(u64, usize)> {
        out.buffers
            .iter()
            .filter_map(|w| match w {
                BufferWrite::Quads { offset, bytes, .. } => Some((*offset, bytes.len())),
                BufferWrite::Grow { .. } => None,
            })
            .collect()
    }

    #[test]
    fn a_shadow_writes_only_changed_chunks() {
        let mut s = Shadow::new(QuadBuf::Under);
        let mut out = Uploads::default();
        let mut bytes = vec![1u8; 3 * CHUNK + 10];
        s.write(&bytes, &mut out);
        assert_eq!(out.buffers.first(), Some(&BufferWrite::Grow { which: QuadBuf::Under, size: 4 * CHUNK as u64 }));
        assert_eq!(offsets(&out), [(0, bytes.len())]);
        out.reset();
        s.write(&bytes, &mut out);
        assert!(out.buffers.is_empty(), "the same bytes wrote {out:?}");
        // Chunks 0 and 2 change: two writes; chunk 3 (the short tail) is the same.
        bytes[5] = 2;
        bytes[2 * CHUNK + 1] = 2;
        s.write(&bytes, &mut out);
        assert_eq!(offsets(&out), [(0, CHUNK), (2 * CHUNK as u64, CHUNK)]);
        assert_eq!(s.written, (bytes.len() + 2 * CHUNK) as u64);
    }

    #[test]
    fn a_shadow_keeps_its_bytes_over_an_empty_frame() {
        let mut s = Shadow::new(QuadBuf::Over);
        let mut out = Uploads::default();
        s.write(&[7; 100], &mut out);
        out.reset();
        s.write(&[], &mut out);
        s.write(&[7; 100], &mut out);
        assert!(out.buffers.is_empty());
        s.forget();
        s.write(&[7; 100], &mut out);
        assert_eq!(offsets(&out), [(0, 100)]);
    }

    #[test]
    fn a_longer_list_writes_its_new_tail() {
        let mut s = Shadow::new(QuadBuf::Pops);
        let mut out = Uploads::default();
        s.write(&[1; 100], &mut out);
        out.reset();
        let mut more = vec![1u8; 200];
        more[150] = 3;
        s.write(&more, &mut out);
        // The first chunk is one chunk of a different length: written whole.
        assert_eq!(offsets(&out), [(0, 200)]);
    }

    #[test]
    fn uploads_reuse_their_byte_buffers() {
        let mut s = Shadow::new(QuadBuf::Under);
        let mut out = Uploads::default();
        s.write(&[1; 100], &mut out);
        let first = out.bytes.as_ptr();
        out.reset();
        s.write(&[2; 100], &mut out);
        let BufferWrite::Quads { bytes, .. } = &out.buffers[0] else { panic!("{out:?}") };
        assert_eq!((out.bytes.as_ptr(), out.bytes_of(bytes)), (first, &[2u8; 100][..]), "the second frame's write took a new buffer");
    }

    /// A full redraw past the old 8 MiB cap, and more writes a frame than the old 32 spares,
    /// reuse their storage frame after frame.
    #[test]
    fn steady_big_frames_reuse_their_buffers() {
        let mut s = Shadow::new(QuadBuf::Under);
        let mut out = Uploads::default();
        let big = vec![1u8; 12 << 20];
        let mut frame = || {
            s.forget();
            s.write(&big, &mut out);
            for i in 0..64 {
                out.push_quads(QuadBuf::Over, i * 8, &[0; 8]);
            }
            out.reset();
        };
        frame();
        frame();
        for i in 0..10 {
            let ((), allocs) = crate::render_fx::counting::count(&mut frame);
            assert_eq!(allocs, 0, "steady frame {i} allocated");
        }
    }

    /// Frames of varied write sizes in a changing order: what is kept stays near the real need
    /// (under 1.5 times the biggest frame's bytes), and steady frames allocate nothing.
    #[test]
    fn mixed_frames_keep_about_what_they_need() {
        let mut out = Uploads::default();
        let sizes: Vec<usize> = [12 << 20, 1 << 20, 3 << 19].into_iter().chain((0..64).map(|i| 8 + i * 40)).collect();
        let most: usize = sizes.iter().sum();
        let src = vec![5u8; 12 << 20];
        let mut order = sizes.clone();
        for f in 0..200usize {
            // A different order (and one write left out) every frame.
            let len = order.len();
            order.rotate_left(f % len);
            for (i, &n) in order.iter().enumerate().filter(|(i, _)| *i != f % 7) {
                out.push_quads(QuadBuf::Under, i as u64, &src[..n]);
            }
            out.reset();
            assert!(out.bytes.capacity() * 2 <= most * 3, "frame {f} kept {} bytes for {most}", out.bytes.capacity());
        }
        let mut frame = || {
            for (i, &n) in order.iter().enumerate() {
                out.push_quads(QuadBuf::Under, i as u64, &src[..n]);
            }
            out.reset();
        };
        // The whole list is one write more than any frame above: the first one grows to it.
        frame();
        for i in 0..10 {
            let ((), allocs) = crate::render_fx::counting::count(&mut frame);
            assert_eq!(allocs, 0, "steady frame {i} allocated");
        }
    }

    /// After one very large frame, small frames give its memory back within the decay window.
    #[test]
    fn a_burst_is_let_go_after_the_decay_window() {
        let mut s = Shadow::new(QuadBuf::Under);
        let mut out = Uploads::default();
        s.write(&vec![1u8; 24 << 20], &mut out);
        for i in 0..64 {
            out.push_quads(QuadBuf::Over, i * 8, &[0; 8]);
        }
        out.reset();
        for i in 0..glyphon::DECAY_FRAMES {
            s.write(&[i as u8; 100], &mut out);
            out.reset();
        }
        assert!(out.bytes.capacity() <= 4096, "kept {} bytes", out.bytes.capacity());
    }
}
