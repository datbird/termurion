use crate::{Cache, Resolution};
use std::{mem, slice};
use wgpu::{BindGroup, Buffer, BufferDescriptor, BufferUsages, Device, Queue};

/// The viewport uniform (`Params` in both shaders). Termurion patch 9: moved here from the crate
/// root, which no longer names a GPU type.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Params {
    pub(crate) screen_resolution: Resolution,
    /// Termurion patch 11: the display's peak over SDR white; the boost never passes it.
    pub(crate) headroom: f32,
    /// Termurion patch 11: `PARAMS_OUTPUT_P3`.
    pub(crate) flags: u32,
}

/// Controls the visible area of all text for a given renderer. Any text outside of the visible
/// area will be clipped.
///
/// Many projects will only ever need a single `Viewport`, but it is possible to create multiple
/// `Viewport`s if you want to render text to specific areas within a window (without having to)
/// bound each `TextArea`).
#[derive(Debug)]
pub struct Viewport {
    params: Params,
    params_buffer: Buffer,
    pub(crate) bind_group: BindGroup,
}

impl Viewport {
    /// Creates a new `Viewport` with the given `device` and `cache`.
    pub fn new(device: &Device, cache: &Cache) -> Self {
        let params = Params {
            screen_resolution: Resolution {
                width: 0,
                height: 0,
            },
            headroom: 1.0,
            flags: 0,
        };

        let params_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("glyphon params"),
            size: mem::size_of::<Params>() as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = cache.create_uniforms_bind_group(device, &params_buffer);

        Self {
            params,
            params_buffer,
            bind_group,
        }
    }

    /// Updates the `Viewport` with the given `resolution`.
    pub fn update(&mut self, queue: &Queue, resolution: Resolution) {
        if self.params.screen_resolution != resolution {
            self.params.screen_resolution = resolution;
            self.write(queue);
        }
    }

    /// Termurion patch 11: sets what the HDR boost may reach and whether the target is read as
    /// Display P3. A viewport starts at headroom 1.0 and sRGB, which draw as before.
    pub fn update_hdr(&mut self, queue: &Queue, headroom: f32, output_p3: bool) {
        let headroom = if headroom.is_finite() { headroom.max(1.0) } else { 1.0 };
        let flags = if output_p3 { crate::PARAMS_OUTPUT_P3 } else { 0 };
        if self.params.headroom != headroom || self.params.flags != flags {
            self.params.headroom = headroom;
            self.params.flags = flags;
            self.write(queue);
        }
    }

    fn write(&self, queue: &Queue) {
        queue.write_buffer(&self.params_buffer, 0, unsafe {
            slice::from_raw_parts(&self.params as *const Params as *const u8, mem::size_of::<Params>())
        });
    }

    /// Returns the current resolution of the `Viewport`.
    pub fn resolution(&self) -> Resolution {
        self.params.screen_resolution
    }
}
