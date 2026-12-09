//! 3D lines: [`Lines3d`] records world-space segments; [`LineRenderer`]
//! draws them through a camera in one instanced draw (D37).

use crate::frame::Pass;
use crate::shader::{self, ShaderFile, shader_file};
use crate::upload::Stream;
use crate::{Gpu, TargetFormat};
use kiln_alloc::Scope;
use kiln_math::{Aabb, Color, Mat4, Vec3};
use kiln_trace::zone;

/// One segment, as the GPU reads it: 32 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Segment {
    a: [f32; 3],
    b: [f32; 3],
    width: f32,
    color: u32,
}

const _: () = assert!(size_of::<Segment>() == 32);

/// The 12 edges of a box, as pairs of corner indices. Corner `i` has x from
/// bit 0, y from bit 1, z from bit 2 (0 = min, 1 = max).
const BOX_EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

/// A list of 3D line segments for one frame, in world space: debug
/// drawing, wireframes, gizmos. Widths are in pixels on screen, whatever
/// the distance. Clear and refill it each frame; its memory is kept.
///
/// ```
/// use kiln_math::{Color, Mat4, Vec3};
/// let mut lines = kiln_render::Lines3d::with_capacity(64);
/// lines.line(Vec3::ZERO, Vec3::Y, 2.0, Color::GREEN);
/// lines.cube(&Mat4::from_rotation_y(0.5), 1.5, Color::WHITE);
/// assert_eq!(lines.len(), 1 + 12);
/// ```
#[derive(Clone, Debug, Default)]
pub struct Lines3d {
    segments: Vec<Segment>,
}

impl Lines3d {
    /// An empty list.
    #[must_use]
    pub fn new() -> Lines3d {
        Lines3d::default()
    }

    /// An empty list with room for `n` segments before it allocates.
    #[must_use]
    pub fn with_capacity(n: usize) -> Lines3d {
        Lines3d {
            segments: Vec::with_capacity(n),
        }
    }

    /// Removes everything, keeping the memory.
    pub fn clear(&mut self) {
        self.segments.clear();
    }

    /// How many segments are recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// Whether nothing is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Appends every segment `other` recorded.
    pub fn extend_from(&mut self, other: &Lines3d) {
        self.segments.extend_from_slice(&other.segments);
    }

    /// A segment from `a` to `b`, `width` pixels wide. Widths under a pixel
    /// draw fainter instead of thinner.
    #[inline]
    pub fn line(&mut self, a: Vec3, b: Vec3, width: f32, color: Color) {
        self.segments.push(Segment {
            a: [a.x, a.y, a.z],
            b: [b.x, b.y, b.z],
            width,
            color: color.0,
        });
    }

    /// The 12 edges of a box.
    pub fn aabb(&mut self, b: Aabb, width: f32, color: Color) {
        self.box_edges(
            |i| {
                Vec3::new(
                    if i & 1 == 0 { b.min.x } else { b.max.x },
                    if i & 2 == 0 { b.min.y } else { b.max.y },
                    if i & 4 == 0 { b.min.z } else { b.max.z },
                )
            },
            width,
            color,
        );
    }

    /// The 12 edges of the cube from -1 to 1 on every axis, moved by
    /// `transform` (scale, rotate, place it with one matrix).
    pub fn cube(&mut self, transform: &Mat4, width: f32, color: Color) {
        self.box_edges(
            |i| {
                let unit = |bit| if i & bit == 0 { -1.0 } else { 1.0 };
                transform.transform_point3(Vec3::new(unit(1), unit(2), unit(4)))
            },
            width,
            color,
        );
    }

    fn box_edges(&mut self, corner: impl Fn(usize) -> Vec3, width: f32, color: Color) {
        let corners: [Vec3; 8] = std::array::from_fn(corner);
        for (a, b) in BOX_EDGES {
            self.line(corners[a], corners[b], width, color);
        }
    }
}

/// The uniform block the shader reads (`Globals` in lines3d.wgsl).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    view_proj: [f32; 16],
    viewport: [f32; 2],
    pad: [f32; 2],
}

/// Draws [`Lines3d`] through a camera: every segment in one instanced
/// draw. Depth-tested against the scene when drawn in a scene pass (a
/// renderer made for a `formats.scene` target); in a screen pass, later
/// lines draw over earlier ones.
pub struct LineRenderer {
    shader: ShaderFile,
    pipeline: wgpu::RenderPipeline,
    format: TargetFormat,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    bind_group: wgpu::BindGroup,
    instances: Stream,
    uniforms: Stream,
}

