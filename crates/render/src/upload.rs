//! Per-frame uploads into reused GPU buffers (D37).
//!
//! A renderer keeps one [`Stream`] per kind of data (instances, uniforms).
//! Each draw copies its bytes to the next free spot in the stream's buffer,
//! through the frame's staging belt, so two draws in one frame never
//! overwrite each other. The spot resets at the start of every frame.

use crate::Gpu;
use crate::frame::Pass;

/// A GPU buffer filled afresh every frame, front to back.
pub(crate) struct Stream {
    label: &'static str,
    usage: wgpu::BufferUsages,
    /// Offsets are rounded up to this (uniform buffers need 256 bytes).
    align: u64,
    pub(crate) buffer: wgpu::Buffer,
    capacity: u64,
    /// Where this frame's next write goes.
    cursor: u64,
    /// The frame the cursor belongs to.
    frame: u64,
}

/// Where [`Stream::push`] put the bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pushed {
    /// Byte offset in [`Stream::buffer`].
    pub offset: u64,
    /// The buffer was replaced by a bigger one: bind groups that name it
    /// must be rebuilt.
    pub grew: bool,
}

impl Stream {
    /// A stream with room for `capacity` bytes (it grows when needed).
    /// `usage` is how the GPU reads it (`VERTEX`, `UNIFORM`, ...).
    pub(crate) fn new(
        gpu: &Gpu,
        label: &'static str,
        usage: wgpu::BufferUsages,
        align: u64,
        capacity: u64,
    ) -> Stream {
        let capacity = capacity.max(256);
        Stream {
            label,
            usage,
            align: align.max(wgpu::COPY_BUFFER_ALIGNMENT),
            buffer: buffer(gpu, label, usage, capacity),
            capacity,
            cursor: 0,
            frame: u64::MAX,
        }
    }

    /// Copies `bytes` (a multiple of 4 long) into the buffer for `pass`'s
    /// frame, recording the copy into the frame's uploads. `room` is how many bytes
    /// the GPU will read from the offset (at least `bytes.len()`; more for a
    /// uniform block whose binding is bigger than the data).
    ///
    /// If the buffer is full it is replaced by one twice as big: draws
    /// already recorded this frame keep the old one (wgpu keeps it alive
    /// until they've run).
    pub(crate) fn push(&mut self, pass: &mut Pass<'_>, bytes: &[u8], room: u64) -> Pushed {
        if pass.frame != self.frame {
            self.frame = pass.frame;
            self.cursor = 0;
        }
        let len = bytes.len() as u64;
        let room = room.max(len);
        let mut offset = self.cursor.next_multiple_of(self.align);
        let mut grew = false;
        if offset + room > self.capacity {
            self.capacity = (offset + room).max(self.capacity * 2).next_power_of_two();
            self.buffer = buffer(pass.gpu, self.label, self.usage, self.capacity);
            offset = 0;
            grew = true;
        }
        if let Some(size) = wgpu::BufferSize::new(len) {
            pass.belt
                .write_buffer(pass.upload, &self.buffer, offset, size)
                .copy_from_slice(bytes);
        }
        self.cursor = offset + room;
        Pushed { offset, grew }
    }

    /// The buffer's size in bytes.
    pub(crate) fn capacity(&self) -> u64 {
        self.capacity
    }
}

fn buffer(gpu: &Gpu, label: &str, usage: wgpu::BufferUsages, size: u64) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
