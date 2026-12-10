//! The store without a GPU: meshes, materials, models and data, from a
//! folder and from a pack; failures; groups; reloads. Textures (which
//! need a GPU) are in `tests/gpu.rs`.

use super::*;
use kiln_format::material::{AlphaMode, MaterialInfo};
use kiln_format::model::ModelPart;
use kiln_format::{BakedFile, LooseFileName, Vertex, Writer, journal};
use kiln_math::Vec2;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// A fresh folder under the system's temp folder.
fn folder(what: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "kiln-assets-{what}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn name_of(file: &[u8]) -> Name {
    BakedFile::parse(file).unwrap().name()
}

fn put(dir: &Path, name: Name, bytes: &[u8]) {
    let tmp = dir.join("put.tmp");
    std::fs::write(&tmp, bytes).unwrap();
    std::fs::rename(tmp, dir.join(LooseFileName::new(name).as_str())).unwrap();
}

fn triangle(material: Name, name: Name) -> Vec<u8> {
    let v = |x: f32, y: f32| Vertex::new(Vec3::new(x, y, 0.0), Vec3::Z, Vec2::new(x, y));
    kiln_format::mesh::write(
        name,
        1,
        0,
        &[v(0.0, 0.0), v(1.0, 0.0), v(0.0, 1.0)],
        &[0, 1, 2],
        material,
    )
}

fn data_file(name: Name, bytes: &[u8]) -> Vec<u8> {
    let mut w = Writer::new(AssetKind::Data, name, 1);
    w.bytes(kiln_format::SectionKind::DATA, bytes);
    w.finish()
}

/// A baked model: two parts sharing a mesh, its material with a texture.
struct Scene {
    model: Name,
    mesh: Name,
    material: Name,
    texture: Name,
    files: Vec<Vec<u8>>,
}

fn scene() -> Scene {
    let model = Name::new("models/a.gltf");
    let mesh = Name::new("models/a.gltf#mesh/0/0");
    let material = Name::new("models/a.gltf#material/0");
    let texture = Name::new("textures/a.png");
    let info = MaterialInfo {
        base_color: [1.0, 0.5, 0.25, 1.0],
        alpha_mode: AlphaMode::Mask as u32,
        alpha_cutoff: 0.3,
        flags: MaterialInfo::DOUBLE_SIDED,
        base_color_texture: texture.to_bits(),
        ..MaterialInfo::default()
    };
    let parts = [
        ModelPart::new(
            mesh,
            material,
            Vec3::new(1.0, 0.0, 0.0),
            Quat::IDENTITY,
            Vec3::ONE,
        ),
        ModelPart::new(
            mesh,
            material,
            Vec3::new(-1.0, 0.0, 0.0),
            Quat::IDENTITY,
            Vec3::splat(2.0),
        ),
    ];
    Scene {
        model,
        mesh,
        material,
        texture,
        files: vec![
            kiln_format::model::write(model, 1, 0, &parts),
            triangle(material, mesh),
            info.write(material, 1, 0),
        ],
    }
}

fn names_txt(dir: &Path, lines: &[(Name, &str, &str)]) {
    let text: String = lines
        .iter()
        .map(|(n, k, l)| format!("{:016x} {k} {l}\n", n.to_bits()))
        .collect();
    std::fs::write(dir.join("names.txt"), text).unwrap();
}

