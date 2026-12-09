//! The 2D layer: [`Canvas`] records rects, lines and text;
//! [`CanvasRenderer`] draws a whole canvas in one instanced draw (D37).

use crate::frame::Pass;
use crate::shader::{self, ShaderFile, shader_file};
use crate::spleen::SPLEEN_5X8;
use crate::upload::Stream;
use crate::{Gpu, TargetFormat};
use kiln_alloc::Scope;
use kiln_math::{Color, Vec2};
use kiln_trace::zone;

/// Pixels from one character to the next, before scaling (D39: Spleen's
/// 5-pixel glyphs plus a pixel of space).
pub const GLYPH_ADVANCE: f32 = 6.0;
/// Height of a glyph cell in pixels, before scaling.
pub const GLYPH_HEIGHT: f32 = 8.0;
/// Pixels from one line of text to the next, before scaling.
pub const LINE_HEIGHT: f32 = 9.0;

/// One 2D primitive, as the GPU reads it: 32 bytes (D37).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Quad {
    a: [f32; 2],
    b: [f32; 2],
    /// Negative for an anti-aliased line.
    half_width: f32,
    /// Atlas rectangle, 0..65535 for 0..1.
    uv: [u16; 4],
    /// `Color`'s bits: sRGB bytes plus alpha.
    color: u32,
}

const _: () = assert!(size_of::<Quad>() == 32);

/// The font atlas: 16 × 8 cells of 8 × 8 pixels, one per character code
/// 0–127. Cell 0 is solid white, for shapes; 32–126 are Spleen's glyphs.
const ATLAS_WIDTH: u32 = 128;
const ATLAS_HEIGHT: u32 = 64;

/// The atlas rectangle of the white cell's middle: solid shapes sample it,
/// so they share the glyphs' texture and draw.
const WHITE_UV: [u16; 4] = {
    let u = uv16(4, ATLAS_WIDTH);
    let v = uv16(4, ATLAS_HEIGHT);
    [u, v, u, v]
};

/// `pixel / size` as a 16-bit unorm.
#[allow(
    clippy::cast_possible_truncation,
    reason = "pixel <= size, so <= 65535"
)]
const fn uv16(pixel: u32, size: u32) -> u16 {
    ((pixel * 65535 + size / 2) / size) as u16
}

/// The atlas rectangle of character `c` (6 × 8 pixels: the glyph and the
/// space after it).
const fn glyph_uv(c: u8) -> [u16; 4] {
    let (x, y) = ((c as u32 % 16) * 8, (c as u32 / 16) * 8);
    [
        uv16(x, ATLAS_WIDTH),
        uv16(y, ATLAS_HEIGHT),
        uv16(x + 6, ATLAS_WIDTH),
        uv16(y + 8, ATLAS_HEIGHT),
    ]
}

/// The atlas's pixels (one byte each, 255 = ink).
fn atlas_pixels() -> Vec<u8> {
    let w = ATLAS_WIDTH as usize;
    let mut px = vec![0u8; w * ATLAS_HEIGHT as usize];
    for y in 0..8 {
        px[y * w..y * w + 8].fill(255);
    }
    for (i, glyph) in SPLEEN_5X8.iter().enumerate() {
        let c = i + 32;
        let (cx, cy) = ((c % 16) * 8, (c / 16) * 8);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8 {
                if bits & (0x80 >> col) != 0 {
                    px[(cy + row) * w + cx + col] = 255;
                }
            }
        }
    }
    px
}

/// A list of 2D shapes and text for one frame, in pixel coordinates: origin
/// at the top-left, y down, like CSS (D37). Later calls draw on top of
/// earlier ones.
///
/// Like an immediate-mode canvas on the web: call `rect`, `line` and `text`
/// each frame, hand the canvas to a [`CanvasRenderer`], then
/// [`clear`](Canvas::clear) it for the next frame. Its memory is kept, so a
/// frame that draws no more than an earlier one allocates nothing.
///
/// Rects and text with whole-number coordinates (and text at whole-number
/// scales) cover exactly the pixels you'd expect, on every GPU. Lines are
/// anti-aliased.
///
/// ```
/// use kiln_math::{Color, Vec2};
/// let mut canvas = kiln_render::Canvas::with_capacity(1024);
/// canvas.rect(Vec2::new(10.0, 10.0), Vec2::new(200.0, 40.0), Color::rgba(0, 0, 0, 160));
/// canvas.text(Vec2::new(18.0, 18.0), 2, Color::WHITE, "16.7 ms");
/// canvas.line(Vec2::new(0.0, 0.0), Vec2::new(100.0, 50.0), 2.0, Color::YELLOW);
/// // A rect, six visible characters (spaces draw nothing), a line.
/// assert_eq!(canvas.len(), 1 + 6 + 1);
/// ```
#[derive(Clone, Debug, Default)]
pub struct Canvas {
    quads: Vec<Quad>,
}

