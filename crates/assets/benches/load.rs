//! Phase 11's load (D99–D102): `cargo bench -p kiln-assets`, or on
//! Windows `cargo bench --target x86_64-pc-windows-gnullvm -p
//! kiln-assets`. Needs a GPU.
//!
//! Loads a whole asset set through [`Assets`] while frames run back to
//! back, and reports:
//!
//! - "load": open to every asset ready, and the rate in MB/s of file bytes;
//! - "frames": how many frames it took;
//! - "update": the main thread's cost of `Assets::update` per frame
//!   (installing arrivals and recording texture copies), p50 and worst;
//! - "frame": update + submit + the GPU finishing the frame (`wait_idle`):
//!   the worst, against an idle frame's p50, is the hitch loading adds;
//! - "MB/frame": the most texture bytes copied in one frame.
//!
//! The set is `KILN_BENCH_ASSETS` (a baked folder: every asset in its
//! `names.txt` is loaded), or else a synthetic one written to the temp
//! folder: 100 BC7 textures of 1024² with mips (133 MB) and 50 meshes of
//! 10,000 vertices. Run three times; the first may read from disk, the
//! others from the OS's file cache.

use kiln_alloc::CountingAlloc;
use kiln_assets::{AssetKind, Assets, Name};
use kiln_format::texture::{TexelFormat, full_mip_count};
use kiln_format::{LooseFileName, Vertex};
use kiln_math::{Rng, Vec2, Vec3};
use kiln_render::{FrameEncoder, Gpu};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const TEXTURES: usize = 100;
const MESHES: usize = 50;

