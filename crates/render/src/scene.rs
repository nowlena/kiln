//! The scene's targets and the tonemap pass (D78, D82).

use crate::frame::Pass;
use crate::shader::{self, ShaderFile, shader_file};
use crate::{DEPTH_FORMAT, Gpu, Target, TargetFormat};
use kiln_alloc::Scope;
use kiln_trace::zone;

/// The scene's colour format: 16-bit float per channel, linear, HDR (D78).
const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The curve that squeezes the scene's HDR light values into the screen's
/// 0 to 1 (D78).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tonemap {
    /// Khronos PBR Neutral: colours up to about 0.76 show almost exactly
    /// as chosen; only highlights are rolled off. The default.
    #[default]
    Neutral,
    /// The ACES film curve (Narkowicz's fit): more contrast, and bright
    /// colours shift in hue.
    Aces,
    /// No curve: everything above 1 is cut off.
    Clamp,
}

/// What the shader reads (`Settings` in tonemap.wgsl).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Settings {
    exposure: f32,
    curve: u32,
    pad: [f32; 2],
}

/// The textures, made for one size.
struct Sized {
    width: u32,
    height: u32,
    /// The 4-sample colour the scene is drawn into, with MSAA.
    msaa: Option<wgpu::TextureView>,
    /// The HDR picture the tonemap reads: drawn into directly without
    /// MSAA, resolved into with it.
    hdr: wgpu::TextureView,
    depth: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
}

/// Where the 3D scene is drawn, and the pass that brings it to the screen.
///
/// Three textures the size of the window: HDR colour (linear light, values
/// above 1 allowed), a depth buffer so near things hide far ones, and with
/// MSAA a 4-samples-per-pixel colour texture that is averaged ("resolved")
/// into the HDR one for smooth edges. [`tonemap`](SceneTargets::tonemap)
/// then draws the HDR picture into the screen's image.
///
/// In a game the runtime owns one and lends it as `ctx.scene_pass(..)`.
/// By hand:
///
/// ```no_run
/// # use kiln_render::*;
/// # fn f(gpu: &Gpu, screen: Target<'_>, lines: &mut LineRenderer, l: &Lines3d, vp: &kiln_math::Mat4) {
/// let mut scene = SceneTargets::new(gpu, screen.format(), true);
/// // `lines` was made with `LineRenderer::new(gpu, scene.format(), ..)`.
/// let (w, h) = screen.size();
/// scene.resize(gpu, w, h);
/// let mut frame = FrameEncoder::new(gpu, None);
/// {
///     let mut pass = frame.pass(scene.target(), Some(kiln_math::LinearRgba::BLACK), "scene");
///     lines.draw(&mut pass, l, vp);
/// }
/// {
///     let mut pass = frame.pass(screen, None, "tonemap");
///     scene.tonemap(&mut pass);
/// }
/// frame.submit();
/// # }
/// ```
pub struct SceneTargets {
    screen: TargetFormat,
    samples: u32,
    sized: Option<Sized>,
    shader: ShaderFile,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    settings: wgpu::Buffer,
    tonemap: Tonemap,
    exposure: f32,
}

impl std::fmt::Debug for SceneTargets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneTargets")
            .field("size", &self.sized.as_ref().map(|s| (s.width, s.height)))
            .field("samples", &self.samples)
            .field("tonemap", &self.tonemap)
            .finish_non_exhaustive()
    }
}

impl SceneTargets {
    /// Scene targets whose picture will be tonemapped into targets of the
    /// `screen` format. `msaa` asks for 4 samples per pixel (D78); a GPU
    /// that can't do that for HDR colour gets 1. No textures exist until
    /// the first [`resize`](SceneTargets::resize).
    #[must_use]
    pub fn new(gpu: &Gpu, screen: TargetFormat, msaa: bool) -> SceneTargets {
        let shader = shader_file!("tonemap.wgsl");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let can_msaa = gpu
            .adapter
            .get_texture_format_features(HDR_FORMAT)
            .flags
            .sample_count_supported(4)
            && gpu
                .adapter
                .get_texture_format_features(DEPTH_FORMAT)
                .flags
                .sample_count_supported(4);
        let samples = if msaa && can_msaa { 4 } else { 1 };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tonemap"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Settings>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tonemap"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline =
            shader::initial(gpu, &shader, |m| pipeline(gpu, &pipeline_layout, m, screen));
        let settings = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tonemap settings"),
            size: size_of::<Settings>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut targets = SceneTargets {
            screen,
            samples,
            sized: None,
            shader,
            pipeline,
            layout,
            pipeline_layout,
            settings,
            tonemap: Tonemap::Neutral,
            exposure: 1.0,
        };
        targets.write_settings(gpu);
        targets
    }

