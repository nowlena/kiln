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
//! - [`SceneTargets`] (Phase 10, D78): the HDR colour and depth images a
//!   3D scene is drawn into (MSAA 4× by default), and the tonemap pass
//!   that brings it to the screen. The runtime owns one for a game (D82).
//! - [`MeshData`], [`Instances`] and [`MeshRenderer`] (Phase 10,
//!   D74–D76): meshes in shared GPU buffers, instances as 48-byte records
//!   that stay on the GPU and are sent only when changed, a compute pass
//!   that culls them, and one indirect draw for all of it. Handles
//!   ([`MeshHandle`], [`InstanceHandle`]) come from `kiln-core`.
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
//! 3D, headless (a game gets the scene pass from the runtime instead):
//!
//! ```no_run
//! use kiln_math::{Color, LinearRgba, Mat4, Vec3};
//! use kiln_render::{
//!     FrameEncoder, Gpu, Instance, Instances, Material, Materials, MeshData, MeshRenderer,
//!     Meshes, Offscreen, SceneTargets, Textures,
//! };
//! // The game's meshes, materials and instances: plain memory, no GPU
//! // (D83, D90).
//! let mut materials = Materials::new();
//! let shiny = materials.add(Material::color(LinearRgba::WHITE));
//! let mut meshes = Meshes::new();
//! let cube = meshes.add_with_material(MeshData::cube(), Some(shiny));
//! let mut instances = Instances::new();
//! instances.add(cube, Instance::new(Vec3::ZERO).with_tint(Color::RED));
//!
//! let gpu = Gpu::headless()?;
//! let target = Offscreen::new(&gpu, 256, 256);
//! let mut scene = SceneTargets::new(&gpu, target.format(), true);
//! scene.resize(&gpu, 256, 256);
//! let mut renderer = MeshRenderer::new(&gpu, scene.format());
//! // The textures materials sample (the asset store fills it, D102).
//! let mut textures = Textures::new(&gpu);
//!
//! let proj = Mat4::perspective_infinite_reverse_rh(1.0, 1.0, 0.1);
//! let view_proj = proj * Mat4::look_at_rh(Vec3::new(0.0, 1.0, 4.0), Vec3::ZERO, Vec3::Y);
//! let mut frame = FrameEncoder::new(&gpu, None);
//! // Before the pass: send what changed, cull on the GPU (D81).
//! renderer.prepare(&mut frame, &meshes, &materials, &mut textures, &mut instances, &view_proj);
//! {
//!     let mut pass = frame.pass(scene.target(), Some(LinearRgba::BLACK), "scene");
//!     renderer.draw(&mut pass);
//! }
//! {
//!     let mut pass = frame.pass(target.target(), None, "tonemap");
//!     scene.tonemap(&mut pass);
//! }
//! frame.submit();
//! # Ok::<(), kiln_render::RenderError>(())
//! ```
//!
//! ## Still to come
//! - Materials and textures (Phases 11, 16); lighting and shadows
//!   (Phase 16); instances interpolated on the GPU (Phase 12)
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
// Unit tests count their own thread's allocations (`thread_stats`), which
// needs the counting allocator in the test program.
#[cfg(test)]
#[global_allocator]
static COUNTING: kiln_alloc::CountingAlloc = kiln_alloc::CountingAlloc;

/// Unit tests that open a GPU take this first: one GPU at a time, and
/// the test's name written to stderr before it starts, past the test
/// framework's capture, so a crash in the driver names its test. CI saw
/// these tests die of a segfault on llvmpipe (never reproduced in 240
/// runs here, on 1–8 cores); several devices open at once on parallel
/// threads is the shape `tests/gpu.rs` stopped using for that reason.
#[cfg(test)]
pub(crate) fn gpu_test(name: &str) -> std::sync::MutexGuard<'static, ()> {
    use std::io::Write as _;
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // A failed test poisons the lock; the next one may still run.
    let guard = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = writeln!(std::io::stderr(), "kiln-render gpu unit test: {name}");
    guard
}
mod canvas;
mod frame;
mod gpu;
mod instances;
mod lines3d;
mod material;
mod mesh;
mod meshes;
mod offscreen;
mod ranges;
mod scene;
mod shader;
mod spleen;
mod surface;
mod textures;
mod timer;
mod triangles;
mod upload;