fn check_scene(a: &mut Assets, s: &Scene) {
    let model = a.load_model(s.model);
    assert_eq!(a.state(s.model, AssetKind::Model), Some(State::Loading));
    assert!(a.parts(model).is_empty());
    a.wait();
    assert_eq!(a.state(s.model, AssetKind::Model), Some(State::Ready));
    assert_eq!(a.model_version(model), 1);
    let parts = a.parts(model).to_vec();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].mesh, parts[1].mesh, "one mesh, loaded once");
    assert_eq!(parts[1].scale, Vec3::splat(2.0));
    assert_eq!(a.state(s.mesh, AssetKind::Mesh), Some(State::Ready));
    assert_eq!(a.meshes().get(parts[0].mesh).unwrap().indices, [0, 1, 2]);
    let material = a
        .meshes()
        .material(parts[0].mesh)
        .expect("the mesh's material");
    assert_eq!(
        a.load_material(s.material),
        material,
        "asked again: the same handle"
    );
    let m = *a.materials().get(material).unwrap();
    assert_eq!(m.base_color, LinearRgba::new(1.0, 0.5, 0.25, 1.0));
    assert_eq!(
        (m.alpha, m.alpha_cutoff, m.double_sided),
        (kiln_render::AlphaMode::Mask, 0.3, true)
    );
    let texture = m.base_color_texture.expect("a texture");
    assert_eq!(a.load_texture(s.texture), texture);
    // No GPU here: the texture waits for one.
    assert_eq!(a.state(s.texture, AssetKind::Texture), Some(State::Loading));
    let st = a.stats();
    assert_eq!((st.loading, st.ready, st.failed), (1, 3, 0));
    assert_eq!(st.cpu_bytes, 3 * 24 + 3 * 4 + 2 * size_of::<Part>() as u64);
    assert_eq!(a.problems(), "");
}

#[test]
fn a_model_loads_with_its_mesh_and_material_from_a_folder() {
    let dir = folder("loose");
    let s = scene();
    for f in &s.files {
        let name = name_of(f);
        put(&dir, name, f);
    }
    let mut a = Assets::open(&dir).unwrap();
    check_scene(&mut a, &s);
}

#[test]
fn a_model_loads_the_same_from_a_pack() {
    let dir = folder("pack");
    let s = scene();
    let files: Vec<&[u8]> = s.files.iter().map(Vec::as_slice).collect();
    let mut out = Vec::new();
    kiln_format::pack::write(&mut out, &files).unwrap();
    let pack = dir.join("game.kilnpack");
    std::fs::write(&pack, out).unwrap();
    let mut a = Assets::open(&pack).unwrap();
    check_scene(&mut a, &s);
    let missing = a.load_data(Name::new("nope"));
    a.wait();
    assert_eq!(a.data(missing), None);
    assert_eq!(a.errors()[0].message, "not in the pack");
}

#[test]
fn failures_draw_placeholders_and_are_listed() {
    let dir = folder("fail");
    let good = Name::new("data/good.bin");
    let bad = Name::new("data/bad.bin");
    let wrong = Name::new("data/wrong.bin");
    put(&dir, good, &data_file(good, b"hello"));
    let mut damaged = data_file(bad, b"hello");
    *damaged.last_mut().unwrap() ^= 1;
    put(&dir, bad, &damaged);
    put(&dir, wrong, &data_file(wrong, b"x"));
    names_txt(&dir, &[(bad, "data", "data/bad.bin")]);
    std::fs::write(
        dir.join("errors.txt"),
        "00000000000000ff models/broken.gltf: bad JSON\n",
    )
    .unwrap();

    let mut a = Assets::open(&dir).unwrap();
    let g = a.load_data(good);
    let b = a.load_data(bad);
    let model = a.load_model(Name::new("models/missing.gltf"));
    let as_mesh = a.load_mesh(wrong);
    a.wait();
    assert_eq!(a.data(g), Some(&b"hello"[..]));
    assert_eq!(a.data(b), None);
    assert_eq!(a.state(bad, AssetKind::Data), Some(State::Failed));
    // A missing model is one magenta cube.
    let parts = a.parts(model);
    assert_eq!(parts.len(), 1);
    let cube = a.meshes().get(parts[0].mesh).unwrap();
    assert_eq!(cube.indices.len(), 36);
    // A file of the wrong kind: an error, and the mesh is the error cube.
    assert_eq!(a.meshes().get(as_mesh).unwrap().indices.len(), 36);
    let messages: Vec<&str> = a.errors().iter().map(|e| e.message.as_str()).collect();
    assert_eq!(messages.len(), 3);
    assert!(messages.contains(&"is a data, not a mesh"), "{messages:?}");
    assert!(
        messages.contains(&"not baked (no such file)"),
        "{messages:?}"
    );
    let problems = a.problems();
    assert!(
        problems.starts_with("bake: models/broken.gltf: bad JSON\n"),
        "{problems}"
    );
    assert!(
        problems.contains("data/bad.bin: checksum"),
        "the label, then why: {problems}"
    );
    assert!(
        problems.contains("model "),
        "no label: the kind and hex: {problems}"
    );
    assert_eq!(a.stats().failed, 3);

    // Unloading the failures clears them from the list.
    a.unload(bad);
    a.unload(Name::new("models/missing.gltf"));
    a.unload(wrong);
    a.poll();
    assert_eq!(a.problems(), "bake: models/broken.gltf: bad JSON");
    assert_eq!(a.data(b), None, "a stale handle");
}

