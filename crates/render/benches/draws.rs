//! CPU cost of submitting draws: `cargo bench -p kiln-render`, or on
//! Windows `cargo win --release -p kiln-render --bench draws`.
//! Choose the API with `WGPU_BACKEND=vulkan` (or `dx12`, `gl`).
//!
//! Rewrites D21's measurement: 10,000 small triangles drawn into an
//! offscreen 1920 × 1080 target,
//! - one draw call per triangle (a dynamic uniform offset each),
//! - the same draws prerecorded once as a render bundle,
//! - one instanced draw, raw wgpu,
//! - kiln's [`TriangleRenderer::draw`] (one instanced draw, plus uploading
//!   the 10,000 instances, 320 KB, every frame).
//!
//! "CPU" is recording plus submitting; the GPU's own time is excluded (each
//! frame waits for the GPU before the next starts). p50 and p99 of 300
//! frames, after 30 warm-up frames. Allocations are wgpu's, per frame.

use kiln_alloc::CountingAlloc;
use kiln_render::{Gpu, Offscreen, Triangle, TriangleRenderer};
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const N: u32 = 10_000;
const FRAMES: usize = 300;
const WARM_UP: usize = 30;

/// One triangle per draw, placed by a dynamic-offset uniform; or all of
/// them in one instanced draw, placed from the instance index.
const SHADER: &str = r"
struct U { offset: vec2<f32>, scale: f32, pad: f32, color: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) color: vec4<f32> };
const P = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(0.0, 1.0));
@vertex fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var o: VOut;
    o.pos = vec4(u.offset + P[vi] * u.scale, 0.0, 1.0);
    o.color = u.color;
    return o;
}
@vertex fn vs_inst(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    var o: VOut;
    let x = f32(ii % 100u) / 50.0 - 0.99;
    let y = f32((ii / 100u) % 100u) / 50.0 - 0.99;
    o.pos = vec4(vec2(x, y) + P[vi] * u.scale, 0.0, 1.0);
    o.color = u.color;
    return o;
}
@fragment fn fs(i: VOut) -> @location(0) vec4<f32> { return i.color; }
";

/// The raw-wgpu side of the comparison.
struct Raw {
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: wgpu::TextureView,
    per_draw: wgpu::RenderPipeline,
    instanced: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    offsets: Vec<u32>,
    bundle: wgpu::RenderBundle,
}

fn raw_setup() -> Raw {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster_free_block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .expect("no GPU");
    let (device, queue) =
        pollster_free_block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .expect("no device");
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 1920,
            height: 1080,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let stride = device.limits().min_uniform_buffer_offset_alignment.max(32);
    let mut bytes = vec![0u8; (N * stride) as usize];
    for i in 0..N as usize {
        let x = (i % 100) as f32 / 50.0 - 0.99;
        let y = ((i / 100) % 100) as f32 / 50.0 - 0.99;
        let f = [x, y, 0.008, 0.0, (i % 7) as f32 / 7.0, 0.5, 1.0, 1.0];
        for (k, v) in f.iter().enumerate() {
            let at = i * stride as usize + k * 4;
            bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buf, 0, &bytes);
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: wgpu::BufferSize::new(32),
            },
            count: None,
        }],
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buf,
                offset: 0,
                size: wgpu::BufferSize::new(32),
            }),
        }],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = |vs: &str| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    };
    let per_draw = pipeline("vs");
    let instanced = pipeline("vs_inst");
    let offsets: Vec<u32> = (0..N).map(|i| i * stride).collect();
    let mut enc = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
        label: None,
        color_formats: &[Some(format)],
        depth_stencil: None,
        sample_count: 1,
        multiview: None,
    });
    enc.set_pipeline(&per_draw);
    for &off in &offsets {
        enc.set_bind_group(0, &bind_group, &[off]);
        enc.draw(0..3, 0..1);
    }
    let bundle = enc.finish(&wgpu::RenderBundleDescriptor { label: None });
    Raw {
        device,
        queue,
        view,
        per_draw,
        instanced,
        bind_group,
        offsets,
        bundle,
    }
}

