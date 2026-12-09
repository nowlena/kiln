//! Phase 10's load (D74–D78): `cargo bench -p kiln-render --bench meshes`,
//! or on Windows `cargo bench --target x86_64-pc-windows-gnullvm -p
//! kiln-render --bench meshes`. Choose the API with `WGPU_BACKEND`.
//!
//! D74's scene: 100,000 cubes in a 400 × 40 × 400 m box, drawn into a
//! 1920 × 1080 HDR scene (MSAA 4× unless said) and tonemapped, from three
//! cameras: *forward* (in the field), *overview* (all of it in view) and
//! *sky* (almost nothing in view).
//!
//! - "write" is the game's side: changing instances in normal memory.
//! - "cpu" is kiln's: `prepare` (upload what changed, record the cull),
//!   the scene pass, the tonemap pass and the submit.
//! - "gpu" is the GPU's own time for the frame, from a `GpuTimer`.
//!
//! p50 (and p99 for cpu) of 200 frames after 30 warm-up frames, waiting
//! for the GPU after each. Allocations are wgpu's, per frame; kiln's own
//! are printed apart and must be 0.

use kiln_alloc::{CountingAlloc, Scope};
use kiln_math::{Color, LinearRgba, Mat4, Quat, Rng, Vec3};
use kiln_render::{
    Blend, FrameEncoder, Gpu, GpuTimer, Instance, InstanceRun, Instances, Materials, MeshData,
    MeshHandle, MeshRenderer, Meshes, Offscreen, SceneTargets, Textures,
};
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const N: usize = 100_000;
const FRAMES: usize = 200;
const WARM_UP: usize = 30;

/// What a frame changes before drawing.
#[derive(Clone, Copy, PartialEq)]
enum Change {
    Nothing,
    /// 1,000 instances side by side (4 of the 391 blocks of 256): how a
    /// game's moving things sit when they are added together.
    OnePercent,
    /// One instance in 100, spread evenly: the worst case, since every
    /// 256-slot block has a change and all of it is sent (D84).
    Scattered,
    /// Every instance, written through `run_mut`.
    All,
    /// D112's hand-off: frames at 144 Hz, a 60 Hz tick every 2.4 frames
    /// writes every instance; every frame blends the last two by alpha.
    Ticks144,
    /// Nothing written, every frame blended at alpha 0.5: the blend's own
    /// cost in the cull.
    BlendOnly,
}

struct World {
    scene: SceneTargets,
    meshes: MeshRenderer,
    store: Meshes,
    materials: Materials,
    textures: Textures,
    instances: Instances,
    run: InstanceRun,
}

fn cube_at(r: &mut Rng) -> Instance {
    let position = Vec3::new(
        r.range_f32(-200.0, 200.0),
        r.range_f32(0.0, 40.0),
        r.range_f32(-200.0, 200.0),
    );
    #[allow(clippy::cast_possible_truncation, reason = "a byte")]
    let tint = Color::rgb(r.below(256) as u8, r.below(256) as u8, 200);
    Instance::new(position)
        .with_rotation(Quat::from_rotation_y(r.range_f32(0.0, 6.0)))
        .with_tint(tint)
}

/// D74's field, as one run of instances shared out among `shapes` meshes
/// (`shapes` equal parts, so 8 shapes are 8 batches of 12,500).
fn world(gpu: &Gpu, target: &Offscreen, msaa: bool, shapes: usize, fallback: bool) -> World {
    let mut scene = SceneTargets::new(gpu, target.format(), msaa);
    let (w, h) = target.size();
    scene.resize(gpu, w, h);
    let mut meshes = MeshRenderer::new(gpu, scene.format());
    if fallback {
        meshes.draw_batch_by_batch();
    }
    let mut store = Meshes::new();
    let handles: Vec<MeshHandle> = (0..shapes).map(|_| store.add(MeshData::cube())).collect();
    let mut instances = Instances::with_capacity(N);
    let run = instances.add_run(handles[0], N);
    let mut r = Rng::new(74);
    for slot in instances.run_mut(run) {
        *slot = cube_at(&mut r);
    }
    for i in 0..N {
        let h = instances.handle_in_run(run, i).unwrap();
        instances.set_mesh(h, handles[i * shapes / N]);
    }
    World {
        scene,
        meshes,
        store,
        materials: Materials::new(),
        textures: Textures::new(gpu),
        instances,
        run,
    }
}