#[test]
fn no_folder_means_every_load_fails_at_once() {
    let mut a = Assets::new();
    let d = a.load_data(Name::new("x"));
    assert_eq!(
        a.state(Name::new("x"), AssetKind::Data),
        Some(State::Failed)
    );
    a.wait();
    assert_eq!(a.data(d), None);
    assert!(Assets::open(Path::new("/no/such/place/at/all")).is_err());
}

#[test]
fn groups_unload_together_with_their_dependencies() {
    let dir = folder("groups");
    let s = scene();
    for f in &s.files {
        put(&dir, name_of(f), f);
    }
    let level = Name::new("data/level.bin");
    put(&dir, level, &data_file(level, b"level one"));
    let mut a = Assets::open(&dir).unwrap();
    let keep = a.load_data(level);
    a.set_group(Group(7));
    let model = a.load_model(s.model);
    a.set_group(Group::DEFAULT);
    a.wait();
    let mesh = a.parts(model)[0].mesh;
    assert_eq!(a.stats().ready, 4);
    a.unload_group(Group(7));
    // The model, and the mesh, material and texture it brought.
    assert_eq!(a.state(s.model, AssetKind::Model), None);
    assert_eq!(a.state(s.mesh, AssetKind::Mesh), None);
    assert_eq!(a.state(s.material, AssetKind::Material), None);
    assert_eq!(a.state(s.texture, AssetKind::Texture), None);
    assert!(a.meshes().get(mesh).is_none());
    assert!(a.parts(model).is_empty());
    assert_eq!(a.data(keep), Some(&b"level one"[..]));
    // Asked again: new handles, loaded again.
    let again = a.load_model(s.model);
    assert_ne!(again, model);
    a.wait();
    assert_eq!(a.parts(again).len(), 2);
}