/// Writes the synthetic set once (a marker file says it's complete).
fn synthetic() -> PathBuf {
    let dir = std::env::temp_dir().join("kiln-bench-assets-v1");
    let done = dir.join("complete");
    if done.exists() {
        return dir;
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut rng = Rng::new(11);
    let mut names = String::new();
    for i in 0..TEXTURES {
        let name = format!("textures/t{i}.png");
        let n = Name::new(&name);
        let side = 1024u32;
        let levels: Vec<Vec<u8>> = (0..full_mip_count(side, side))
            .map(|l| {
                let s = (side >> l).max(1).div_ceil(4);
                (0..s * s * 16).map(|_| rng.next_u32() as u8).collect()
            })
            .collect();
        let refs: Vec<&[u8]> = levels.iter().map(Vec::as_slice).collect();
        let bytes = kiln_format::texture::write(n, 1, 0, TexelFormat::Bc7Srgb, side, side, &refs);
        std::fs::write(dir.join(LooseFileName::new(n).as_str()), bytes).unwrap();
        names.push_str(&format!("{:016x} texture {name}\n", n.to_bits()));
    }
    for i in 0..MESHES {
        let name = format!("models/m.gltf#mesh/{i}/0");
        let n = Name::new(&name);
        let vertices: Vec<Vertex> = (0..10_000)
            .map(|_| {
                let p = Vec3::new(rng.next_f32(), rng.next_f32(), rng.next_f32());
                Vertex::new(p, Vec3::Y, Vec2::new(p.x, p.z))
            })
            .collect();
        let indices: Vec<u32> = (0..30_000).map(|_| rng.below(10_000)).collect();
        let bytes = kiln_format::mesh::write(n, 1, 0, &vertices, &indices, Name::NONE);
        std::fs::write(dir.join(LooseFileName::new(n).as_str()), bytes).unwrap();
        names.push_str(&format!("{:016x} mesh {name}\n", n.to_bits()));
    }
    std::fs::write(dir.join("names.txt"), names).unwrap();
    std::fs::write(done, b"").unwrap();
    dir
}

/// Every asset `names.txt` lists, with its kind.
fn listed(dir: &Path) -> Vec<(Name, AssetKind)> {
    let text = std::fs::read_to_string(dir.join("names.txt")).unwrap();
    text.lines()
        .filter_map(|l| {
            let mut w = l.split(' ');
            let n = Name::from_bits(u64::from_str_radix(w.next()?, 16).ok()?);
            let k = match w.next()? {
                "texture" => AssetKind::Texture,
                "mesh" => AssetKind::Mesh,
                "material" => AssetKind::Material,
                "model" => AssetKind::Model,
                _ => AssetKind::Data,
            };
            Some((n, k))
        })
        .collect()
}

fn file_bytes(dir: &Path, names: &[(Name, AssetKind)]) -> u64 {
    names
        .iter()
        .map(|(n, _)| {
            std::fs::metadata(dir.join(LooseFileName::new(*n).as_str())).map_or(0, |m| m.len())
        })
        .sum()
}

fn pct(v: &mut [f64], p: usize) -> f64 {
    v.sort_by(f64::total_cmp);
    v[(v.len() - 1) * p / 100]
}

#[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
fn now() -> Instant {
    Instant::now()
}

/// An idle frame (nothing arriving): its p50 in µs.
fn idle_frame(gpu: &Gpu, assets: &mut Assets) -> (f64, f64) {
    let mut frame = Vec::new();
    let mut update = Vec::new();
    for _ in 0..200 {
        let t = now();
        let mut f = FrameEncoder::new(gpu, None);
        let u = now();
        assets.update(&mut f);
        update.push(u.elapsed().as_secs_f64() * 1e6);
        f.submit();
        gpu.wait_idle();
        frame.push(t.elapsed().as_secs_f64() * 1e6);
    }
    (pct(&mut frame, 50), pct(&mut update, 50))
}

/// `paced`: frames start every 6.94 ms (a 144 Hz game), instead of back
/// to back.
fn run(gpu: &Gpu, dir: &Path, names: &[(Name, AssetKind)], budget: u64, paced: bool, label: &str) {
    let bytes = file_bytes(dir, names);
    let start = now();
    let mut assets = Assets::open(dir).unwrap();
    assets.set_upload_budget(budget);
    assets.setup_gpu(gpu);
    for &(n, k) in names {
        match k {
            AssetKind::Texture => drop(assets.load_texture(n)),
            AssetKind::Mesh => drop(assets.load_mesh(n)),
            AssetKind::Material => drop(assets.load_material(n)),
            AssetKind::Model => drop(assets.load_model(n)),
            AssetKind::Data => drop(assets.load_data(n)),
            AssetKind::Scene => drop(assets.load_scene(n)),
            AssetKind::Level => drop(assets.load_level(n)),
            AssetKind::Sound => drop(assets.load_sound(n)),
        }
    }
    let (mut update, mut frame, mut submit) = (Vec::new(), Vec::new(), Vec::new());
    // (bytes copied, frame µs) of frames that copied textures.
    let mut copies: Vec<(u64, f64)> = Vec::new();
    let mut most = 0u64;
    loop {
        let t = now();
        let mut f = FrameEncoder::new(gpu, None);
        let u = now();
        assets.update(&mut f);
        update.push(u.elapsed().as_secs_f64() * 1e6);
        let sub = now();
        f.submit();
        submit.push(sub.elapsed().as_secs_f64() * 1e6);
        gpu.wait_idle();
        frame.push(t.elapsed().as_secs_f64() * 1e6);
        let s = assets.stats();
        most = most.max(s.uploaded);
        if s.uploaded > 0 {
            copies.push((s.uploaded, *frame.last().unwrap()));
        }
        if s.loading == 0 && s.held == 0 {
            break;
        }
        assert!(start.elapsed().as_secs() < 60, "not loaded in 60 s: {s:?}");
        if paced {
            let spent = t.elapsed().as_secs_f64();
            std::thread::sleep(std::time::Duration::from_secs_f64(
                (1.0 / 144.0 - spent).max(0.0),
            ));
        }
    }
    let ms = start.elapsed().as_secs_f64() * 1e3;
    let st = assets.stats();
    assert_eq!(st.failed, 0, "{}", assets.problems());
    let (idle, idle_update) = idle_frame(gpu, &mut assets);
    // The frame's time over an idle one, per MB copied, over every frame
    // that copied.
    #[allow(clippy::cast_precision_loss, reason = "megabytes")]
    let per_mb = copies.iter().map(|c| c.1 - idle).sum::<f64>()
        / (copies.iter().map(|c| c.0).sum::<u64>() as f64 / 1e6);
    let frames = frame.len();
    let worst_at = (0..frames)
        .max_by(|&a, &b| frame[a].total_cmp(&frame[b]))
        .unwrap_or(0);
    let (worst_update, worst_submit) = (update[worst_at], submit[worst_at]);
    let submit_worst = pct(&mut submit, 100);
    #[allow(clippy::cast_precision_loss, reason = "megabytes")]
    let (mb, gpu_mb, most_mb) = (
        bytes as f64 / 1e6,
        st.gpu_bytes as f64 / 1e6,
        most as f64 / 1e6,
    );
    println!(
        "{label:<22} load {ms:7.1} ms {:6.0} MB/s  frames {frames:4}  update p50 {:6.1} worst {:7.1} µs (idle {idle_update:.2})  frame p99 {:6.1} worst {:7.1} µs (#{worst_at}: update {worst_update:.0} submit {worst_submit:.0}; idle p50 {idle:.0})  submit worst {submit_worst:.0} µs  MB/frame {most_mb:5.1}  copy {per_mb:4.0} µs/MB  [{mb:.0} MB files, {gpu_mb:.0} MB textures]",
        mb / (ms / 1e3),
        pct(&mut update.clone(), 50),
        pct(&mut update, 100),
        pct(&mut frame.clone(), 99),
        pct(&mut frame, 100),
    );
}

fn main() {
    let gpu = match Gpu::headless() {
        Ok(g) => g,
        Err(e) => {
            println!("no GPU: {e}");
            return;
        }
    };
    println!("on {}", gpu.info());
    let dir = std::env::var_os("KILN_BENCH_ASSETS").map_or_else(synthetic, PathBuf::from);
    let names = listed(&dir);
    println!("{} assets from {}", names.len(), dir.display());
    for i in 0..3 {
        let label = format!("8 MB budget #{i}");
        run(
            &gpu,
            &dir,
            &names,
            kiln_assets::FRAME_UPLOAD_BUDGET,
            false,
            &label,
        );
    }
    for mb in [32, 4, 1] {
        run(
            &gpu,
            &dir,
            &names,
            mb << 20,
            false,
            &format!("{mb} MB budget"),
        );
    }
    run(&gpu, &dir, &names, u64::MAX, false, "no budget");
    for mb in [32, 8, 4] {
        run(
            &gpu,
            &dir,
            &names,
            mb << 20,
            true,
            &format!("144 Hz, {mb} MB budget"),
        );
    }
}
