use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};

use termurion_web_ipc::{FromHelper, MAX_BLOB, memfd_unsealed, seal_size};

use crate::conn::SendOutcome;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmitPlan {
    pub buf: u8,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub damage: [u32; 4],
    pub attach_fd: bool,
    pub copy_rect: [u32; 4],
}

#[derive(Clone, Copy, Default)]
struct SlotState {
    w: u32,
    h: u32,
    in_flight: bool,
    fd_sent: bool,
    needed_damage: Option<[u32; 4]>,
}

/// Ping-pong frame scheduling state machine: at most 2 frames in flight; incoming damage is merged
/// while both buffers await `FrameAck`, and emitted as soon as an ack frees a slot.
pub struct FrameQueue {
    w: u32,
    h: u32,
    next_buf: usize,
    slots: [SlotState; 2],
    pending_damage: Option<[u32; 4]>,
}

impl FrameQueue {
    pub fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            next_buf: 0,
            slots: [SlotState::default(); 2],
            pending_damage: None,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    #[cfg(test)]
    pub fn in_flight(&self) -> usize {
        self.slots.iter().filter(|s| s.in_flight).count()
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        self.w = w;
        self.h = h;
        if self.pending_damage.is_some() {
            self.pending_damage = Some([0, 0, w, h]);
        }
        for s in &mut self.slots {
            if s.needed_damage.is_some() {
                s.needed_damage = Some([0, 0, w, h]);
            }
        }
    }

    pub fn record_damage(&mut self, rect: [u32; 4]) {
        let clamped = clamp_rect(rect, self.w, self.h);
        if clamped[2] == 0 || clamped[3] == 0 {
            return;
        }
        self.pending_damage = Some(merge_opt(self.pending_damage, clamped));
        for s in &mut self.slots {
            s.needed_damage = Some(merge_opt(s.needed_damage, clamped));
        }
    }

    pub fn mark_acked(&mut self, buf: u8) {
        let idx = usize::from(buf);
        if idx < self.slots.len() {
            self.slots[idx].in_flight = false;
        }
    }

    pub fn invalidate_slot(&mut self, buf: u8) {
        let idx = usize::from(buf);
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.fd_sent = false;
            slot.w = 0;
            slot.h = 0;
        }
    }

    pub fn peek_emit(&self) -> Option<EmitPlan> {
        let raw_damage = self.pending_damage?;
        let mut damage = clamp_rect(raw_damage, self.w, self.h);
        if damage[2] == 0 || damage[3] == 0 {
            return None;
        }
        let stride = self.w.checked_mul(4)?;
        let total_bytes = (stride as usize).checked_mul(self.h as usize)?;
        if total_bytes == 0 || total_bytes > MAX_BLOB {
            return None;
        }

        let idx = if !self.slots[self.next_buf].in_flight {
            self.next_buf
        } else if !self.slots[1 - self.next_buf].in_flight {
            1 - self.next_buf
        } else {
            return None;
        };

        let slot = &self.slots[idx];
        let resized = slot.w != self.w || slot.h != self.h || !slot.fd_sent;
        if resized {
            damage = [0, 0, self.w, self.h];
        }
        let copy_rect = if resized || slot.w == 0 {
            [0, 0, self.w, self.h]
        } else {
            clamp_rect(slot.needed_damage.unwrap_or(damage), self.w, self.h)
        };

        Some(EmitPlan {
            buf: idx as u8,
            w: self.w,
            h: self.h,
            stride,
            damage,
            attach_fd: resized,
            copy_rect,
        })
    }

    pub fn commit_emit(&mut self, plan: &EmitPlan) {
        let idx = usize::from(plan.buf);
        if idx >= self.slots.len() {
            return;
        }
        let slot = &mut self.slots[idx];
        slot.w = plan.w;
        slot.h = plan.h;
        slot.in_flight = true;
        slot.fd_sent = true;
        slot.needed_damage = None;
        self.pending_damage = None;
        self.next_buf = 1 - idx;
    }

    #[cfg(test)]
    pub fn pending_damage(&self) -> Option<[u32; 4]> {
        self.pending_damage
    }

    #[cfg(test)]
    pub fn slot_fd_sent(&self, buf: usize) -> bool {
        self.slots[buf].fd_sent
    }

    #[cfg(test)]
    pub fn push_damage(&mut self, rect: [u32; 4]) -> Option<EmitPlan> {
        self.record_damage(rect);
        let plan = self.peek_emit()?;
        self.commit_emit(&plan);
        Some(plan)
    }

    #[cfg(test)]
    pub fn ack(&mut self, buf: u8) -> Option<EmitPlan> {
        self.mark_acked(buf);
        let plan = self.peek_emit()?;
        self.commit_emit(&plan);
        Some(plan)
    }
}

