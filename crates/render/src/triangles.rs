//! Instanced triangles: Phase 4's one pipeline, drawing thousands of
//! triangles in a single draw call.

use crate::gpu::Gpu;
use crate::{Target, TargetFormat};
use kiln_alloc::Scope;
use kiln_trace::zone;

/// One triangle, as the GPU reads it: 32 bytes.
///
/// Positions are in view units: y from -1 (bottom of the target) to 1
/// (top), x from `-aspect` to `+aspect`, so shapes keep their proportions
/// whatever the window's shape. Colours are linear RGBA (0–1).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Triangle {
    /// Centre, in view units.
    pub center: [f32; 2],
    /// Distance from the centre to each corner, in view units.
    pub size: f32,
    /// Rotation in radians, counter-clockwise. 0 points up.
    pub rotation: f32,
    /// Linear red, green, blue, alpha.
    pub color: [f32; 4],
}

const _: () = assert!(size_of::<Triangle>() == 32);

/// The uniform block the shader reads (`Globals` in triangles.wgsl).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    scale: [f32; 2],
    pad: [f32; 2],
}

/// Draws a list of [`Triangle`]s with one instanced draw call (D21: batch
/// draws, never one draw per object).
pub struct TriangleRenderer {
    pipeline: wgpu::RenderPipeline,
    format: TargetFormat,
    globals: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// The last `Globals` written, so unchanged ones aren't uploaded again.
    last_globals: Option<Globals>,
    instances: wgpu::Buffer,
    /// How many triangles `instances` holds.
    capacity: usize,
}

impl std::fmt::Debug for TriangleRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TriangleRenderer")
            .field("format", &self.format)
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl TriangleRenderer {
    /// A renderer for targets of `format`, with room for `capacity`
    /// triangles (it grows if a frame brings more).
    #[must_use]
    pub fn new(gpu: &Gpu, format: TargetFormat, capacity: usize) -> TriangleRenderer {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("triangles.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/triangles.wgsl").into()),
        });
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("triangle globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("triangle globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(size_of::<Globals>() as u64),
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("triangle globals"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("triangles"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("triangles"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Triangle>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2, // center
                        1 => Float32x2, // size, rotation
                        2 => Float32x4, // color
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: format.0,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let capacity = capacity.max(1);
        TriangleRenderer {
            pipeline,
            format,
            globals,
            bind_group,
            last_globals: None,
            instances: instance_buffer(gpu, capacity),
            capacity,
        }
    }

    /// How many triangles fit before the buffer has to grow.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Clears `target` to `clear` (linear RGBA) and draws `triangles` over
    /// it, later ones on top, in one draw call. Records and submits the GPU
    /// work; it doesn't wait for the GPU.
    ///
    /// If there are more triangles than [`capacity`](Self::capacity), the
    /// buffer grows to the next power of two: a one-off cost, so reserve
    /// enough up front.
    ///
    /// # Panics
    /// If `target` isn't the format this renderer was made for.
    pub fn draw(&mut self, gpu: &Gpu, target: Target<'_>, clear: [f32; 4], triangles: &[Triangle]) {
        assert_eq!(
            target.format, self.format,
            "this TriangleRenderer was made for another target format"
        );
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let command_buffer = {
            zone!("render::encode");
            if triangles.len() > self.capacity {
                self.capacity = triangles.len().next_power_of_two();
                self.instances = instance_buffer(gpu, self.capacity);
            }
            #[allow(
                clippy::cast_precision_loss,
                reason = "window sizes are far below 2^24"
            )]
            let globals = Globals {
                scale: [target.height as f32 / target.width as f32, 1.0],
                pad: [0.0; 2],
            };
            if self.last_globals != Some(globals) {
                gpu.queue
                    .write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
                self.last_globals = Some(globals);
            }
            if !triangles.is_empty() {
                gpu.queue
                    .write_buffer(&self.instances, 0, bytemuck::cast_slice(triangles));
            }
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("triangles"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: f64::from(clear[0]),
                                g: f64::from(clear[1]),
                                b: f64::from(clear[2]),
                                a: f64::from(clear[3]),
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                if !triangles.is_empty() {
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, self.instances.slice(..));
                    #[allow(
                        clippy::cast_possible_truncation,
                        reason = "checked by the GPU limits"
                    )]
                    pass.draw(0..3, 0..triangles.len() as u32);
                }
            }
            encoder.finish()
        };
        zone!("render::submit");
        gpu.queue.submit([command_buffer]);
    }
}

fn instance_buffer(gpu: &Gpu, capacity: usize) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("triangle instances"),
        size: (capacity * size_of::<Triangle>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
