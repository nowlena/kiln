//! # kiln-render (Phases 4, 5, 10, 16: the GPU renderer)
//!
//! Owns everything GPU: the device, the window surface, pipelines, GPU
//! buffers and textures. Built on wgpu (Vulkan and DirectX 12; shaders in
//! WGSL), decided in docs/DECISIONS.md D21 and D27.
//!
//! ## What is here (Phase 4)
//! - [`Gpu`]: the instance, adapter, device and queue. [`Gpu::headless`]
//!   for tests and tools, [`Gpu::with_window`] for a game.
//! - [`Surface`]: a window's screen buffers. Configure, resize, acquire the
//!   next buffer *right after presenting* (D25), present.
//! - [`Offscreen`]: a target with no window, whose pixels can be read back,
//!   so tests render headless.
//! - [`TriangleRenderer`]: one pipeline drawing any number of
//!   [`Triangle`]s in a single instanced draw.
//!
//! A frame, headless:
//!
//! ```no_run
//! use kiln_render::{Gpu, Offscreen, Triangle, TriangleRenderer};
//! let gpu = Gpu::headless()?;
//! let target = Offscreen::new(&gpu, 256, 256);
//! let mut renderer = TriangleRenderer::new(&gpu, target.format(), 1000);
//! let red = Triangle { size: 0.5, color: [1.0, 0.0, 0.0, 1.0], ..Default::default() };
//! renderer.draw(&gpu, target.target(), [0.0, 0.0, 0.0, 1.0], &[red]);
//! let mut pixels = Vec::new();
//! target.read_pixels(&gpu, &mut pixels);
//! # Ok::<(), kiln_render::RenderError>(())
//! ```
//!
//! ## Still to come
//! - 2D commands (Phase 5): batched rects, lines and text, for the overlay
//!   and HUDs; shaders loaded from files and hot-reloaded
//! - `Camera` (Phase 6): position, yaw, pitch, `view()`, `proj(aspect)`
//! - Meshes, materials and instances behind handles; culling, sorting and
//!   batched submission (Phase 10); lighting and shadows (Phase 16)
//!
//! ## Rules for this crate
//! - **It never imports winit.** A window arrives as anything with raw
//!   window handles, so the renderer also runs with no window at all (D27).
//! - **No wgpu type appears in the public API.** Games, the overlay and the
//!   runtime hold kiln types ([`Target`], [`TargetFormat`], ...); only this
//!   crate talks to wgpu. That keeps the renderer replaceable and games
//!   quick to compile (D28).
//! - **Batch draws:** instancing, render bundles or indirect draws, never
//!   one `draw` per object in a loop. A draw call costs about 0.15 µs of CPU
//!   in wgpu (D21).
//! - **GPU-side structs are separate `#[repr(C)]` types** turned into bytes
//!   with `bytemuck`; kiln-math's types stay as they are (D14, D27).
//! - **Lighting maths is linear `f32`**, converted to sRGB once, by the
//!   target's `*Srgb` format (D14).
//! - kiln's own code allocates nothing per frame; every call into wgpu runs
//!   inside `kiln_alloc::Scope::Renderer`, whose allocations are counted
//!   apart (D22, D34).
//! - Zones: `render::encode` and `render::submit`; the platform wraps
//!   acquire and present in its own.

mod gpu;
mod offscreen;
mod surface;
mod triangles;

pub use gpu::{DeviceType, Gpu, GpuInfo};
pub use offscreen::Offscreen;
pub use surface::{Acquired, PresentMode, Surface, SurfaceSettings};
pub use triangles::{Triangle, TriangleRenderer};

use std::fmt;

/// The pixel format of a target. Pipelines are built for one format and
/// can only draw into targets of that format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetFormat(pub(crate) wgpu::TextureFormat);

/// Something to draw into this frame: a window's held buffer
/// ([`Surface::target`]) or an [`Offscreen`] picture. Borrowed for one
/// frame.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub(crate) view: &'a wgpu::TextureView,
    pub(crate) format: TargetFormat,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Target<'_> {
    /// Width and height in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Its pixel format.
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        self.format
    }
}

/// Why the GPU couldn't be set up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// No GPU (not even a software one) is available, or none matches the
    /// environment variables.
    NoGpu(String),
    /// A GPU was found but couldn't be opened.
    Device(String),
    /// The window's surface couldn't be created or has no usable format.
    Surface(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::NoGpu(e) => write!(f, "no usable GPU: {e}"),
            RenderError::Device(e) => write!(f, "couldn't open the GPU: {e}"),
            RenderError::Surface(e) => write!(f, "couldn't draw to the window: {e}"),
        }
    }
}

impl std::error::Error for RenderError {}
