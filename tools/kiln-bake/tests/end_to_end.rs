//! Phase 11's "done when", as a test: the sandbox's demo sources (a real
//! glTF scene with textures) bake, load through the asset store as a game
//! loads them, and a source saved while `--watch` runs reaches the
//! running store behind the same handle (D105).
#![cfg(unix)]

use kiln_assets::{AssetKind, Assets, Name, State};
use kiln_bake::watch::watch;
use kiln_bake::{Options, bake};
use kiln_render::{AlphaMode, FrameEncoder, Gpu};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn sources() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../games/sandbox/assets")
}

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn copy_dir(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), target).unwrap();
        }
    }
}

#[test]
fn the_sandbox_scene_bakes_and_loads() {
    let out = dir("e2e-baked");
    let report = bake(&sources(), &out, &Options::default()).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // 13, Phase 13's course (its empty model and its level) and Phase
    // 14's music.
    assert_eq!(report.assets, 16);

    let mut assets = Assets::open(&out).unwrap();
    let crate_ = assets.load_model(Name::new("models/crate.gltf"));
    let plant = assets.load_model(Name::new("Models/Plant.glTF"));
    assets.wait();
    assert_eq!(assets.problems(), "");
    assert_eq!(assets.parts(crate_).len(), 1);
    // The pot, and the leaves (a child node, moved up and turned).
    let parts = assets.parts(plant).to_vec();
    assert_eq!(parts.len(), 2);
    let leaves = parts
        .iter()
        .find(|p| p.translation.y > 0.3)
        .expect("the leaves");
    let m = assets.meshes().material(leaves.mesh).unwrap();
    let m = *assets.materials().get(m).unwrap();
    assert_eq!((m.alpha, m.double_sided), (AlphaMode::Mask, true));
    assert!(m.base_color_texture.is_some());
    let crate_mesh = assets.parts(crate_)[0].mesh;
    let m = assets.meshes().material(crate_mesh).unwrap();
    let m = *assets.materials().get(m).unwrap();
    assert!(m.base_color_texture.is_some() && m.normal_texture.is_some());
    assert_eq!(
        assets.label(Name::new("textures/crate_n.png")),
        Some("textures/crate_n.png")
    );

    // Phase 12: the arena's scene, its towers and the props under them.
    let level = assets.load_scene(Name::new("levels/arena.scene"));
    assets.wait();
    let scene = assets.scene(level).expect("the arena");
    let kinds = |k: &str| {
        scene
            .nodes
            .iter()
            .filter(|n| n.kind() == Name::new(k))
            .count()
    };
    assert_eq!((kinds("tower"), kinds("prop")), (3, 6));
    let west = scene.nodes[0];
    assert_eq!(scene.text(west.name()), Some("west"));
    assert_eq!(scene.nodes[1].parent(), Some(0));
    assert_eq!(west.model(), Name::new("models/crate.gltf"));

    // Phase 13: the course's collision-only mesh is a level (no mesh
    // file), equal to the one the sandbox builds from the same triangles.
    let course = assets.load_level(Name::new("levels/course.gltf#level"));
    assets.wait();
    let baked = assets.level(course).expect("the course's level");
    let bin = std::fs::read(sources().join("levels/course.bin")).unwrap();
    let f: Vec<f32> = bin
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let v = |i: usize| kiln_math::Vec3::new(f[i], f[i + 1], f[i + 2]);
    let tris: Vec<kiln_physics::Triangle> = (0..f.len() / 9)
        .map(|t| kiln_physics::Triangle::new(v(t * 9), v(t * 9 + 3), v(t * 9 + 6)))
        .collect();
    assert_eq!(*baked, kiln_physics::Level::build(&tris));
    // Phase 14: the music, 12 s at 16 kHz, is 48 kHz QOA (over 10 s).
    let music = assets.load_sound(Name::new("sounds/music.wav"));
    assets.wait();
    assert!(assets.sounds().is_ready(music));
    assert!((assets.sounds().seconds(music) - 12.0).abs() < 1e-3);
    let baked = std::fs::metadata(kiln_bake::out::path_of(&out, Name::new("sounds/music.wav")))
        .unwrap()
        .len();
    assert!(baked < 12 * 48_000 * 2 / 4, "QOA: {baked} bytes");
    let mesh = Name::new("levels/course.gltf#mesh/0/0");
    assert!(
        !kiln_bake::out::path_of(&out, mesh).exists(),
        "a mesh file for collision only"
    );

    // With a GPU, the textures arrive too.
    let Ok(gpu) = Gpu::headless() else {
        eprintln!("no GPU: textures not checked");
        return;
    };
    assets.setup_gpu(&gpu);
    for _ in 0..500 {
        let mut f = FrameEncoder::new(&gpu, None);
        assets.update(&mut f);
        f.submit();
        if assets.stats().loading == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let st = assets.stats();
    // 13, and the music.
    assert_eq!((st.loading, st.ready, st.failed), (0, 14, 0), "{st:?}");
    for t in [
        "textures/crate.png",
        "textures/crate_n.png",
        "textures/leaf.png",
    ] {
        assert_eq!(
            assets.state(Name::new(t), AssetKind::Texture),
            Some(State::Ready)
        );
    }
}

/// D105: `kiln-bake --watch` rebakes a saved source, journals it, and the
/// loader swaps it in. Prints the save-to-store time.
#[test]
fn a_saved_source_reaches_the_running_store() {
    let src = dir("e2e-watch-src");
    let out = dir("e2e-watch-out");
    copy_dir(&sources(), &src);
    {
        let (src, out) = (src.clone(), out.clone());
        // Runs until the test process ends.
        std::thread::spawn(move || watch(&src, &out, &Options::default(), |_| {}));
    }
    // The first bake.
    let journal = out.join(kiln_format::journal::JOURNAL_FILE);
    for _ in 0..500 {
        if journal.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut assets = Assets::open(&out).unwrap();
    let show = assets.load_data(Name::new("data/showcase.txt"));
    assets.wait();
    assert_eq!(assets.data_version(show), 1);
    // Let the watcher's own first events settle.
    std::thread::sleep(Duration::from_millis(400));

    let mut times = Vec::new();
    for round in 0..3 {
        let text = format!("# round {round}\nmodels/crate.gltf 0 0 0 0 1\n");
        #[allow(clippy::disallowed_methods, reason = "timing the round trip")]
        let saved = Instant::now();
        std::fs::write(src.join("data/showcase.txt"), &text).unwrap();
        loop {
            assets.poll();
            if assets.data_version(show) == round + 2 {
                break;
            }
            assert!(saved.elapsed() < Duration::from_secs(10), "no reload");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(assets.data(show), Some(text.as_bytes()));
        times.push(saved.elapsed().as_secs_f64() * 1e3);
    }
    eprintln!("save to store: {times:.0?} ms (150 ms of it the watcher's settle time)");
}