impl Canvas {
    /// An empty canvas.
    #[must_use]
    pub fn new() -> Canvas {
        Canvas::default()
    }

    /// An empty canvas with room for `n` primitives (rects, lines and
    /// visible characters) before it allocates.
    #[must_use]
    pub fn with_capacity(n: usize) -> Canvas {
        Canvas {
            quads: Vec::with_capacity(n),
        }
    }

    /// Removes everything, keeping the memory.
    pub fn clear(&mut self) {
        self.quads.clear();
    }

    /// How many primitives are recorded (each rect, line and visible
    /// character is one).
    #[must_use]
    pub fn len(&self) -> usize {
        self.quads.len()
    }

    /// Whether nothing is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }

    /// Appends everything `other` recorded, drawn after (on top of) what
    /// this canvas already has.
    pub fn extend_from(&mut self, other: &Canvas) {
        self.quads.extend_from_slice(&other.quads);
    }

    /// A filled rectangle: top-left corner `min`, `size` wide and high.
    #[inline]
    pub fn rect(&mut self, min: Vec2, size: Vec2, color: Color) {
        let mid = min.y + size.y * 0.5;
        self.quads.push(Quad {
            a: [min.x, mid],
            b: [min.x + size.x, mid],
            half_width: size.y * 0.5,
            uv: WHITE_UV,
            color: color.0,
        });
    }

    /// A rectangle's outline, `thickness` pixels wide, inside the
    /// rectangle's edges.
    pub fn rect_outline(&mut self, min: Vec2, size: Vec2, thickness: f32, color: Color) {
        let t = thickness.min(size.x * 0.5).min(size.y * 0.5);
        self.rect(min, Vec2::new(size.x, t), color);
        self.rect(
            Vec2::new(min.x, min.y + size.y - t),
            Vec2::new(size.x, t),
            color,
        );
        let side = Vec2::new(t, size.y - 2.0 * t);
        self.rect(Vec2::new(min.x, min.y + t), side, color);
        self.rect(Vec2::new(min.x + size.x - t, min.y + t), side, color);
    }

    /// A line from `a` to `b`, `width` pixels wide, with anti-aliased
    /// (softened) edges.
    #[inline]
    pub fn line(&mut self, a: Vec2, b: Vec2, width: f32, color: Color) {
        self.quads.push(Quad {
            a: [a.x, a.y],
            b: [b.x, b.y],
            half_width: -(width * 0.5),
            uv: WHITE_UV,
            color: color.0,
        });
    }

    /// Text in the built-in 5 × 8 pixel font (D39), its top-left at `pos`,
    /// each font pixel `scale` × `scale` screen pixels. `\n` starts a new
    /// line. `µ` shows as `u`; other characters outside printable ASCII
    /// show as `?`.
    ///
    /// Returns where the next character would go, so calls can be chained.
    /// No allocation: write numbers into a reused `String` with `write!`
    /// first, never `format!` per frame.
    pub fn text(&mut self, pos: Vec2, scale: u32, color: Color, text: &str) -> Vec2 {
        #[allow(clippy::cast_precision_loss, reason = "small whole numbers")]
        let s = scale.max(1) as f32;
        let (advance, height, line) = (GLYPH_ADVANCE * s, GLYPH_HEIGHT * s, LINE_HEIGHT * s);
        let mut pen = pos;
        for ch in text.chars() {
            let c = match ch {
                '\n' => {
                    pen = Vec2::new(pos.x, pen.y + line);
                    continue;
                }
                ' ' => {
                    pen.x += advance;
                    continue;
                }
                '!'..='~' => ch as u8,
                // "µs" in counter names reads as "us".
                'µ' | 'μ' => b'u',
                _ => b'?',
            };
            let mid = pen.y + height * 0.5;
            self.quads.push(Quad {
                a: [pen.x, mid],
                b: [pen.x + advance, mid],
                half_width: height * 0.5,
                uv: glyph_uv(c),
                color: color.0,
            });
            pen.x += advance;
        }
        pen
    }