    /// The format to build scene renderers for: HDR colour, a depth
    /// buffer, and 4 samples (or 1).
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        TargetFormat {
            color: HDR_FORMAT,
            depth: true,
            samples: self.samples,
        }
    }

    /// The size the textures have now; (0, 0) before the first `resize`.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.sized.as_ref().map_or((0, 0), |s| (s.width, s.height))
    }

    /// Makes the textures `width` × `height`, if they aren't already. Call
    /// it every frame with the screen's size: it does nothing (and
    /// allocates nothing) while the size stays the same.
    ///
    /// # Panics
    /// If either size is 0.
    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if self.size() == (width, height) {
            return;
        }
        assert!(width > 0 && height > 0, "scene targets can't be empty");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let texture = |label, format, samples, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let attach = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let hdr = texture(
            "scene hdr",
            HDR_FORMAT,
            1,
            attach | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let msaa =
            (self.samples > 1).then(|| texture("scene msaa", HDR_FORMAT, self.samples, attach));
        let depth = texture("scene depth", DEPTH_FORMAT, self.samples, attach);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tonemap"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&hdr),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.settings.as_entire_binding(),
                },
            ],
        });
        self.sized = Some(Sized {
            width,
            height,
            msaa,
            hdr,
            depth,
            bind_group,
        });
    }

    /// Where to draw the scene: pass it to
    /// [`FrameEncoder::pass`](crate::FrameEncoder::pass), once a frame,
    /// with a clear colour.
    ///
    /// # Panics
    /// Before the first [`resize`](SceneTargets::resize).
    #[must_use]
    pub fn target(&self) -> Target<'_> {
        let s = self
            .sized
            .as_ref()
            .expect("SceneTargets::resize must be called first");
        Target {
            view: s.msaa.as_ref().unwrap_or(&s.hdr),
            resolve: s.msaa.as_ref().map(|_| &s.hdr),
            depth: Some(&s.depth),
            format: self.format(),
            width: s.width,
            height: s.height,
        }
    }

    /// The curve and the exposure in use.
    #[must_use]
    pub fn tonemapping(&self) -> (Tonemap, f32) {
        (self.tonemap, self.exposure)
    }

    /// Picks the curve, and the `exposure` the scene's colours are
    /// multiplied by before it (1 leaves them as drawn).
    pub fn set_tonemapping(&mut self, gpu: &Gpu, tonemap: Tonemap, exposure: f32) {
        if (tonemap, exposure) != (self.tonemap, self.exposure) {
            self.tonemap = tonemap;
            self.exposure = exposure;
            self.write_settings(gpu);
        }
    }

    fn write_settings(&mut self, gpu: &Gpu) {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let settings = Settings {
            exposure: self.exposure,
            curve: match self.tonemap {
                Tonemap::Neutral => 0,
                Tonemap::Aces => 1,
                Tonemap::Clamp => 2,
            },
            pad: [0.0; 2],
        };
        gpu.queue
            .write_buffer(&self.settings, 0, bytemuck::bytes_of(&settings));
    }

    /// Draws the scene's picture over the whole of `pass`'s target,
    /// tonemapped: one triangle (10–17 µs of GPU time, D78). The pass must
    /// be into a target of the `screen` format and the scene's size.
    ///
    /// # Panics
    /// If the pass's target has another format or size, or before the
    /// first [`resize`](SceneTargets::resize).
    pub fn tonemap(&mut self, pass: &mut Pass<'_>) {
        zone!("render::tonemap");
        pass.check_format(self.screen, "SceneTargets (its tonemap)");
        let gpu = pass.gpu;
        shader::reload(gpu, &mut self.shader, &mut self.pipeline, |m| {
            pipeline(gpu, &self.pipeline_layout, m, self.screen)
        });
        let s = self
            .sized
            .as_ref()
            .expect("SceneTargets::resize must be called first");
        assert_eq!(
            pass.size(),
            (s.width, s.height),
            "the scene targets and the screen must be the same size"
        );
        let _scope = kiln_alloc::enter(Scope::Renderer);
        pass.count_draw(1);
        let rp = pass.rp();
        rp.set_pipeline(&self.pipeline);
        rp.set_bind_group(0, &s.bind_group, &[]);
        rp.draw(0..3, 0..1);
    }
}

fn pipeline(
    gpu: &Gpu,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: TargetFormat,
) -> wgpu::RenderPipeline {
    gpu.device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tonemap"),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: format.color,
                    blend: None,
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