#[derive(Clone, Copy)]
enum Mode {
    PerDraw,
    Bundle,
    Instanced,
}

/// One frame of raw wgpu: record and submit.
fn raw_frame(r: &Raw, mode: Mode) {
    let mut encoder = r
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &r.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        match mode {
            Mode::PerDraw => {
                pass.set_pipeline(&r.per_draw);
                for &off in &r.offsets {
                    pass.set_bind_group(0, &r.bind_group, &[off]);
                    pass.draw(0..3, 0..1);
                }
            }
            Mode::Bundle => pass.execute_bundles([&r.bundle]),
            Mode::Instanced => {
                pass.set_pipeline(&r.instanced);
                pass.set_bind_group(0, &r.bind_group, &[0]);
                pass.draw(0..3, 0..N);
            }
        }
    }
    r.queue.submit([encoder.finish()]);
}

/// p50 and p99 of `samples` (microseconds), sorting them in place.
fn percentiles(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_by(f64::total_cmp);
    let at = |p: f64| samples[((samples.len() - 1) as f64 * p).round() as usize];
    (at(0.5), at(0.99))
}

/// Times `frame` (CPU only), waiting for the GPU between frames.
fn measure(name: &str, mut frame: impl FnMut(), mut wait: impl FnMut()) {
    let mut cpu = Vec::with_capacity(FRAMES);
    let mut allocs = 0;
    for i in 0..WARM_UP + FRAMES {
        let a = kiln_alloc::stats();
        let t = Instant::now();
        frame();
        let us = t.elapsed().as_secs_f64() * 1e6;
        let d = kiln_alloc::stats().since(a);
        wait();
        if i >= WARM_UP {
            cpu.push(us);
            allocs += d.heap_requests();
        }
    }
    let (p50, p99) = percentiles(&mut cpu);
    println!(
        "  {name:<36} p50 {p50:>8.1} µs  p99 {p99:>8.1} µs  {:>6.3} µs/triangle  {:>5.1} allocs/frame",
        p50 / f64::from(N),
        allocs as f64 / FRAMES as f64
    );
}

fn main() {
    let raw = raw_setup();
    let gpu = Gpu::headless().expect("no GPU");
    println!(
        "kiln-render draw submission: {N} triangles, 1920x1080 offscreen, {FRAMES} frames\n  GPU: {}",
        gpu.info()
    );
    let wait_raw = || {
        let _ = raw.device.poll(wgpu::PollType::wait_indefinitely());
    };
    measure(
        "raw wgpu, one draw per triangle",
        || raw_frame(&raw, Mode::PerDraw),
        wait_raw,
    );
    measure(
        "raw wgpu, render bundle",
        || raw_frame(&raw, Mode::Bundle),
        wait_raw,
    );
    measure(
        "raw wgpu, one instanced draw",
        || raw_frame(&raw, Mode::Instanced),
        wait_raw,
    );

    let target = Offscreen::new(&gpu, 1920, 1080);
    let mut renderer = TriangleRenderer::new(&gpu, target.format(), N as usize);
    let triangles: Vec<Triangle> = (0..N)
        .map(|i| Triangle {
            center: [(i % 100) as f32 / 30.0 - 1.6, (i / 100) as f32 / 55.0 - 0.9],
            size: 0.01,
            rotation: 0.0,
            color: [1.0, 0.5, 0.2, 1.0],
        })
        .collect();
    measure(
        "kiln TriangleRenderer::draw (+upload)",
        || renderer.draw(&gpu, target.target(), [0.0, 0.0, 0.0, 1.0], &triangles),
        || gpu.wait_idle(),
    );
}

/// wgpu's setup is `async`; on desktop it completes at once.
fn pollster_free_block_on<F: std::future::Future>(f: F) -> F::Output {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut f = std::pin::pin!(f);
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}