fn clamp_rect(r: [u32; 4], w: u32, h: u32) -> [u32; 4] {
    let x0 = r[0].min(w);
    let y0 = r[1].min(h);
    let x1 = r[0].saturating_add(r[2]).min(w);
    let y1 = r[1].saturating_add(r[3]).min(h);
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

fn merge_opt(cur: Option<[u32; 4]>, add: [u32; 4]) -> [u32; 4] {
    match cur {
        None => add,
        Some(a) => {
            let x0 = a[0].min(add[0]);
            let y0 = a[1].min(add[1]);
            let x1 = a[0].saturating_add(a[2]).max(add[0].saturating_add(add[2]));
            let y1 = a[1].saturating_add(a[3]).max(add[1].saturating_add(add[3]));
            [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
        }
    }
}

struct MemSlot {
    fd: OwnedFd,
    ptr: *mut u8,
    len: usize,
    w: u32,
    h: u32,
}

impl Drop for MemSlot {
    fn drop(&mut self) {
        if self.len > 0 && !self.ptr.is_null() {
            unsafe {
                let _ = libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
        }
    }
}

impl MemSlot {
    fn create(w: u32, h: u32) -> io::Result<Self> {
        let stride = w.checked_mul(4).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "stride overflow"))?;
        let len = (stride as usize)
            .checked_mul(h as usize)
            .filter(|&n| n > 0 && n <= MAX_BLOB)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame size invalid"))?;
        let fd = memfd_unsealed("termurion-frame", len)?;
        seal_size(fd.as_fd())?;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd,
            ptr: ptr as *mut u8,
            len,
            w,
            h,
        })
    }
}

pub struct FrameBuffers {
    view_id: u64,
    queue: FrameQueue,
    slots: [Option<MemSlot>; 2],
}

impl FrameBuffers {
    pub fn new(view_id: u64, w: u32, h: u32) -> Self {
        Self {
            view_id,
            queue: FrameQueue::new(w, h),
            slots: [None, None],
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.queue.size()
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        self.queue.resize(w, h);
    }

    pub fn on_damage<F>(&mut self, surface: &cairo::Surface, rect: [u32; 4], mut emit: F)
    where
        F: FnMut(&FromHelper, Option<BorrowedFd<'_>>) -> SendOutcome,
    {
        self.queue.record_damage(rect);
        if let Some(plan) = self.queue.peek_emit() {
            self.realize_and_emit(surface, plan, &mut emit);
        }
    }

    pub fn on_ack<F>(&mut self, buf: u8, surface: Option<&cairo::Surface>, mut emit: F)
    where
        F: FnMut(&FromHelper, Option<BorrowedFd<'_>>) -> SendOutcome,
    {
        self.queue.mark_acked(buf);
        let Some(surf) = surface else {
            return;
        };
        if let Some(plan) = self.queue.peek_emit() {
            self.realize_and_emit(surf, plan, &mut emit);
        }
    }

    fn realize_and_emit<F>(&mut self, surface: &cairo::Surface, plan: EmitPlan, emit: &mut F)
    where
        F: FnMut(&FromHelper, Option<BorrowedFd<'_>>) -> SendOutcome,
    {
        let idx = usize::from(plan.buf);
        let need_new = self.slots[idx]
            .as_ref()
            .is_none_or(|s| s.w != plan.w || s.h != plan.h);
        if need_new {
            self.slots[idx] = None;
            self.queue.invalidate_slot(plan.buf);
            match MemSlot::create(plan.w, plan.h) {
                Ok(slot) => self.slots[idx] = Some(slot),
                Err(_) => return,
            }
        }
        let Some(slot) = self.slots[idx].as_ref() else {
            return;
        };
        if copy_surface_rect(surface, plan.copy_rect, slot.ptr, plan.w, plan.h).is_err() {
            return;
        }
        let msg = FromHelper::Frame {
            view: self.view_id,
            buf: plan.buf,
            w: plan.w,
            h: plan.h,
            stride: plan.stride,
            damage: plan.damage,
        };
        let fd = if plan.attach_fd {
            Some(slot.fd.as_fd())
        } else {
            None
        };
        if emit(&msg, fd) == SendOutcome::Ok {
            self.queue.commit_emit(&plan);
        }
    }
}

fn copy_surface_rect(
    surface: &cairo::Surface,
    rect: [u32; 4],
    dst_ptr: *mut u8,
    dst_w: u32,
    dst_h: u32,
) -> Result<(), ()> {
    let [rx, ry, rw, rh] = clamp_rect(rect, dst_w, dst_h);
    if rw == 0 || rh == 0 {
        return Ok(());
    }
    let mut scratch = cairo::ImageSurface::create(cairo::Format::ARgb32, rw as i32, rh as i32)
        .map_err(|_| ())?;
    {
        let cr = cairo::Context::new(&scratch).map_err(|_| ())?;
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_surface(surface, -(rx as f64), -(ry as f64)).map_err(|_| ())?;
        cr.paint().map_err(|_| ())?;
    }
    scratch.flush();
    let src_stride = scratch.stride() as usize;
    let data = scratch.data().map_err(|_| ())?;
    let dst_stride = (dst_w as usize) * 4;
    let row_bytes = (rw as usize) * 4;
    if src_stride < row_bytes {
        return Err(());
    }
    for y in 0..(rh as usize) {
        let src_off = y * src_stride;
        let dst_off = ((ry as usize) + y) * dst_stride + (rx as usize) * 4;
        let src_row = &data[src_off..src_off + row_bytes];
        let dst_row = unsafe { std::slice::from_raw_parts_mut(dst_ptr.add(dst_off), row_bytes) };
        for (src_px, dst_px) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            let argb = u32::from_ne_bytes([src_px[0], src_px[1], src_px[2], src_px[3]]);
            dst_px[0] = ((argb >> 16) & 0xff) as u8;
            dst_px[1] = ((argb >> 8) & 0xff) as u8;
            dst_px[2] = (argb & 0xff) as u8;
            dst_px[3] = ((argb >> 24) & 0xff) as u8;
        }
    }
    Ok(())
}
