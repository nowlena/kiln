//! A frame's GPU work: [`FrameEncoder`] collects it, [`Pass`] draws into
//! one target, and the whole frame is submitted at once.

use crate::gpu::BELT_CHUNK;
use crate::timer::GpuTimer;
use crate::{Gpu, Target, TargetFormat};
use kiln_alloc::Scope;
use kiln_math::LinearRgba;
use kiln_trace::zone;
use std::sync::PoisonError;
use std::sync::atomic::Ordering::Relaxed;
use wgpu::util::StagingBelt;

/// Collects one frame's GPU work: uploads first, then render passes, all
/// submitted together by [`submit`](FrameEncoder::submit).
///
/// Like building a list of DOM changes and applying them in one go: the
/// renderers *record* into the encoder, and the GPU runs the lot later,
/// while the CPU moves on to the next frame.
///
/// ```no_run
/// # use kiln_render::*;
/// # fn f(gpu: &Gpu, target: Target<'_>, canvas: &Canvas, r: &mut CanvasRenderer, timer: &mut GpuTimer) {
/// let mut frame = FrameEncoder::new(gpu, Some(timer));
/// {
///     let mut pass = frame.pass(target, Some(kiln_math::LinearRgba::BLACK), "overlay");
///     r.draw(&mut pass, canvas);
/// }
/// frame.submit();
/// # }
/// ```
pub struct FrameEncoder<'a> {
    gpu: &'a Gpu,
    /// Draws recorded so far, in every pass.
    counts: DrawCounts,
    /// Copies into GPU buffers. Submitted before `main`, so every draw sees
    /// its data.
    upload: wgpu::CommandEncoder,
    main: wgpu::CommandEncoder,
    /// This frame's staging belt, from the GPU's pool (returned on submit).
    belt: StagingBelt,
    timer: Option<&'a mut GpuTimer>,
    id: u64,
    blend: Blend,
}

/// Where a frame falls between the simulation's last two ticks (D45,
/// D112): what a renderer that interpolates on the GPU needs. The runtime
/// sets it on each frame's encoder ([`FrameEncoder::set_blend`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blend {
    /// 0 draws the tick before the latest, 1 the latest; between, a mix.
    pub alpha: f32,
    /// Ticks run so far. When it changes, the latest tick's instances
    /// become the previous ones on the GPU.
    pub tick: u64,
}

impl Default for Blend {
    /// The latest tick as it is (alpha 1), tick 0: what a frame drawn
    /// outside the runtime (a test, a tool) gets.
    fn default() -> Blend {
        Blend {
            alpha: 1.0,
            tick: 0,
        }
    }
}

