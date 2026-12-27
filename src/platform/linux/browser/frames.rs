//! Page-frame memfd receiver for Linux browser views.
//!
//! Each helper view owns two ping-pong memfds (`slot` 0 and 1). We map each fd with
//! `termurion_web_ipc::map_frame` (`F_SEAL_SHRINK`) and copy pixel bytes strictly through
//! `FrameMapping`'s atomic copy methods, never taking a Rust `&[u8]` over shared writable pages.

use std::os::fd::BorrowedFd;
use std::sync::Arc;

use termurion_web_ipc::FrameMapping;

use crate::layout::Rect;
use crate::scene::ImageQuad;

struct FrameSlot {
    mapping: FrameMapping,
    w: u32,
    h: u32,
    stride: u32,
}

#[derive(Clone)]
pub(crate) struct LatestFrame {
    pub seq: u64,
    pub w: u32,
    pub h: u32,
    pub pixels: Arc<Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct ViewFrames {
    slots: [Option<FrameSlot>; 2],
    latest: Option<LatestFrame>,
    seq: u64,
    dirty: bool,
}

impl ViewFrames {
    /// Maps (when `fd` is `Some`) and copies the damaged rectangle into the view's latest RGBA
    /// buffer. Drops malformed, oversized, or truncated frames with one `dlog!` line and zero
    /// texture corruption.
    pub(crate) fn apply_frame(
        &mut self,
        view: u64,
        slot: u8,
        w: u32,
        h: u32,
        stride: u32,
        dirty: [u32; 4],
        fd: Option<BorrowedFd<'_>>,
    ) -> bool {
        if w == 0
            || h == 0
            || w > termurion_web_ipc::msg::MAX_DIMENSION
            || h > termurion_web_ipc::msg::MAX_DIMENSION
        {
            crate::dlog!("web frame dropped: view {} bad bounds", view);
            return false;
        }
        let Some(row_bytes) = w.checked_mul(4) else {
            crate::dlog!("web frame dropped: view {} row overflow", view);
            return false;
        };
        if slot >= 2 || stride < row_bytes {
            crate::dlog!("web frame dropped: view {} bad stride or slot", view);
            return false;
        }
        let Some(buf_len) = (stride as usize).checked_mul(h as usize) else {
            crate::dlog!("web frame dropped: view {} byte overflow", view);
            return false;
        };
        let Some(dst_len) = (row_bytes as usize).checked_mul(h as usize) else {
            crate::dlog!("web frame dropped: view {} pixel overflow", view);
            return false;
        };
        let idx = slot as usize;
        let new_slot = if let Some(fd) = fd {
            match termurion_web_ipc::map_frame(fd, buf_len) {
                Ok(mapping) => Some(FrameSlot { mapping, w, h, stride }),
                Err(_) => {
                    crate::dlog!("web frame dropped: view {} unmapped", view);
                    return false;
                }
            }
        } else {
            let valid = self.slots[idx].as_ref().is_some_and(|s| {
                s.w == w && s.h == h && s.stride == stride && s.mapping.len() >= buf_len
            });
            if !valid {
                crate::dlog!("web frame dropped: view {} missing slot", view);
                return false;
            }
            None
        };

        let slot_ref = new_slot.as_ref().or(self.slots[idx].as_ref());
        let Some(slot_ref) = slot_ref else {
            crate::dlog!("web frame dropped: view {} no slot", view);
            return false;
        };

        let same_size = self.latest.as_ref().is_some_and(|l| l.w == w && l.h == h);
        let mut next_pixels = if same_size {
            Arc::clone(&self.latest.as_ref().unwrap().pixels)
        } else {
            Arc::new(vec![0u8; dst_len])
        };

        let dst_buf = Arc::make_mut(&mut next_pixels);
        let (dx, dy, dw, dh) = if same_size {
            let x0 = dirty[0].min(w);
            let y0 = dirty[1].min(h);
            let x1 = dirty[0].saturating_add(dirty[2]).min(w);
            let y1 = dirty[1].saturating_add(dirty[3]).min(h);
            (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
        } else {
            (0, 0, w, h)
        };

        if dw > 0 && dh > 0 {
            if dx == 0 && dw == w && dy == 0 && dh == h && stride == row_bytes {
                if !slot_ref.mapping.copy_range(0, dst_buf) {
                    crate::dlog!("web frame dropped: view {} short read", view);
                    return false;
                }
            } else {
                let row_span = (dw as usize) * 4;
                let x_off = (dx as usize) * 4;
                for row in dy..(dy + dh) {
                    let src_off = (row as usize) * (stride as usize) + x_off;
                    let dst_off = (row as usize) * (row_bytes as usize) + x_off;
                    if !slot_ref.mapping.copy_range(src_off, &mut dst_buf[dst_off..dst_off + row_span]) {
                        crate::dlog!("web frame dropped: view {} short row", view);
                        return false;
                    }
                }
            }
        }

        if let Some(s) = new_slot {
            self.slots[idx] = Some(s);
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        self.latest = Some(LatestFrame { seq: self.seq, w, h, pixels: next_pixels });
        self.dirty = true;
        true
    }

    pub(crate) fn current(&self) -> Option<&LatestFrame> {
        self.latest.as_ref()
    }

    /// How many frames were applied: a count that moves only when the view drew.
    pub(crate) fn seq(&self) -> u64 {
        self.seq
    }

    pub(crate) fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    pub(crate) fn frame_quad(&self, view: u64, rect: Rect) -> Option<ImageQuad> {
        let latest = self.latest.as_ref()?;
        if latest.w == 0 || latest.h == 0 || latest.pixels.is_empty() {
            return None;
        }
        let id_bits = view & !crate::platform::browser::STREAM_IMAGE_TAG;
        Some(ImageQuad {
            rect: Rect { h: drawn_height(rect.w, rect.h, (latest.w, latest.h)), ..rect },
            uv: [0.0, 0.0, 1.0, 1.0],
            key: (crate::platform::browser::STREAM_IMAGE_TAG | id_bits, latest.seq as usize),
            pixels: Arc::clone(&latest.pixels),
            size: (latest.w, latest.h),
            repeat: false,
        })
    }
}

/// How tall a frame is drawn in a box. A frame at the row cap was cut from a taller view: it keeps its
/// shape, so a pointer lands where the page draws. Any other fills the box.
pub(crate) fn drawn_height(box_w: f32, box_h: f32, (w, h): (u32, u32)) -> f32 {
    if w == 0 || h < termurion_web_ipc::max_rows(w) {
        return box_h;
    }
    box_h.min(box_w * h as f32 / w as f32)
}
