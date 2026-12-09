//! # kiln-render (Phases 4, 5, 10, 16: the GPU renderer)
//!
//! Owns everything GPU: the device, the window surface, pipelines, GPU
//! buffers and textures. Built on wgpu (Vulkan and DirectX 12; shaders in
//! WGSL), decided in docs/DECISIONS.md D21 and D27.
//!
//! ## What is here
//! - [`Gpu`]: the instance, adapter, device and queue. [`Gpu::headless`]
//!   for tests and tools, [`Gpu::with_window`] for a game.
//! - [`Surface`]: a window's screen buffers. Configure, resize, acquire the
//!   next buffer *right after presenting* (D25), present.
//! - [`Offscreen`]: a target with no window, whose pixels can be read back,
//!   so tests render headless.
//! - [`FrameEncoder`] and [`Pass`]: a frame's GPU work. Renderers record
//!   into passes; the frame is submitted once.
//! - [`Canvas`] and [`CanvasRenderer`] (Phase 5): rects, lines and text in
//!   pixel coordinates, all in one instanced draw (D37). Text uses the
//!   built-in Spleen 5×8 font (D39).
//! - [`Lines3d`] and [`LineRenderer`] (Phase 5): world-space lines drawn
//!   through a camera, a fixed number of pixels wide.
//! - [`TriangleRenderer`]: Phase 4's instanced triangles.
//! - [`GpuTimer`]: GPU time per pass, on the trace's "GPU" track (D41).
//! - [`Camera`] (Phase 6): a first-person camera (position, yaw, pitch,
//!   field of view) giving the view and projection matrices.
//! - Device loss (D46): [`Gpu::is_lost`] turns true when the driver drops
//!   the GPU; `kiln-platform` then rebuilds the GPU, the surface and every
//!   renderer. [`Gpu::simulate_loss`] tests that. A wgpu error that nothing
//!   caught (a kiln bug) panics in debug builds and is reported in release.
//!
//! Shaders are `.wgsl` files in `src/shaders/`, built in, and reloaded
//! while the program runs when they change on disk (D40).
//!
//! A frame, headless:
//!
//! ```no_run
//! use kiln_math::{Color, LinearRgba, Vec2};
//! use kiln_render::{Canvas, CanvasRenderer, FrameEncoder, Gpu, Offscreen};
//! let gpu = Gpu::headless()?;
//! let target = Offscreen::new(&gpu, 256, 256);
//! let mut renderer = CanvasRenderer::new(&gpu, target.format(), 1000);
//! let mut canvas = Canvas::new();
//! canvas.rect(Vec2::new(8.0, 8.0), Vec2::new(64.0, 32.0), Color::RED);
//! canvas.text(Vec2::new(8.0, 48.0), 2, Color::WHITE, "hello");
//!
//! let mut frame = FrameEncoder::new(&gpu, None);
//! {
//!     let mut pass = frame.pass(target.target(), Some(LinearRgba::BLACK), "2d");
//!     renderer.draw(&mut pass, &canvas);
//! }
//! frame.submit();
//! let mut pixels = Vec::new();
//! target.read_pixels(&gpu, &mut pixels);
//! # Ok::<(), kiln_render::RenderError>(())
//! ```
//!
//! ## Still to come
//! - A depth buffer, meshes, materials and instances behind handles;
//!   culling, sorting and batched submission (Phase 10); lighting and
//!   shadows (Phase 16)
//!
//! ## Rules for this crate
//! - **It never imports winit.** A window arrives as anything with raw
//!   window handles, so the renderer also runs with no window at all (D27).
//! - **No wgpu type appears in the public API.** Games, the overlay and the
//!   runtime hold kiln types ([`Target`], [`TargetFormat`], [`Pass`], ...);
//!   only this crate talks to wgpu. That keeps the renderer replaceable and
//!   games quick to compile (D28).
//! - **Batch draws:** instancing, render bundles or indirect draws, never
//!   one `draw` per object in a loop. A draw call costs about 0.15 µs of CPU
//!   in wgpu (D21).
//! - **GPU-side structs are separate `#[repr(C)]` types** turned into bytes
//!   with `bytemuck`; kiln-math's types stay as they are (D14, D27).
//! - **Lighting maths is linear `f32`**, converted to sRGB once, by the
//!   target's `*Srgb` format (D14). Colours arrive as sRGB bytes
//!   (`Color`) and are decoded in the shaders (D38).
//! - **Uploads go through a reused staging belt** (D37), into buffers
//!   filled front to back each frame.
//! - kiln's own code allocates nothing per frame; every call into wgpu runs
//!   inside `kiln_alloc::Scope::Renderer`, whose allocations are counted
//!   apart (D22, D34). The shader watcher thread runs in `Scope::Dev`.
//! - Zones: `render::canvas`, `render::lines3d`, `render::triangles` and
//!   `render::submit`; the platform wraps acquire and present in its own.

mod camera;
mod canvas;
mod frame;
mod gpu;
mod lines3d;
mod offscreen;
mod shader;
mod spleen;
mod surface;
mod timer;
mod triangles;
mod upload;

pub use camera::Camera;
pub use canvas::{Canvas, CanvasRenderer, GLYPH_ADVANCE, GLYPH_HEIGHT, LINE_HEIGHT};
pub use frame::{DrawCounts, FrameEncoder, Pass};
pub use gpu::{DeviceType, Gpu, GpuInfo};
pub use lines3d::{LineRenderer, Lines3d};
pub use offscreen::Offscreen;
pub use surface::{Acquired, PresentMode, Surface, SurfaceSettings};
pub use timer::{GpuFrameTime, GpuTimer, MAX_TIMED_PASSES};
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