    /// The width and height `text` takes at `scale`, for laying it out
    /// (right-aligning, centring, sizing a box behind it).
    #[must_use]
    pub fn text_size(text: &str, scale: u32) -> Vec2 {
        #[allow(clippy::cast_precision_loss, reason = "small whole numbers")]
        let s = scale.max(1) as f32;
        let (mut widest, mut current, mut lines) = (0usize, 0usize, 1usize);
        for ch in text.chars() {
            if ch == '\n' {
                lines += 1;
                current = 0;
            } else {
                current += 1;
                widest = widest.max(current);
            }
        }
        #[allow(clippy::cast_precision_loss, reason = "character counts")]
        let size = Vec2::new(
            widest as f32 * GLYPH_ADVANCE * s,
            (lines - 1) as f32 * LINE_HEIGHT * s + GLYPH_HEIGHT * s,
        );
        size
    }
}

/// The uniform block the shader reads (`Globals` in canvas.wgsl).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    to_clip: [f32; 2],
    pad: [f32; 2],
}

/// Draws [`Canvas`]es: every primitive in one instanced draw, in the
/// order recorded (D37).
pub struct CanvasRenderer {
    shader: ShaderFile,
    pipeline: wgpu::RenderPipeline,
    format: TargetFormat,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    atlas: wgpu::TextureView,
    sampler: wgpu::Sampler,
    bind_group: wgpu::BindGroup,
    instances: Stream,
    uniforms: Stream,
}

impl std::fmt::Debug for CanvasRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasRenderer")
            .field("format", &self.format)
            .field("capacity", &self.capacity())
            .field("hot_reload", &self.shader.reloading())
            .finish_non_exhaustive()
    }
}