/// D105: the baker rewrites a file and appends its name to the journal;
/// the loader reloads it and the new bytes swap in behind the handle.
#[test]
fn a_changed_file_is_reloaded_behind_its_handle() {
    let dir = folder("reload");
    let level = Name::new("data/level.bin");
    let other = Name::new("data/other.bin");
    put(&dir, level, &data_file(level, b"version 1"));
    put(&dir, other, &data_file(other, b"other"));
    let mut journal_bytes = journal::header(1).to_vec();
    journal_bytes.extend_from_slice(&journal::entry(1, level));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();

    let mut a = Assets::open(&dir).unwrap();
    let h = a.load_data(level);
    a.wait();
    assert_eq!((a.data(h), a.data_version(h)), (Some(&b"version 1"[..]), 1));

    let poll_until = |a: &mut Assets, done: &dyn Fn(&Assets) -> bool| {
        for _ in 0..200 {
            a.poll();
            if done(a) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("no reload within 5 s");
    };
    // Changed, and journaled (with the end-of-bake marker).
    put(&dir, level, &data_file(level, b"version 2"));
    put(&dir, other, &data_file(other, b"not loaded: ignored"));
    journal_bytes.extend_from_slice(&journal::entry(2, level));
    journal_bytes.extend_from_slice(&journal::entry(3, other));
    journal_bytes.extend_from_slice(&journal::entry(4, Name::NONE));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();
    poll_until(&mut a, &|a| a.data_version(h) == 2);
    assert_eq!(a.data(h), Some(&b"version 2"[..]));
    assert_eq!(a.state(other, AssetKind::Data), None);

    // A damaged rewrite: the old version stays, the error is listed.
    let mut bad = data_file(level, b"version 3");
    bad[100] ^= 1;
    put(&dir, level, &bad);
    journal_bytes.extend_from_slice(&journal::entry(5, level));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();
    poll_until(&mut a, &|a| !a.errors().is_empty());
    assert_eq!(a.data(h), Some(&b"version 2"[..]));
    assert_eq!(a.state(level, AssetKind::Data), Some(State::Ready));
    // Fixed: the error goes.
    put(&dir, level, &data_file(level, b"version 4"));
    journal_bytes.extend_from_slice(&journal::entry(6, level));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();
    poll_until(&mut a, &|a| a.data_version(h) == 3);
    assert_eq!(a.data(h), Some(&b"version 4"[..]));
    assert!(a.errors().is_empty());

    // A new session (the baker started over): counted from the start.
    let mut fresh = journal::header(2).to_vec();
    put(&dir, level, &data_file(level, b"version 5"));
    fresh.extend_from_slice(&journal::entry(1, level));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &fresh).unwrap();
    poll_until(&mut a, &|a| a.data_version(h) == 4);
    assert_eq!(a.data(h), Some(&b"version 5"[..]));
}