fn percentiles(samples: &mut [f64]) -> (f64, f64) {
    if samples.is_empty() {
        return (f64::NAN, f64::NAN);
    }
    samples.sort_by(f64::total_cmp);
    (
        samples[samples.len() / 2],
        samples[samples.len() * 99 / 100],
    )
}

/// Runs the frames and prints a row. `draw: false` leaves the scene and
/// tonemap passes out: the upload and the cull alone.
#[allow(clippy::too_many_arguments, reason = "a benchmark's knobs")]
fn measure(
    name: &str,
    gpu: &Gpu,
    target: &Offscreen,
    timer: &mut GpuTimer,
    world: &mut World,
    view_proj: &Mat4,
    change: Change,
    draw: bool,
) {
    let World {
        scene,
        meshes,
        store,
        materials,
        textures,
        instances,
        run,
    } = world;
    let (mut write_us, mut cpu_us, mut gpu_us) = (Vec::new(), Vec::new(), Vec::new());
    let (mut wgpu_allocs, mut kiln_allocs) = (0u64, 0u64);
    for i in 0..WARM_UP + FRAMES {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        match change {
            Change::Nothing => {}
            Change::OnePercent | Change::Scattered => {
                for k in 0..N / 100 {
                    let slot = if change == Change::Scattered {
                        k * 100 + i % 100
                    } else {
                        (i * 7919 + k) % N
                    };
                    let h = instances.handle_in_run(*run, slot).unwrap();
                    let mut v = *instances.get(h).unwrap();
                    v.set_position(v.position() + Vec3::new(0.0, 0.01, 0.0));
                    instances.set(h, v);
                }
            }
            Change::All => {
                for v in instances.run_mut(*run) {
                    v.set_position(v.position() + Vec3::new(0.0, 0.001, 0.0));
                }
            }
            Change::Ticks144 => {
                let ticked = i == 0 || (i * 60) / 144 != ((i - 1) * 60) / 144;
                if ticked {
                    for v in instances.run_mut(*run) {
                        v.set_position(v.position() + Vec3::new(0.0, 0.01, 0.0));
                    }
                }
            }
            Change::BlendOnly => {}
        }
        #[allow(clippy::cast_precision_loss, reason = "small counts")]
        let blend = match change {
            Change::Ticks144 => Blend {
                alpha: ((i * 60) % 144) as f32 / 144.0,
                tick: (i * 60 / 144) as u64,
            },
            Change::BlendOnly => Blend {
                alpha: 0.5,
                tick: 0,
            },
            _ => Blend::default(),
        };
        let wrote = t.elapsed().as_secs_f64() * 1e6;
        let a = kiln_alloc::scoped_stats();
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        let mut frame = FrameEncoder::new(gpu, Some(timer));
        frame.set_blend(blend);
        meshes.prepare(&mut frame, store, materials, textures, instances, view_proj);
        if draw {
            {
                let mut pass = frame.pass(scene.target(), Some(LinearRgba::BLACK), "scene");
                meshes.draw(&mut pass);
            }
            let mut pass = frame.pass(target.target(), None, "tonemap");
            scene.tonemap(&mut pass);
        }
        frame.submit();
        let cpu = t.elapsed().as_secs_f64() * 1e6;
        let d = kiln_alloc::scoped_stats().since(&a);
        gpu.wait_idle();
        if i >= WARM_UP {
            write_us.push(wrote);
            cpu_us.push(cpu);
            wgpu_allocs += d.scope(Scope::Renderer).heap_requests();
            kiln_allocs += d.scope(Scope::Kiln).heap_requests();
            if let Some(g) = timer.last_frame_us() {
                gpu_us.push(f64::from(g));
            }
        }
    }
    let visible = meshes.read_stats(gpu, instances).visible;
    let (w50, _) = percentiles(&mut write_us);
    let (c50, c99) = percentiles(&mut cpu_us);
    let g = if gpu_us.is_empty() {
        "    n/a".to_string()
    } else {
        format!("{:>7.1}", percentiles(&mut gpu_us).0)
    };
    #[allow(clippy::cast_precision_loss, reason = "small counts")]
    let per = |n: u64| n as f64 / FRAMES as f64;
    println!(
        "  {name:<34} {visible:>6} visible  write {w50:>6.1}  cpu p50 {c50:>6.1} p99 {c99:>6.1}  gpu {g} µs  wgpu {:>5.1} allocs  kiln {}",
        per(wgpu_allocs),
        per(kiln_allocs)
    );
}

