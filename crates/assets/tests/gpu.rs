//! The asset store with a GPU: textures load, stay within the per-frame
//! upload budget (D102), swap in when their file changes (D105), come back
//! after a lost GPU (D106), and an idle frame allocates nothing.
//!
//! A plain program (`harness = false`): the GPU tests run one after
//! another on one GPU, and the counting allocator sees every allocation.
//! Skips without a GPU unless `KILN_REQUIRE_GPU` is set.

#![allow(clippy::unwrap_used, reason = "a test")]

use kiln_alloc::{CountingAlloc, Scope};
use kiln_assets::{AssetKind, Assets, ModelHandle, Name, State};
use kiln_format::material::MaterialInfo;
use kiln_format::model::ModelPart;
use kiln_format::texture::TexelFormat;
use kiln_format::{LooseFileName, journal};
use kiln_math::{LinearRgba, Mat4, Quat, Vec3};
use kiln_render::{
    FrameEncoder, Gpu, Instances, Light, MeshData, MeshRenderer, Offscreen, SceneTargets, Tonemap,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const MODEL: &str = "models/box.gltf";

fn folder(what: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kiln-assets-gpu-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(dir: &Path, name: Name, bytes: &[u8]) {
    let tmp = dir.join("put.tmp");
    std::fs::write(&tmp, bytes).unwrap();
    std::fs::rename(tmp, dir.join(LooseFileName::new(name).as_str())).unwrap();
}

fn texture_file(name: Name, rgba: [u8; 4]) -> Vec<u8> {
    kiln_format::texture::write(
        name,
        1,
        0,
        TexelFormat::Rgba8Srgb,
        4,
        4,
        &[&rgba.repeat(16)],
    )
}

/// A box model whose material multiplies `textures` (base colour,
/// emissive and occlusion maps, so three textures arrive).
fn bake_box(dir: &Path, base: [u8; 4]) -> [Name; 3] {
    let model = Name::new(MODEL);
    let mesh = Name::new("models/box.gltf#mesh/0/0");
    let material = Name::new("models/box.gltf#material/0");
    let textures = [
        Name::new("textures/base.png"),
        Name::new("textures/glow.png"),
        Name::new("textures/ao.png"),
    ];
    put(dir, textures[0], &texture_file(textures[0], base));
    put(dir, textures[1], &texture_file(textures[1], [0, 0, 0, 255]));
    put(
        dir,
        textures[2],
        &texture_file(textures[2], [255, 255, 255, 255]),
    );
    let info = MaterialInfo {
        base_color_texture: textures[0].to_bits(),
        emissive_texture: textures[1].to_bits(),
        occlusion_texture: textures[2].to_bits(),
        ..MaterialInfo::default()
    };
    put(dir, material, &info.write(material, 1, 0));
    let cube = MeshData::cube();
    put(
        dir,
        mesh,
        &kiln_format::mesh::write(mesh, 1, 0, &cube.vertices, &cube.indices, material),
    );
    let part = ModelPart::new(mesh, material, Vec3::ZERO, Quat::IDENTITY, Vec3::splat(2.0));
    put(dir, model, &kiln_format::model::write(model, 1, 0, &[part]));
    let mut j = journal::header(1).to_vec();
    j.extend_from_slice(&journal::entry(1, Name::NONE));
    std::fs::write(dir.join(journal::JOURNAL_FILE), j).unwrap();
    textures
}

/// A renderer drawing one model into a 64 × 64 target.
struct View {
    target: Offscreen,
    scene: SceneTargets,
    renderer: MeshRenderer,
    instances: Instances,
    placed: u64,
}

impl View {
    fn new(gpu: &Gpu) -> View {
        let target = Offscreen::new(gpu, 64, 64);
        let mut scene = SceneTargets::new(gpu, target.format(), false);
        scene.set_tonemapping(gpu, Tonemap::Clamp, 1.0);
        scene.resize(gpu, 64, 64);
        let mut renderer = MeshRenderer::new(gpu, scene.format());
        renderer.set_light(Light {
            direction: -Vec3::Z,
            sun: LinearRgba::WHITE,
            ambient: LinearRgba::BLACK,
        });
        View {
            target,
            scene,
            renderer,
            instances: Instances::new(),
            placed: 0,
        }
    }

    /// One frame: the store's update, then the model drawn. Returns the
    /// centre pixel.
    fn frame(&mut self, gpu: &Gpu, assets: &mut Assets, model: ModelHandle) -> [u8; 4] {
        if assets.model_version(model) != self.placed {
            self.placed = assets.model_version(model);
            self.instances = Instances::new();
            for p in assets.parts(model) {
                self.instances
                    .add(p.mesh, p.place(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE));
            }
        }
        let proj = Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1);
        let vp = proj * Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        let mut f = FrameEncoder::new(gpu, None);
        assets.update(&mut f);
        let s = assets.stores().unwrap();
        self.renderer.prepare(
            &mut f,
            s.meshes,
            s.materials,
            s.textures,
            &mut self.instances,
            &vp,
        );
        {
            let mut pass = f.pass(self.scene.target(), Some(LinearRgba::BLACK), "scene");
            self.renderer.draw(&mut pass);
        }
        {
            let mut pass = f.pass(self.target.target(), None, "tonemap");
            self.scene.tonemap(&mut pass);
        }
        f.submit();
        let mut pixels = Vec::new();
        self.target.read_pixels(gpu, &mut pixels);
        let i = (32 * 64 + 32) * 4;
        pixels[i..i + 4].try_into().unwrap()
    }
}

/// Frames until `done`, at most 5 s.
fn frames_until(
    gpu: &Gpu,
    assets: &mut Assets,
    view: &mut View,
    model: ModelHandle,
    mut done: impl FnMut(&Assets, [u8; 4]) -> bool,
) -> u32 {
    for n in 1..=500 {
        let px = view.frame(gpu, assets, model);
        if done(assets, px) {
            return n;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("not within 5 s");
}

fn textures_load_within_the_budget(gpu: &Gpu) {
    let dir = folder("budget");
    let textures = bake_box(&dir, [0, 255, 0, 255]);
    let mut assets = Assets::open(&dir).unwrap();
    // Each texture is 4 rows of 256 bytes: one fits a frame, two don't.
    assets.set_upload_budget(1500);
    assets.setup_gpu(gpu);
    let model = assets.load_model(Name::new(MODEL));
    let mut view = View::new(gpu);
    let mut most = 0;
    let n = frames_until(gpu, &mut assets, &mut view, model, |a, px| {
        most = most.max(a.stats().uploaded);
        px == [0, 255, 0, 255] && a.stats().loading == 0
    });
    assert_eq!(most, 1024, "one texture a frame");
    assert!(n >= 3, "three textures: at least three frames ({n})");
    for t in textures {
        assert_eq!(assets.state(t, AssetKind::Texture), Some(State::Ready));
    }
    assert_eq!(assets.stats().gpu_bytes, 3 * 1024);
    eprintln!("gpu: textures arrived over {n} frames");
}

/// D105: the baker rewrites a texture and journals it; the next frames
/// draw the new one through the same handles.
fn a_saved_texture_swaps_in(gpu: &Gpu) {
    let dir = folder("swap");
    let textures = bake_box(&dir, [0, 255, 0, 255]);
    let mut assets = Assets::open(&dir).unwrap();
    assets.setup_gpu(gpu);
    let model = assets.load_model(Name::new(MODEL));
    let mut view = View::new(gpu);
    frames_until(gpu, &mut assets, &mut view, model, |_, px| {
        px == [0, 255, 0, 255]
    });
    let mesh = assets.parts(model)[0].mesh;
    put(
        &dir,
        textures[0],
        &texture_file(textures[0], [0, 0, 255, 255]),
    );
    let mut j = journal::header(1).to_vec();
    j.extend_from_slice(&journal::entry(1, Name::NONE));
    j.extend_from_slice(&journal::entry(2, textures[0]));
    j.extend_from_slice(&journal::entry(3, Name::NONE));
    std::fs::write(dir.join(journal::JOURNAL_FILE), j).unwrap();
    frames_until(gpu, &mut assets, &mut view, model, |_, px| {
        px == [0, 0, 255, 255]
    });
    assert_eq!(assets.parts(model)[0].mesh, mesh, "the same handles");
    assert_eq!(
        assets.stats().gpu_bytes,
        3 * 1024,
        "the old texture's bytes went"
    );
}

/// An idle frame's `update` allocates nothing, in any scope.
fn idle_frames_allocate_nothing(gpu: &Gpu) {
    let dir = folder("idle");
    bake_box(&dir, [0, 255, 0, 255]);
    let mut assets = Assets::open(&dir).unwrap();
    assets.setup_gpu(gpu);
    let model = assets.load_model(Name::new(MODEL));
    let mut view = View::new(gpu);
    frames_until(gpu, &mut assets, &mut view, model, |_, px| {
        px == [0, 255, 0, 255]
    });
    for _ in 0..20 {
        let mut f = FrameEncoder::new(gpu, None);
        let before = kiln_alloc::scoped_stats();
        assets.update(&mut f);
        let d = kiln_alloc::scoped_stats().since(&before);
        f.submit();
        for scope in [Scope::Kiln, Scope::Assets, Scope::Renderer] {
            assert_eq!(d.scope(scope).allocs, 0, "{scope:?}");
        }
    }
}

/// D106: after a lost GPU, `setup_gpu` on the new one reads every texture
/// again; meshes and materials were kept.
fn a_lost_gpu_reads_textures_again(gpu: &Gpu) {
    let dir = folder("lost");
    bake_box(&dir, [255, 0, 0, 255]);
    let mut assets = Assets::open(&dir).unwrap();
    let lost = Gpu::headless().unwrap();
    assets.setup_gpu(&lost);
    let model = assets.load_model(Name::new(MODEL));
    {
        let mut view = View::new(&lost);
        frames_until(&lost, &mut assets, &mut view, model, |_, px| {
            px == [255, 0, 0, 255]
        });
    }
    lost.simulate_loss();
    assert!(lost.is_lost());
    drop(lost);
    assets.setup_gpu(gpu);
    assert_eq!(
        assets.state(Name::new("textures/base.png"), AssetKind::Texture),
        Some(State::Loading)
    );
    let mut view = View::new(gpu);
    let n = frames_until(gpu, &mut assets, &mut view, model, |_, px| {
        px == [255, 0, 0, 255]
    });
    eprintln!("gpu: back after {n} frames");
}

/// `wait` returns while textures are held back for frames (D107): the
/// loader keeps serving other requests behind them.
fn wait_returns_while_textures_are_held(gpu: &Gpu) {
    let dir = folder("held");
    bake_box(&dir, [0, 255, 0, 255]);
    let mut assets = Assets::open(&dir).unwrap();
    // Room for one texture ahead of the frames.
    assets.set_upload_budget(1);
    assets.setup_gpu(gpu);
    let model = assets.load_model(Name::new(MODEL));
    assets.wait();
    assert_eq!(assets.parts(model).len(), 1);
    assert!(assets.stats().loading > 0, "textures wait for frames");
    let mut view = View::new(gpu);
    let mut most = 0;
    frames_until(gpu, &mut assets, &mut view, model, |a, px| {
        most = most.max(a.stats().uploaded);
        px == [0, 255, 0, 255] && a.stats().loading == 0
    });
    assert_eq!(most, 1024, "one a frame");
}

fn main() {
    let gpu = match Gpu::headless() {
        Ok(gpu) => gpu,
        Err(e) if std::env::var_os("KILN_REQUIRE_GPU").is_none() => {
            eprintln!("gpu: skipping the asset GPU tests: {e}");
            return;
        }
        Err(e) => panic!("no GPU, and KILN_REQUIRE_GPU is set: {e}"),
    };
    eprintln!("gpu: on {}", gpu.info());
    if !kiln_render::Textures::new(&gpu).is_bindless() {
        eprintln!("gpu: no bindless textures here (colours only): skipping");
        return;
    }
    type Test = (&'static str, fn(&Gpu));
    let tests: [Test; 5] = [
        (
            "wait_returns_while_textures_are_held",
            wait_returns_while_textures_are_held,
        ),
        (
            "textures_load_within_the_budget",
            textures_load_within_the_budget,
        ),
        ("a_saved_texture_swaps_in", a_saved_texture_swaps_in),
        ("idle_frames_allocate_nothing", idle_frames_allocate_nothing),
        (
            "a_lost_gpu_reads_textures_again",
            a_lost_gpu_reads_textures_again,
        ),
    ];
    for (name, test) in tests {
        eprintln!("gpu: {name} ...");
        test(&gpu);
        gpu.wait_idle();
    }
    eprintln!("gpu: ok ({} tests)", tests.len());
}