#[test]
fn a_part_places_its_instance_inside_the_model() {
    let p = Part {
        mesh: MeshHandle::from_bits(1 << 32).unwrap(),
        translation: Vec3::new(1.0, 0.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::splat(0.5),
    };
    let quarter = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    let i = p.place(Vec3::new(10.0, 0.0, 0.0), quarter, Vec3::splat(2.0));
    // (1, 0, 0) scaled by 2 and turned a quarter about +Y is (0, 0, -2).
    let at = i.position();
    assert!((at - Vec3::new(10.0, 0.0, -2.0)).length() < 1e-5, "{at:?}");
    assert_eq!(i.scale(), Vec3::ONE);
}

/// D113: a scene loads as simulation data (`wait`), asks for the models
/// its records name, and arrives again (version 2) when its file changes.
#[test]
fn a_scene_loads_with_its_models() {
    use kiln_format::scene::{NodeSource, ParamSource};
    let dir = folder("scene");
    let s = scene();
    for f in &s.files {
        put(&dir, name_of(f), f);
    }
    let level = Name::new("levels/one.scene");
    let records = |hp: f32| {
        vec![
            NodeSource {
                kind: "crate".into(),
                name: "first".into(),
                model: "models/a.gltf".into(),
                parent: None,
                local: kiln_math::Transform::from_translation(Vec3::X),
                tick: 0,
                params: vec![("hp".into(), ParamSource::Number(hp))],
            },
            NodeSource {
                kind: "lid".into(),
                name: String::new(),
                model: String::new(),
                parent: Some(0),
                local: kiln_math::Transform::IDENTITY,
                tick: 0,
                params: Vec::new(),
            },
        ]
    };
    put(
        &dir,
        level,
        &kiln_format::scene::write(level, 1, 0, &records(10.0)),
    );
    let mut journal_bytes = journal::header(1).to_vec();
    journal_bytes.extend_from_slice(&journal::entry(1, level));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();

    let mut a = Assets::open(&dir).unwrap();
    let h = a.load_scene(level);
    assert!(a.scene(h).is_none(), "loading");
    a.wait();
    assert_eq!(a.scene_version(h), 1);
    let v = a.scene(h).expect("arrived");
    assert_eq!(v.nodes.len(), 2);
    assert_eq!(v.nodes[1].parent(), Some(0));
    assert_eq!(v.params_of(&v.nodes[0])[0].number, 10.0);
    // Its model was asked for, and `wait` waited for it too.
    assert_eq!(a.state(s.model, AssetKind::Model), Some(State::Ready));
    assert_eq!(a.load_scene(level), h, "asked again: the same handle");

    // Edited: the new records arrive behind the same handle.
    put(
        &dir,
        level,
        &kiln_format::scene::write(level, 1, 0, &records(99.0)),
    );
    journal_bytes.extend_from_slice(&journal::entry(2, level));
    journal_bytes.extend_from_slice(&journal::entry(3, Name::NONE));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();
    for _ in 0..200 {
        a.poll();
        if a.scene_version(h) == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(a.scene_version(h), 2);
    let v = a.scene(h).unwrap();
    assert_eq!(v.params_of(&v.nodes[0])[0].number, 99.0);
    assert!(a.unload(level));
    assert!(a.scene(h).is_none());
}

#[test]
fn sounds_load_play_silently_until_then_and_reload() {
    let dir = folder("sound");
    let click = Name::new("sounds/click.wav");
    let music = Name::new("sounds/music.ogg");
    let missing = Name::new("sounds/missing.wav");
    let pcm: Vec<i16> = (0..960).map(|i| i as i16).collect();
    put(
        &dir,
        click,
        &kiln_format::sound::write_pcm(click, 1, 0, 1, &pcm),
    );
    let long: Vec<i16> = (0..20_000).map(|i| (i % 300) as i16 * 50).collect();
    let enc = kiln_format::qoa::encode(&long, 2);
    put(
        &dir,
        music,
        &kiln_format::sound::write_qoa(music, 1, 0, 2, 10_000, &enc),
    );
    let mut a = Assets::open(&dir).unwrap();
    let c = a.load_sound(click);
    assert_eq!(a.load_sound(click), c, "asked twice: one handle");
    let m = a.load_sound(music);
    let x = a.load_sound(missing);
    assert!(!a.sounds().is_ready(c), "nothing has arrived yet");
    a.wait();
    assert!(a.sounds().is_ready(c) && a.sounds().is_ready(m));
    assert!(!a.sounds().is_ready(x));
    assert_eq!(a.errors().len(), 1);
    assert!((a.sounds().seconds(c) - 0.02).abs() < 1e-6);
    assert!((a.sounds().seconds(m) - 10_000.0 / 48_000.0).abs() < 1e-6);

    // What the audio thread hears: the samples, through a mixer.
    let (mut audio, mut mixer) = kiln_audio::Audio::headless(&kiln_audio::AudioConfig::default());
    audio.sync(a.sounds_mut());
    audio.play(c, kiln_audio::Play::default().pan(-1.0));
    audio.flush();
    let mut out = vec![0.0f32; 960 * 2];
    mixer.mix(&mut out, None);
    assert_eq!(out[500 * 2], 500.0 / 32768.0);

    // A rewrite arrives behind the handle; unloading removes it.
    let mut journal_bytes = journal::header(1).to_vec();
    put(
        &dir,
        click,
        &kiln_format::sound::write_pcm(click, 1, 0, 1, &pcm[..480]),
    );
    journal_bytes.extend_from_slice(&journal::entry(1, click));
    std::fs::write(dir.join(journal::JOURNAL_FILE), &journal_bytes).unwrap();
    for _ in 0..200 {
        a.poll();
        if (a.sounds().seconds(c) - 0.01).abs() < 1e-6 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!((a.sounds().seconds(c) - 0.01).abs() < 1e-6, "reloaded");
    assert!(a.unload(click));
    assert!(!a.sounds().contains(c));
}
