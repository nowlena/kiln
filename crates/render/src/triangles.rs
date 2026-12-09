//! Instanced triangles: Phase 4's one pipeline, drawing thousands of
//! triangles in a single draw call.

use crate::TargetFormat;
use crate::frame::Pass;
use crate::gpu::Gpu;
use crate::shader::{self, ShaderFile, shader_file};
use crate::upload::Stream;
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
    shader: ShaderFile,
    pipeline: wgpu::RenderPipeline,
    format: TargetFormat,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    bind_group: wgpu::BindGroup,
    instances: Stream,
    uniforms: Stream,
}

impl std::fmt::Debug for TriangleRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TriangleRenderer")
            .field("format", &self.format)
            .field("capacity", &self.capacity())
            .finish_non_exhaustive()
    }
}

impl TriangleRenderer {
    /// A renderer for targets of `format`, with room for `capacity`
    /// triangles per frame (it grows if a frame brings more).
    #[must_use]
    pub fn new(gpu: &Gpu, format: TargetFormat, capacity: usize) -> TriangleRenderer {
        let shader = shader_file!("triangles.wgsl");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("triangle globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(size_of::<Globals>() as u64),
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("triangles"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline =
            shader::initial(gpu, &shader, |m| pipeline(gpu, &pipeline_layout, m, format));
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let uniforms = Stream::new(
            gpu,
            "triangle globals",
            wgpu::BufferUsages::UNIFORM,
            align,
            16 * align,
        );
        let instances = Stream::new(
            gpu,
            "triangle instances",
            wgpu::BufferUsages::VERTEX,
            4,
            (capacity.max(1) * size_of::<Triangle>()) as u64,
        );
        let bind_group = bind_group(gpu, &layout, &uniforms.buffer);
        TriangleRenderer {
            shader,
            pipeline,
            format,
            layout,
            pipeline_layout,
            bind_group,
            instances,
            uniforms,
        }
    }

    /// How many triangles fit in a frame before the buffer has to grow.
    #[must_use]
    pub fn capacity(&self) -> usize {
        (self.instances.capacity() / size_of::<Triangle>() as u64) as usize
    }

    /// Records `triangles` into `pass`, later ones on top, in one draw
    /// call.
    ///
    /// If there are more triangles than [`capacity`](Self::capacity), the
    /// buffer grows to the next power of two: a one-off cost, so reserve
    /// enough up front.
    ///
    /// # Panics
    /// If the pass's target isn't the format this renderer was made for.
    pub fn draw(&mut self, pass: &mut Pass<'_>, triangles: &[Triangle]) {
        zone!("render::triangles");
        pass.check_format(self.format, "TriangleRenderer");
        let gpu = pass.gpu;
        shader::reload(gpu, &mut self.shader, &mut self.pipeline, |m| {
            pipeline(gpu, &self.pipeline_layout, m, self.format)
        });
        if triangles.is_empty() {
            return;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        #[allow(
            clippy::cast_precision_loss,
            reason = "window sizes are far below 2^24"
        )]
        let globals = Globals {
            scale: [pass.height as f32 / pass.width as f32, 1.0],
            pad: [0.0; 2],
        };
        let u = self.uniforms.push(
            pass,
            bytemuck::bytes_of(&globals),
            size_of::<Globals>() as u64,
        );
        let i = self
            .instances
            .push(pass, bytemuck::cast_slice(triangles), 0);
        if u.grew {
            self.bind_group = bind_group(gpu, &self.layout, &self.uniforms.buffer);
        }
        let bytes = size_of_val(triangles) as u64;
        #[allow(clippy::cast_possible_truncation, reason = "uniform offsets are small")]
        let offset = u.offset as u32;
        #[allow(clippy::cast_possible_truncation, reason = "checked by the GPU limits")]
        let count = triangles.len() as u32;
        pass.count_draw(count);
        let rp = pass.rp();
        rp.set_pipeline(&self.pipeline);
        rp.set_bind_group(0, &self.bind_group, &[offset]);
        rp.set_vertex_buffer(0, self.instances.buffer.slice(i.offset..i.offset + bytes));
        rp.draw(0..3, 0..count);
    }
}

fn bind_group(
    gpu: &Gpu,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
) -> wgpu::BindGroup {
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("triangle globals"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: uniforms,
                offset: 0,
                size: wgpu::BufferSize::new(size_of::<Globals>() as u64),
            }),
        }],
    })
}

fn pipeline(
    gpu: &Gpu,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: TargetFormat,
) -> wgpu::RenderPipeline {
    gpu.device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("triangles"),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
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
                module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: format.color,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: format.depth_state(crate::DepthUse::Ignore),
            multisample: format.multisample(),
            multiview_mask: None,
            cache: None,
        })
}
