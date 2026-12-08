//! # kiln-render (Phases 4, 5, 10, 16: the GPU renderer)
//!
//! Owns everything GPU: the device, the window surface, pipelines, GPU
//! buffers and textures. Built on wgpu (Vulkan and DirectX 12; shaders in
//! WGSL), decided in docs/DECISIONS.md D21 and D27.
//!
//! ## What goes here
//! - `Gpu` (instance, adapter, device, queue) and a window `Surface`:
//!   configure, resize, acquire, present (Phase 4)
//! - Offscreen targets, so tests render headless and read pixels back
//! - 2D commands (Phase 5): batched rects, lines and text, for the overlay
//!   and HUDs; shaders loaded from files and hot-reloaded
//! - `Camera` (Phase 6): position, yaw, pitch, `view()`, `proj(aspect)`
//! - Meshes, materials and instances behind handles; culling, sorting and
//!   batched submission (Phase 10); lighting and shadows (Phase 16)
//!
//! ## Rules for this crate
//! - **It never imports winit.** A window arrives as a raw window handle, so
//!   the renderer also runs with no window at all (D27).
//! - **No wgpu type appears in the public API.** Games, the overlay and the
//!   runtime record *commands* and hold *handles*; only this crate talks to
//!   wgpu. That keeps the renderer replaceable and games quick to compile
//!   (D28).
//! - **Batch draws:** instancing, render bundles or indirect draws, never
//!   one `draw` per object in a loop. A draw call costs about 0.15 µs of CPU
//!   in wgpu (D21).
//! - **GPU-side structs are separate `#[repr(C)]` types** turned into bytes
//!   with `bytemuck`; kiln-math's types stay as they are (D14, D27).
//! - **Lighting maths is linear `f32`**, converted to sRGB once, by the
//!   surface format (D14).
//! - kiln's own code allocates nothing per frame; wgpu's own allocations run
//!   inside a separately counted scope (D22).
//! - One `zone!` per public function, so the flame chart shows rendering
//!   costs.
//!
//! Start with `docs/ROADMAP.md`, Phase 4.