impl std::fmt::Debug for FrameEncoder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameEncoder")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl<'a> FrameEncoder<'a> {
    /// Starts a frame's GPU work. With a `timer`, every pass is timed on the
    /// GPU (D41); the times arrive a frame or two later.
    #[must_use]
    pub fn new(gpu: &'a Gpu, mut timer: Option<&'a mut GpuTimer>) -> FrameEncoder<'a> {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let encoder = |label| {
            gpu.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) })
        };
        // Normally the belt the last frame gave back; a new one only for the
        // first frame, or when frames are built on several threads at once.
        let pooled = gpu
            .belts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let belt = pooled.unwrap_or_else(|| StagingBelt::new(gpu.device.clone(), BELT_CHUNK));
        let id = gpu.frames.fetch_add(1, Relaxed);
        if let Some(t) = timer.as_deref_mut() {
            t.begin_frame(id);
        }
        FrameEncoder {
            gpu,
            counts: DrawCounts::default(),
            upload: encoder("kiln uploads"),
            main: encoder("kiln frame"),
            belt,
            timer,
            id,
            blend: Blend::default(),
        }
    }

    /// Where this frame falls between ticks. Set by the runtime before the
    /// game draws; [`Blend::default`] (the latest tick, unblended) until
    /// then.
    #[must_use]
    pub fn blend(&self) -> Blend {
        self.blend
    }

    /// Sets where this frame falls between ticks: what the runtime does
    /// for every frame. A frame made by hand draws the latest tick unless
    /// told otherwise.
    pub fn set_blend(&mut self, blend: Blend) {
        self.blend = blend;
    }

    /// This frame's number on its [`Gpu`]: each `FrameEncoder` made from a
    /// GPU gets the next one, from 0. [`GpuTimer`] reports times by it.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The draws recorded so far, in every pass.
    #[must_use]
    pub fn counts(&self) -> DrawCounts {
        self.counts
    }

    /// Starts a render pass into `target`, first clearing it to `clear` (or
    /// keeping what is there, with `None`). A target with a depth buffer
    /// has it cleared too; one with MSAA is resolved when the pass ends,
    /// so it takes one pass a frame, with a `clear`. Renderers draw into the pass;
    /// dropping it ends it. `name` labels it in GPU debuggers and on the
    /// trace's GPU track.
    ///
    /// Passes run in the order they are started. Draw the 3D scene in one,
    /// then the 2D overlay in another that keeps the scene (`None`).
    pub fn pass(
        &mut self,
        target: Target<'_>,
        clear: Option<LinearRgba>,
        name: &'static str,
    ) -> Pass<'_> {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let FrameEncoder {
            gpu,
            counts,
            upload,
            main,
            belt,
            timer,
            id,
            ..
        } = self;
        let load = match clear {
            Some(c) => wgpu::LoadOp::Clear(wgpu::Color {
                r: f64::from(c.r),
                g: f64::from(c.g),
                b: f64::from(c.b),
                a: f64::from(c.a),
            }),
            None => wgpu::LoadOp::Load,
        };
        let timestamp_writes = timer.as_deref_mut().and_then(|t| t.pass_writes(name));
        let rp = main
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(name),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target.view,
                    depth_slice: None,
                    resolve_target: target.resolve,
                    ops: wgpu::Operations {
                        load,
                        // With MSAA only the resolved picture is kept: the
                        // samples themselves are 4x the memory to write
                        // back for nothing (D78).
                        store: if target.resolve.is_some() {
                            wgpu::StoreOp::Discard
                        } else {
                            wgpu::StoreOp::Store
                        },
                    },
                })],
                // Reversed depth (D5): cleared to 0, the far end. Nothing
                // reads it after the pass, so it isn't kept.
                depth_stencil_attachment: target.depth.map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }
                }),
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            })
            // The pass keeps `main` locked by itself until it is dropped;
            // this lets it live beside the upload encoder in `Pass`.
            .forget_lifetime();
        Pass {
            gpu,
            counts,
            upload,
            belt,
            rp: Some(rp),
            frame: *id,
            width: target.width,
            height: target.height,
            format: target.format,
        }
    }

    /// The GPU, the encoder uploads are recorded into (it runs before every
    /// pass) and the frame's staging belt: for a renderer's work before
    /// its pass opens (D81).
    pub(crate) fn uploads(&mut self) -> (&'a Gpu, &mut wgpu::CommandEncoder, &mut StagingBelt) {
        (self.gpu, &mut self.upload, &mut self.belt)
    }

    /// The encoder the passes are recorded into, for copies that must run
    /// between them.
    pub(crate) fn main(&mut self) -> &mut wgpu::CommandEncoder {
        &mut self.main
    }

    /// Starts a compute pass, timed on the GPU like a render pass (D81).
    /// It runs after the passes started before it and before those started
    /// after.
    pub(crate) fn compute_pass(&mut self, name: &'static str) -> wgpu::ComputePass<'_> {
        let timestamp_writes = self
            .timer
            .as_deref_mut()
            .and_then(|t| t.pass_writes(name))
            .map(|w| wgpu::ComputePassTimestampWrites {
                query_set: w.query_set,
                beginning_of_pass_write_index: w.beginning_of_pass_write_index,
                end_of_pass_write_index: w.end_of_pass_write_index,
            });
        self.main.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some(name),
            timestamp_writes,
        })
    }

    /// Hands the frame's work to the GPU. Doesn't wait for it to run.
    /// Returns the draws the frame recorded.
    pub fn submit(self) -> DrawCounts {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        zone!("render::submit");
        let FrameEncoder {
            gpu,
            counts,
            upload,
            mut main,
            mut belt,
            mut timer,
            ..
        } = self;
        if let Some(t) = timer.as_deref_mut() {
            t.resolve(&mut main);
        }
        // The belt's buffers come back once this submission has run.
        belt.finish_and_recall_on_submit(&upload);
        let submitted_at = kiln_trace::now();
        gpu.queue.submit([upload.finish(), main.finish()]);
        gpu.belts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(belt);
        if let Some(t) = timer {
            t.submitted(submitted_at);
        }
        // Runs callbacks for work the GPU has finished (staging buffers
        // coming back, timestamps arriving). Never waits.
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        counts
    }
}

/// How many draw calls a frame recorded, and the instances they drew: one
/// addition per draw, read by the overlay (D52).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawCounts {
    /// Draw calls.
    pub draws: u32,
    /// Instances drawn, over every draw call (a canvas's rects and glyphs,
    /// 3D line segments, triangles).
    pub instances: u64,
}

/// One render pass into one target, borrowed from a [`FrameEncoder`].
/// Renderers' `draw` methods record into it. Dropping it ends the pass.
pub struct Pass<'f> {
    pub(crate) gpu: &'f Gpu,
    counts: &'f mut DrawCounts,
    pub(crate) upload: &'f mut wgpu::CommandEncoder,
    pub(crate) belt: &'f mut StagingBelt,
    /// Always `Some` until dropped (taken in `drop` to end it inside the
    /// renderer's allocation scope).
    rp: Option<wgpu::RenderPass<'static>>,
    pub(crate) frame: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: TargetFormat,
}

impl std::fmt::Debug for Pass<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pass")
            .field("frame", &self.frame)
            .field("size", &(self.width, self.height))
            .finish_non_exhaustive()
    }
}

impl Pass<'_> {
    /// The target's width and height in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The target's pixel format.
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        self.format
    }

    /// Counts a draw of `instances` instances, for [`DrawCounts`].
    pub(crate) fn count_draw(&mut self, instances: u32) {
        self.counts.draws += 1;
        self.counts.instances += u64::from(instances);
    }

    /// The draws recorded so far in this frame, in every pass.
    #[must_use]
    pub fn counts(&self) -> DrawCounts {
        *self.counts
    }

    /// The wgpu pass, for recording draws.
    pub(crate) fn rp(&mut self) -> &mut wgpu::RenderPass<'static> {
        self.rp
            .as_mut()
            .expect("a pass is only emptied when dropped")
    }

    /// Panics unless a pipeline built for `format` can draw here: the
    /// colour format, depth buffer and sample count must all match.
    pub(crate) fn check_format(&self, format: TargetFormat, renderer: &str) {
        assert_eq!(
            self.format, format,
            "this {renderer} was made for another kind of target (the scene and the screen need a renderer each)"
        );
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        // Ending the pass calls into wgpu: do it inside its scope.
        let _scope = kiln_alloc::enter(Scope::Renderer);
        drop(self.rp.take());
    }
}