impl std::fmt::Debug for LineRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineRenderer")
            .field("format", &self.format)
            .field("hot_reload", &self.shader.reloading())
            .finish_non_exhaustive()
    }
}

impl LineRenderer {
    /// A renderer for targets of `format`, with buffer room for `capacity`
    /// segments per frame (it grows when a frame brings more).
    #[must_use]
    pub fn new(gpu: &Gpu, format: TargetFormat, capacity: usize) -> LineRenderer {
        let shader = shader_file!("lines3d.wgsl");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lines3d"),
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
            label: Some("lines3d"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline =
            shader::initial(gpu, &shader, |m| pipeline(gpu, &pipeline_layout, m, format));
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let uniforms = Stream::new(
            gpu,
            "lines3d globals",
            wgpu::BufferUsages::UNIFORM,
            align,
            16 * align,
        );
        let instances = Stream::new(
            gpu,
            "lines3d instances",
            wgpu::BufferUsages::VERTEX,
            4,
            (capacity.max(1) * size_of::<Segment>()) as u64,
        );
        let bind_group = bind_group(gpu, &layout, &uniforms.buffer);
        LineRenderer {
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

    /// Records `lines` into `pass`, seen through `view_proj` (projection ×
    /// view, as built by `Mat4::perspective_infinite_reverse_rh` and
    /// `Mat4::look_at_rh`).
    ///
    /// # Panics
    /// If the pass's target isn't the format this renderer was made for.
    pub fn draw(&mut self, pass: &mut Pass<'_>, lines: &Lines3d, view_proj: &Mat4) {
        zone!("render::lines3d");
        pass.check_format(self.format, "LineRenderer");
        let gpu = pass.gpu;
        shader::reload(gpu, &mut self.shader, &mut self.pipeline, |m| {
            pipeline(gpu, &self.pipeline_layout, m, self.format)
        });
        if lines.is_empty() {
            return;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let c = &view_proj.cols;
        #[allow(
            clippy::cast_precision_loss,
            reason = "target sizes are far below 2^24"
        )]
        let globals = Globals {
            view_proj: [
                c[0].x, c[0].y, c[0].z, c[0].w, c[1].x, c[1].y, c[1].z, c[1].w, c[2].x, c[2].y,
                c[2].z, c[2].w, c[3].x, c[3].y, c[3].z, c[3].w,
            ],
            viewport: [pass.width as f32, pass.height as f32],
            pad: [0.0; 2],
        };
        let u = self.uniforms.push(
            pass,
            bytemuck::bytes_of(&globals),
            size_of::<Globals>() as u64,
        );
        let i = self
            .instances
            .push(pass, bytemuck::cast_slice(&lines.segments), 0);
        if u.grew {
            self.bind_group = bind_group(gpu, &self.layout, &self.uniforms.buffer);
        }
        let bytes = (lines.segments.len() * size_of::<Segment>()) as u64;
        #[allow(clippy::cast_possible_truncation, reason = "uniform offsets are small")]
        let offset = u.offset as u32;
        #[allow(clippy::cast_possible_truncation, reason = "checked by the GPU limits")]
        let count = lines.segments.len() as u32;
        pass.count_draw(count);
        let rp = pass.rp();
        rp.set_pipeline(&self.pipeline);
        rp.set_bind_group(0, &self.bind_group, &[offset]);
        rp.set_vertex_buffer(0, self.instances.buffer.slice(i.offset..i.offset + bytes));
        rp.draw(0..4, 0..count);
    }
}

fn bind_group(
    gpu: &Gpu,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
) -> wgpu::BindGroup {
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lines3d"),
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
            label: Some("lines3d"),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Segment>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x3, // a
                        1 => Float32x3, // b
                        2 => Float32,   // width
                        3 => Unorm8x4,  // color
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: format.color,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: format.depth_state(crate::DepthUse::Test),
            multisample: format.multisample(),
            multiview_mask: None,
            cache: None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_has_twelve_unit_edges() {
        let mut l = Lines3d::new();
        l.cube(&Mat4::IDENTITY, 1.0, Color::WHITE);
        assert_eq!(l.len(), 12);
        for s in &l.segments {
            let d = Vec3::new(s.b[0] - s.a[0], s.b[1] - s.a[1], s.b[2] - s.a[2]);
            assert_eq!(d.length(), 2.0, "every edge of the unit cube is 2 long");
        }
    }

    #[test]
    fn aabb_matches_cube() {
        let (mut a, mut b) = (Lines3d::new(), Lines3d::new());
        a.aabb(
            Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0)),
            2.0,
            Color::RED,
        );
        b.cube(&Mat4::IDENTITY, 2.0, Color::RED);
        assert_eq!(a.segments, b.segments);
    }
}
