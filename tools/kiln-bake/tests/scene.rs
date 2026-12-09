//! Scenes baked (D113): a `.scene` text file and a glTF whose nodes carry
//! `kind` properties, read back through kiln-format's checks; a broken
//! scene keeps its old baked file and is listed as an error.
#![cfg(unix)]

use kiln_bake::{Options, bake};
use kiln_core::{Name, name};
use kiln_format::scene::{self, Scene};
use kiln_format::{AlignedBytes, BakedFile, LooseFileName};
use kiln_math::Vec3;
use std::path::{Path, PathBuf};

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn load(out: &Path, n: Name) -> Scene {
    let bytes = std::fs::read(out.join(LooseFileName::new(n).as_str())).unwrap();
    let mut buf = AlignedBytes::new();
    buf.resize(bytes.len()).copy_from_slice(&bytes);
    let file = BakedFile::parse(buf.as_bytes()).unwrap();
    scene::read(&file).unwrap().to_owned()
}

/// A glTF with no meshes: a "ship" node (kind), under it a plain group
/// node moved 1 m up, under that a "turret" (kind) moved 2 m along X;
/// beside them a node without a kind.
const LEVEL: &str = r#"{
  "asset": {"version": "2.0"},
  "scene": 0,
  "scenes": [{"nodes": [0, 3]}],
  "nodes": [
    {"name": "Ship", "translation": [10, 0, 0], "children": [1],
     "extras": {"kind": "ship", "hp": 30, "model": "models/ship.gltf", "boss": true, "tick": 60}},
    {"name": "group", "translation": [0, 1, 0], "children": [2]},
    {"name": "Gun", "translation": [2, 0, 0],
     "extras": {"kind": "turret", "fires": "bullets/small", "pattern": [1, 2]}},
    {"name": "decoration", "translation": [5, 5, 5], "extras": {"note": "no kind"}}
  ]
}"#;

#[test]
fn text_and_gltf_scenes_bake() {
    let src = dir("scene_src");
    let out = dir("scene_out");
    std::fs::create_dir_all(src.join("levels")).unwrap();
    std::fs::write(
        src.join("levels/one.scene"),
        "boss 0 4 -30 name=boss hp=400\nturret -2 1 0 parent=boss yaw=90\n",
    )
    .unwrap();
    std::fs::write(src.join("levels/two.gltf"), LEVEL).unwrap();
    let r = bake(&src, &out, &Options::default()).unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(
        r.warnings.iter().any(|w| w.contains("pattern")),
        "the array property is skipped with a warning: {:?}",
        r.warnings
    );

    let one = load(&out, name!("levels/one.scene"));
    let v = one.view();
    assert_eq!(v.nodes.len(), 2);
    assert_eq!(v.nodes[0].kind(), name!("boss"));
    assert_eq!(v.nodes[1].parent(), Some(0));
    assert_eq!(v.text(v.nodes[1].kind()), Some("turret"));

    let two = load(&out, name!("levels/two.gltf#scene"));
    let v = two.view();
    assert_eq!(v.nodes.len(), 2, "only nodes with a kind");
    let (ship, gun) = (v.nodes[0], v.nodes[1]);
    assert_eq!(ship.kind(), name!("ship"));
    assert_eq!(ship.name(), name!("ship"));
    // "Ship" and the kind "ship" are one name (lower-cased, D101): the
    // text kept is the first met.
    assert!(v.text(ship.name()).unwrap().eq_ignore_ascii_case("ship"));
    assert_eq!(v.text(name!("bullets/small")), Some("bullets/small"));
    assert_eq!(ship.model(), name!("models/ship.gltf"));
    assert_eq!(ship.tick, 60);
    assert_eq!(ship.local().position, Vec3::new(10.0, 0.0, 0.0));
    let params = v.params_of(&ship);
    let find = |key: Name| params.iter().find(|p| p.key == key.to_bits()).copied();
    assert_eq!(find(name!("hp")).map(|p| p.number), Some(30.0));
    assert_eq!(find(name!("boss")).map(|p| p.number), Some(1.0));
    // The turret hangs under the ship, through the plain group node.
    assert_eq!(gun.parent(), Some(0));
    assert_eq!(gun.local().position, Vec3::new(2.0, 1.0, 0.0));
    assert_eq!(v.params_of(&gun)[0].text, name!("bullets/small").to_bits());

    // A broken edit: an error, and the old baked scene stays.
    std::fs::write(src.join("levels/one.scene"), "boss 0 4\n").unwrap();
    let r = bake(&src, &out, &Options::default()).unwrap();
    assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
    assert!(r.errors[0].1.contains("line 1"), "{:?}", r.errors);
    assert_eq!(load(&out, name!("levels/one.scene")).view().nodes.len(), 2);
}