fn main() {
    let gpu = match Gpu::headless() {
        Ok(g) => g,
        Err(e) => {
            println!("meshes: no GPU ({e}); nothing measured");
            return;
        }
    };
    println!("meshes: {N} cubes at 1920 x 1080 on {}", gpu.info());
    let target = Offscreen::new(&gpu, 1920, 1080);
    let mut timer = GpuTimer::new(&gpu);
    let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
    let look = |eye: Vec3, dir: Vec3| proj * Mat4::look_to_rh(eye, dir, Vec3::Y);
    let forward = look(Vec3::new(0.0, 2.0, 0.0), Vec3::new(0.3, -0.1, -1.0));
    let overview = look(Vec3::new(0.0, 250.0, 420.0), Vec3::new(0.0, -0.5, -1.0));
    let sky = look(Vec3::new(0.0, 2.0, 0.0), Vec3::new(0.0, 1.0, -0.05));

    let mut w = world(&gpu, &target, true, 1, false);
    let mut row = |name: &str, w: &mut World, vp: &Mat4, change: Change, draw: bool| {
        measure(name, &gpu, &target, &mut timer, w, vp, change, draw);
    };
    println!("\nthe cameras (nothing changed, MSAA 4x):");
    row("forward", &mut w, &forward, Change::Nothing, true);
    row("overview", &mut w, &overview, Change::Nothing, true);
    row("sky", &mut w, &sky, Change::Nothing, true);
    println!("\nthe cull alone (no scene pass):");
    row(
        "forward, cull only",
        &mut w,
        &forward,
        Change::Nothing,
        false,
    );
    row(
        "overview, cull only",
        &mut w,
        &overview,
        Change::Nothing,
        false,
    );
    println!("\nchanges (forward): what a frame costs when instances move (D75, D84):");
    let one = Change::OnePercent;
    row("1% changed, together", &mut w, &forward, one, true);
    let scattered = Change::Scattered;
    row("1% changed, scattered", &mut w, &forward, scattered, true);
    row("all changed (4.8 MB)", &mut w, &forward, Change::All, true);
    row(
        "all changed, cull only",
        &mut w,
        &forward,
        Change::All,
        false,
    );
    println!("\nthe hand-off (D112): previous + current on the GPU, blended in the cull:");
    let blend = Change::BlendOnly;
    row("overview, alpha 0.5", &mut w, &overview, blend, true);
    row(
        "overview, alpha 0.5, cull only",
        &mut w,
        &overview,
        blend,
        false,
    );
    let ticks = Change::Ticks144;
    row(
        "144 Hz, all written each tick",
        &mut w,
        &forward,
        ticks,
        true,
    );
    row("144 Hz, ... cull only", &mut w, &forward, ticks, false);
    drop(w);

    println!("\nwithout MSAA:");
    let mut w = world(&gpu, &target, false, 1, false);
    row("forward", &mut w, &forward, Change::Nothing, true);
    row("overview", &mut w, &overview, Change::Nothing, true);
    drop(w);

    println!("\n8 meshes of 12,500 (D74's open question: one big draw against eight):");
    let mut w = world(&gpu, &target, true, 8, false);
    row(
        "forward, 8 batches",
        &mut w,
        &forward,
        Change::Nothing,
        true,
    );
    row(
        "overview, 8 batches",
        &mut w,
        &overview,
        Change::Nothing,
        true,
    );
    drop(w);

    println!("\nbatch by batch (no INDIRECT_FIRST_INSTANCE, D85):");
    let mut w = world(&gpu, &target, true, 8, true);
    row(
        "forward, 8 batches",
        &mut w,
        &forward,
        Change::Nothing,
        true,
    );
    row(
        "overview, 8 batches",
        &mut w,
        &overview,
        Change::Nothing,
        true,
    );
    let mut w = world(&gpu, &target, true, 200, true);
    row(
        "overview, 200 batches",
        &mut w,
        &overview,
        Change::Nothing,
        true,
    );
    let mut w = world(&gpu, &target, true, 200, false);
    row(
        "overview, 200, multi-draw",
        &mut w,
        &overview,
        Change::Nothing,
        true,
    );
}
