//! A render target with no window: for tests, tools and benchmarks.

use crate::gpu::Gpu;
use crate::{Target, TargetFormat};
use kiln_alloc::Scope;

/// An offscreen picture the GPU draws into, whose pixels can be read back.
///
/// The format is `Rgba8UnormSrgb`: draws use linear colours and the GPU
/// encodes them to sRGB bytes, exactly as for a window (D14, D25).
pub struct Offscreen {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// Where pixels are copied to be read on the CPU.
    readback: wgpu::Buffer,
    width: u32,
    height: u32,
    /// Bytes per row in `readback`: the GPU requires a multiple of 256.
    padded_row: u32,
}

impl std::fmt::Debug for Offscreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offscreen")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

impl Offscreen {
    /// A `width` × `height` target.
    ///
    /// # Panics
    /// If either size is 0 or above the GPU's limit (16,384 on most).
    #[must_use]
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Offscreen {
        assert!(
            width > 0 && height > 0,
            "an offscreen target can't be empty"
        );
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kiln offscreen"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let padded_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kiln offscreen readback"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Offscreen {
            texture,
            view,
            readback,
            width,
            height,
            padded_row,
        }
    }

    /// Where to draw.
    #[must_use]
    pub fn target(&self) -> Target<'_> {
        Target {
            view: &self.view,
            resolve: None,
            depth: None,
            format: TargetFormat::color_only(FORMAT),
            width: self.width,
            height: self.height,
        }
    }

    /// The format to build pipelines for.
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        TargetFormat::color_only(FORMAT)
    }

    /// Width and height in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Copies the picture into `out`, replacing its contents: `width ×
    /// height` pixels, 4 bytes each (red, green, blue, alpha; sRGB-encoded),
    /// row by row from the top. Waits for the GPU to finish drawing first,
    /// so it is slow: for tests and screenshots, not every frame.
    ///
    /// # Panics
    /// If the GPU is lost while reading.
    pub fn read_pixels(&self, gpu: &Gpu, out: &mut Vec<u8>) {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        gpu.queue.submit([encoder.finish()]);
        self.readback.map_async(wgpu::MapMode::Read, .., |r| {
            r.expect("couldn't map the readback buffer");
        });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the GPU was lost while reading pixels");
        {
            let mapped = self
                .readback
                .get_mapped_range(..)
                .expect("the readback buffer isn't mapped");
            let row = self.width as usize * 4;
            out.clear();
            out.reserve(row * self.height as usize);
            for y in 0..self.height as usize {
                let start = y * self.padded_row as usize;
                out.extend_from_slice(&mapped[start..start + row]);
            }
        }
        self.readback.unmap();
    }
}