impl CanvasRenderer {
    /// A renderer for targets of `format`, with buffer room for `capacity`
    /// primitives per frame (it grows when a frame brings more).
    #[must_use]
    pub fn new(gpu: &Gpu, format: TargetFormat, capacity: usize) -> CanvasRenderer {
        let shader = shader_file!("canvas.wgsl");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("font atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_WIDTH,
                height: ATLAS_HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        gpu.queue.write_texture(
            texture.as_image_copy(),
            &atlas_pixels(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_WIDTH),
                rows_per_image: None,
            },
            texture.size(),
        );
        let atlas = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // Nearest: font pixels stay sharp at whole-number scales.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("font atlas"),
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("canvas"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Globals>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline =
            shader::initial(gpu, &shader, |m| pipeline(gpu, &pipeline_layout, m, format));
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let uniforms = Stream::new(
            gpu,
            "canvas globals",
            wgpu::BufferUsages::UNIFORM,
            align,
            16 * align,
        );
        let instances = Stream::new(
            gpu,
            "canvas instances",
            wgpu::BufferUsages::VERTEX,
            4,
            (capacity.max(1) * size_of::<Quad>()) as u64,
        );
        let bind_group = bind_group(gpu, &layout, &uniforms.buffer, &atlas, &sampler);
        CanvasRenderer {
            shader,
            pipeline,
            format,
            layout,
            pipeline_layout,
            atlas,
            sampler,
            bind_group,
            instances,
            uniforms,
        }
    }

    /// How many primitives fit in a frame before the buffer has to grow.
    #[must_use]
    pub fn capacity(&self) -> usize {
        (self.instances.capacity() / size_of::<Quad>() as u64) as usize
    }

    /// Records `canvas` into `pass`: one upload, one instanced draw. Can
    /// be called more than once per frame (several canvases, or several
    /// targets).
    ///
    /// # Panics
    /// If the pass's target isn't the format this renderer was made for.
    pub fn draw(&mut self, pass: &mut Pass<'_>, canvas: &Canvas) {
        zone!("render::canvas");
        pass.check_format(self.format, "CanvasRenderer");
        let gpu = pass.gpu;
        shader::reload(gpu, &mut self.shader, &mut self.pipeline, |m| {
            pipeline(gpu, &self.pipeline_layout, m, self.format)
        });
        if canvas.is_empty() {
            return;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        #[allow(
            clippy::cast_precision_loss,
            reason = "target sizes are far below 2^24"
        )]
        let globals = Globals {
            to_clip: [2.0 / pass.width as f32, 2.0 / pass.height as f32],
            pad: [0.0; 2],
        };
        let u = self.uniforms.push(
            pass,
            bytemuck::bytes_of(&globals),
            size_of::<Globals>() as u64,
        );
        let i = self
            .instances
            .push(pass, bytemuck::cast_slice(&canvas.quads), 0);
        if u.grew {
            self.bind_group = bind_group(
                gpu,
                &self.layout,
                &self.uniforms.buffer,
                &self.atlas,
                &self.sampler,
            );
        }
        let bytes = (canvas.quads.len() * size_of::<Quad>()) as u64;
        #[allow(clippy::cast_possible_truncation, reason = "uniform offsets are small")]
        let offset = u.offset as u32;
        #[allow(clippy::cast_possible_truncation, reason = "checked by the GPU limits")]
        let count = canvas.quads.len() as u32;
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
    atlas: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("canvas"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniforms,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<Globals>() as u64),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(atlas),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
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
            label: Some("canvas"),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Quad>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2, // a
                        1 => Float32x2, // b
                        2 => Float32,   // half_width
                        3 => Unorm16x4, // uv
                        4 => Unorm8x4,  // color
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
            depth_stencil: format.depth_state(crate::DepthUse::Ignore),
            multisample: format.multisample(),
            multiview_mask: None,
            cache: None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_layout() {
        let px = atlas_pixels();
        assert_eq!(px.len(), 128 * 64);
        // Cell 0 is solid; WHITE_UV is its middle.
        assert!(px[..8].iter().all(|&p| p == 255));
        assert_eq!(WHITE_UV[0], uv16(4, 128));
        // 'T' (84, cell 4,5): row 1 is 0xF8 = five pixels of ink (row 0 is
        // the space above capitals).
        let (x, y) = (4 * 8, 5 * 8 + 1);
        assert_eq!(
            &px[y * 128 + x..y * 128 + x + 6],
            &[255, 255, 255, 255, 255, 0]
        );
        // A glyph cell is 6 × 8 pixels of the atlas.
        let uv = glyph_uv(b'T');
        assert_eq!(
            uv,
            [uv16(32, 128), uv16(40, 64), uv16(38, 128), uv16(48, 64)]
        );
    }

    #[test]
    fn text_makes_one_quad_per_visible_character() {
        let mut c = Canvas::new();
        let end = c.text(Vec2::new(10.0, 20.0), 2, Color::WHITE, "ab c\nd");
        assert_eq!(c.len(), 4);
        // After "d" on the second line.
        assert_eq!(end, Vec2::new(10.0 + 12.0, 20.0 + 18.0));
        let first = c.quads[0];
        assert_eq!(
            (first.a, first.b, first.half_width),
            ([10.0, 28.0], [22.0, 28.0], 8.0)
        );
        assert_eq!(first.uv, glyph_uv(b'a'));
        // Unknown characters show as '?'.
        c.clear();
        c.text(Vec2::ZERO, 1, Color::WHITE, "éµ");
        assert_eq!(c.quads[0].uv, glyph_uv(b'?'));
        assert_eq!(c.quads[1].uv, glyph_uv(b'u'));
    }

    #[test]
    fn text_size_matches_text() {
        assert_eq!(Canvas::text_size("abc", 1), Vec2::new(18.0, 8.0));
        assert_eq!(Canvas::text_size("ab\nabcd", 2), Vec2::new(48.0, 34.0));
        let mut c = Canvas::new();
        let end = c.text(Vec2::ZERO, 3, Color::WHITE, "hello");
        assert_eq!(end.x, Canvas::text_size("hello", 3).x);
    }

    #[test]
    fn rects_and_lines() {
        let mut c = Canvas::with_capacity(8);
        c.rect(Vec2::new(1.0, 2.0), Vec2::new(10.0, 4.0), Color::RED);
        c.line(Vec2::new(0.0, 0.0), Vec2::new(5.0, 5.0), 3.0, Color::BLUE);
        let (r, l) = (c.quads[0], c.quads[1]);
        assert_eq!((r.a, r.b, r.half_width), ([1.0, 4.0], [11.0, 4.0], 2.0));
        assert_eq!(r.color, Color::RED.0);
        assert_eq!(l.half_width, -1.5, "lines are marked anti-aliased");
        c.rect_outline(Vec2::ZERO, Vec2::new(10.0, 10.0), 1.0, Color::WHITE);
        assert_eq!(c.len(), 6);
        c.clear();
        assert!(c.is_empty());
        assert!(c.quads.capacity() >= 8);
    }
}