pub use camera::Camera;
pub use canvas::{Canvas, CanvasRenderer, GLYPH_ADVANCE, GLYPH_HEIGHT, LINE_HEIGHT};
pub use frame::{Blend, DrawCounts, FrameEncoder, Pass};
pub use gpu::{DeviceType, Gpu, GpuInfo};
pub use instances::{Effects, Instance, InstanceHandle, InstanceRun, Instances};
pub use lines3d::{LineRenderer, Lines3d};
pub use material::{AlphaMode, Material, MaterialHandle, MaterialTag, Materials, SamplerKey, Wrap};
pub use mesh::{Mesh, MeshData, MeshHandle, Meshes, Vertex};
pub use meshes::{Light, MeshRenderer, MeshStats};
pub use offscreen::Offscreen;
pub use scene::{SceneTargets, Tonemap};
pub use surface::{Acquired, PresentMode, Surface, SurfaceSettings};
pub use textures::{PendingTexture, Texture, TextureHandle, TextureLoader, Textures};
pub use timer::{GpuFrameTime, GpuTimer, MAX_TIMED_PASSES};
pub use triangles::{Triangle, TriangleRenderer};

use std::fmt;

/// What kind of target a pipeline draws into: its pixel format, whether it
/// has a depth buffer, and how many samples each pixel has (MSAA). A
/// renderer is built for one of these and can only draw into targets that
/// match (D82).
///
/// A game meets two: the *screen* format (the window's image, no depth)
/// and the *scene* format (HDR colour with depth, [`SceneTargets`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetFormat {
    pub(crate) color: wgpu::TextureFormat,
    pub(crate) depth: bool,
    pub(crate) samples: u32,
}

/// The depth buffer's format (D78): 32-bit float, used reversed (D5).
pub(crate) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// How a pipeline uses the depth buffer, where the target has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DepthUse {
    /// Solid things: hidden behind nearer ones, and hiding farther ones.
    TestAndWrite,
    /// See-through or soft-edged things (lines): hidden behind nearer
    /// solid things, but hiding nothing.
    Test,
    /// 2D: always on top.
    Ignore,
}

impl TargetFormat {
    /// A plain colour target: no depth, one sample.
    pub(crate) const fn color_only(color: wgpu::TextureFormat) -> TargetFormat {
        TargetFormat {
            color,
            depth: false,
            samples: 1,
        }
    }

    /// Whether targets of this format have a depth buffer.
    #[must_use]
    pub fn has_depth(self) -> bool {
        self.depth
    }

    /// Samples per pixel: 1, or 4 with MSAA.
    #[must_use]
    pub fn samples(self) -> u32 {
        self.samples
    }

    /// The pipeline's depth state for this target: `None` without a depth
    /// buffer. Reversed depth (D5): nearer is *greater*.
    pub(crate) fn depth_state(self, depth: DepthUse) -> Option<wgpu::DepthStencilState> {
        self.depth.then(|| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth == DepthUse::TestAndWrite),
            depth_compare: Some(match depth {
                DepthUse::TestAndWrite | DepthUse::Test => wgpu::CompareFunction::GreaterEqual,
                DepthUse::Ignore => wgpu::CompareFunction::Always,
            }),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        })
    }

    /// The pipeline's multisample state for this target.
    pub(crate) fn multisample(self) -> wgpu::MultisampleState {
        wgpu::MultisampleState {
            count: self.samples,
            ..Default::default()
        }
    }
}

/// Something to draw into this frame: a window's held buffer
/// ([`Surface::target`]), an [`Offscreen`] picture, or the scene's HDR
/// target ([`SceneTargets::target`]). Borrowed for one frame.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub(crate) view: &'a wgpu::TextureView,
    /// With MSAA: where the samples are averaged into when the pass ends.
    pub(crate) resolve: Option<&'a wgpu::TextureView>,
    pub(crate) depth: Option<&'a wgpu::TextureView>,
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
