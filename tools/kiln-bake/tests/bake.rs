//! End to end: a small source folder (a glTF with an embedded buffer, its
//! textures, a loose image, a data file) baked, read back through
//! kiln-format's checks, rebaked from the cache, edited, packed; plus the
//! encoders' quality against a decoder.
#![cfg(unix)]

use kiln_bake::image::{Rgba8, Usage};
use kiln_bake::{Options, bake};
use kiln_core::{Name, name};
use kiln_format::material::{AlphaMode, MaterialInfo};
use kiln_format::mesh::Mesh;
use kiln_format::texture::{TexelFormat, Texture};
use kiln_format::{AlignedBytes, AssetKind, BakedFile, LooseFileName, journal, model, pack};
use std::path::{Path, PathBuf};

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(path: &Path, w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut data = Vec::new();
    for y in 0..h {
        for x in 0..w {
            data.extend_from_slice(&f(x, y));
        }
    }
    let file = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(file, w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(&data).unwrap();
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A unit quad in the XZ plane, facing up, under a moved parent node.
fn gltf_quad() -> String {
    let mut buf: Vec<u8> = Vec::new();
    let pos = [
        [-0.5f32, 0.0, -0.5],
        [0.5, 0.0, -0.5],
        [0.5, 0.0, 0.5],
        [-0.5, 0.0, 0.5],
    ];
    for p in pos {
        for v in p {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    for _ in 0..4 {
        for v in [0.0f32, 1.0, 0.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    for uv in [[0.0f32, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] {
        for v in uv {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    for i in [0u16, 2, 1, 0, 3, 2] {
        buf.extend_from_slice(&i.to_le_bytes());
    }
    format!(
        r#"{{
  "asset": {{"version": "2.0"}},
  "scene": 0,
  "scenes": [{{"nodes": [0]}}],
  "nodes": [
    {{"translation": [0, 1, 0], "children": [1]}},
    {{"mesh": 0, "scale": [2, 2, 2]}}
  ],
  "meshes": [{{"primitives": [{{
    "attributes": {{"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2}},
    "indices": 3, "material": 0
  }}]}}],
  "materials": [{{
    "pbrMetallicRoughness": {{"baseColorTexture": {{"index": 0}}, "metallicFactor": 0.0}},
    "normalTexture": {{"index": 1}},
    "alphaMode": "MASK", "alphaCutoff": 0.3
  }}],
  "textures": [{{"source": 0, "sampler": 0}}, {{"source": 1}}],
  "samplers": [{{"wrapS": 33071, "magFilter": 9728}}],
  "images": [{{"uri": "tex/color.png"}}, {{"uri": "tex/normal.png"}}],
  "buffers": [{{"byteLength": {len}, "uri": "data:application/octet-stream;base64,{b64}"}}],
  "bufferViews": [
    {{"buffer": 0, "byteOffset": 0, "byteLength": 48}},
    {{"buffer": 0, "byteOffset": 48, "byteLength": 48}},
    {{"buffer": 0, "byteOffset": 96, "byteLength": 32}},
    {{"buffer": 0, "byteOffset": 128, "byteLength": 12}}
  ],
  "accessors": [
    {{"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [-0.5, 0, -0.5], "max": [0.5, 0, 0.5]}},
    {{"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3"}},
    {{"bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2"}},
    {{"bufferView": 3, "componentType": 5123, "count": 6, "type": "SCALAR"}}
  ]
}}"#,
        len = buf.len(),
        b64 = base64(&buf)
    )
}

fn source(root: &Path) {
    let m = root.join("models");
    std::fs::create_dir_all(&m).unwrap();
    std::fs::write(m.join("quad.gltf"), gltf_quad()).unwrap();
    png(&m.join("tex/color.png"), 32, 32, |x, y| {
        [x as u8 * 8, y as u8 * 8, 100, if x < 16 { 255 } else { 40 }]
    });
    png(&m.join("tex/normal.png"), 16, 16, |_, _| {
        [128, 128, 255, 255]
    });
    png(&root.join("ui/logo.png"), 10, 6, |x, _| {
        [200, x as u8 * 20, 0, 255]
    });
    std::fs::create_dir_all(root.join("levels")).unwrap();
    std::fs::write(root.join("levels/one.txt"), b"level one").unwrap();
}

fn read(out: &Path, n: Name, buf: &mut AlignedBytes) -> AssetKind {
    let bytes = std::fs::read(out.join(LooseFileName::new(n).as_str())).unwrap();
    buf.resize(bytes.len()).copy_from_slice(&bytes);
    BakedFile::parse(buf.as_bytes()).unwrap().kind()
}

#[test]
fn bakes_reads_rebakes_and_packs() {
    let root = dir("bake-e2e");
    let (src, out) = (root.join("src"), root.join("baked"));
    source(&src);
    let opts = Options {
        threads: 2,
        verbose: false,
    };
    let r = bake(&src, &out, &opts).unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    // Model, mesh, material, 3 textures, 1 data file.
    assert_eq!(r.assets, 7, "{:?}", r.written);
    assert_eq!(r.written.len(), 7);

    let mut buf = AlignedBytes::new();
    // The model: one part, placed by both nodes.
    assert_eq!(
        read(&out, name!("models/quad.gltf"), &mut buf),
        AssetKind::Model
    );
    let file = BakedFile::parse(buf.as_bytes()).unwrap();
    let parts = model::read(&file).unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].mesh(), name!("models/quad.gltf#mesh/0/0"));
    assert_eq!(parts[0].material(), name!("models/quad.gltf#material/0"));
    assert_eq!(parts[0].translation, [0.0, 1.0, 0.0]);
    assert_eq!(parts[0].scale, [2.0, 2.0, 2.0]);
    assert_eq!(file.dependencies().unwrap().len(), 2);

    read(&out, name!("models/quad.gltf#mesh/0/0"), &mut buf);
    let file = BakedFile::parse(buf.as_bytes()).unwrap();
    let mesh = Mesh::read(&file).unwrap();
    assert_eq!((mesh.vertices.len(), mesh.indices.len()), (4, 6));
    assert!(mesh.vertices.iter().all(|v| v.normal().y > 0.999));
    assert!((mesh.info.radius - 0.5f32.sqrt()).abs() < 1e-5);

    read(&out, name!("models/quad.gltf#material/0"), &mut buf);
    let mat = MaterialInfo::read(&BakedFile::parse(buf.as_bytes()).unwrap()).unwrap();
    assert_eq!(mat.alpha(), AlphaMode::Mask);
    assert_eq!(mat.alpha_cutoff, 0.3);
    assert_eq!(mat.metallic, 0.0);
    assert_eq!(
        Name::from_bits(mat.base_color_texture),
        name!("models/tex/color.png")
    );
    assert_eq!(
        Name::from_bits(mat.normal_texture),
        name!("models/tex/normal.png")
    );
    let s = kiln_format::material::SamplerKey(mat.sampler);
    assert!(s.mag_nearest());
    assert_eq!(s.wrap_u(), kiln_format::material::Wrap::Clamp);

    for (n, format, size) in [
        (name!("models/tex/color.png"), TexelFormat::Bc7Srgb, 32),
        (name!("models/tex/normal.png"), TexelFormat::Bc5, 16),
        // 10 × 6 resampled to the 4-texel grid.
        (name!("ui/logo.png"), TexelFormat::Bc7Srgb, 12),
    ] {
        read(&out, n, &mut buf);
        let t = Texture::read(&BakedFile::parse(buf.as_bytes()).unwrap()).unwrap();
        assert_eq!(t.format, format);
        assert_eq!(t.info.width, size);
        assert_eq!(t.mips.last().map(|m| (m.width, m.height)), Some((1, 1)));
    }
    read(&out, name!("levels/one.txt"), &mut buf);
    let file = BakedFile::parse(buf.as_bytes()).unwrap();
    assert_eq!(
        file.section(kiln_format::SectionKind::DATA).unwrap(),
        b"level one"
    );

    let names = std::fs::read_to_string(out.join("names.txt")).unwrap();
    assert_eq!(names.lines().count(), 7);
    assert!(names.contains("texture models/tex/color.png"));

    // Nothing changed: nothing written, only the end marker journaled.
    let journal_len = |out: &Path| {
        let j = std::fs::read(out.join(journal::JOURNAL_FILE)).unwrap();
        let (_, e) = journal::read(&j).unwrap();
        e.map(|e| Name::from_bits(e.name)).collect::<Vec<_>>()
    };
    let before = journal_len(&out);
    assert_eq!(before.len(), 8);
    let r = bake(&src, &out, &opts).unwrap();
    assert!(r.written.is_empty());
    assert_eq!(journal_len(&out)[8..], [Name::NONE]);

    // One texture edited: only it is rebaked and journaled.
    png(&src.join("models/tex/normal.png"), 16, 16, |x, _| {
        [128 + x as u8, 128, 255, 255]
    });
    let r = bake(&src, &out, &opts).unwrap();
    assert_eq!(
        r.written.iter().map(|w| w.0).collect::<Vec<_>>(),
        [name!("models/tex/normal.png")]
    );
    assert_eq!(
        journal_len(&out)[9..],
        [name!("models/tex/normal.png"), Name::NONE]
    );

    // A broken source keeps its old file and is reported.
    std::fs::write(src.join("ui/logo.png"), b"\x89PNG broken").unwrap();
    let r = bake(&src, &out, &opts).unwrap();
    assert_eq!(r.errors.len(), 1);
    assert!(
        out.join(LooseFileName::new(name!("ui/logo.png")).as_str())
            .exists()
    );
    assert!(
        std::fs::read_to_string(out.join("errors.txt"))
            .unwrap()
            .contains("ui/logo.png")
    );

    // Deleted: pruned once nothing fails.
    std::fs::remove_file(src.join("ui/logo.png")).unwrap();
    let r = bake(&src, &out, &opts).unwrap();
    assert_eq!(r.pruned, 1);
    assert_eq!(std::fs::read_to_string(out.join("errors.txt")).unwrap(), "");

    // Packed: every asset found by name, byte for byte.
    let pack_file = root.join("game.pack");
    assert_eq!(kiln_bake::pack(&out, &pack_file).unwrap(), 6);
    let bytes = std::fs::read(&pack_file).unwrap();
    let h = pack::PackHeader::read(&bytes).unwrap();
    let mut head = AlignedBytes::new();
    head.resize(h.toc_end() as usize)
        .copy_from_slice(&bytes[..h.toc_end() as usize]);
    let toc = pack::Toc::parse(head.as_bytes()).unwrap();
    let e = toc.find(name!("levels/one.txt")).unwrap();
    let loose =
        std::fs::read(out.join(LooseFileName::new(name!("levels/one.txt")).as_str())).unwrap();
    assert_eq!(
        &bytes[e.offset as usize..(e.offset + e.len) as usize],
        &loose[..]
    );
}

#[test]
fn refuses_names_that_differ_only_in_case() {
    let root = dir("bake-case");
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"1").unwrap();
    std::fs::write(src.join("A.txt"), b"2").unwrap();
    let e = bake(&src, &root.join("baked"), &Options::default()).unwrap_err();
    assert!(e.contains("differ only in case"), "{e}");
}

#[allow(clippy::disallowed_methods, reason = "a quality figure in a test")]
fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let se: f64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum();
    10.0 * (255.0f64 * 255.0 / (se / a.len() as f64)).log10()
}

/// Each encoder decodes back close to its input (bcdec as the decoder).
#[test]
fn encoders_keep_quality() {
    let (w, h) = (64u32, 64u32);
    let px: Vec<[u8; 4]> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            [(x * 4) as u8, (y * 4) as u8, ((x + y) * 2) as u8, 255]
        })
        .collect();
    let img = Rgba8 { w, h, px };
    let blocks = |bytes: &[u8], bb: usize, f: &dyn Fn(&[u8], &mut [u8])| {
        let mut out = vec![0u8; (w * h * 4) as usize];
        for (i, b) in bytes.chunks(bb).enumerate() {
            let (bx, by) = (i as u32 % (w / 4), i as u32 / (w / 4));
            let mut tile = [0u8; 64];
            f(b, &mut tile);
            for row in 0..4 {
                let at = (((by * 4 + row) * w + bx * 4) * 4) as usize;
                out[at..at + 16].copy_from_slice(&tile[row as usize * 16..][..16]);
            }
        }
        out
    };
    let src: Vec<u8> = img.px.iter().flatten().copied().collect();
    let rgb = |v: &[u8]| {
        v.chunks(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect::<Vec<u8>>()
    };

    let bc7 = kiln_bake::encode::encode_level(&img, Usage::Color { cutoff: None }).unwrap();
    let dec = blocks(&bc7, 16, &|b, t| bcdec_rs::bc7(b, t, 16));
    let p = psnr(&rgb(&src), &rgb(&dec));
    assert!(p > 38.0, "BC7 PSNR {p:.1} dB");

    let bc5 = kiln_bake::encode::encode_level(&img, Usage::Normal).unwrap();
    let dec = blocks(&bc5, 16, &|b, t| {
        let mut rg = [0u8; 32];
        bcdec_rs::bc5(b, &mut rg, 8, false);
        for i in 0..16 {
            t[i * 4] = rg[i * 2];
            t[i * 4 + 1] = rg[i * 2 + 1];
        }
    });
    let rg = |v: &[u8]| v.chunks(4).flat_map(|p| [p[0], p[1]]).collect::<Vec<u8>>();
    let p = psnr(&rg(&src), &rg(&dec));
    assert!(p > 40.0, "BC5 PSNR {p:.1} dB");

    let bc4 = kiln_bake::encode::encode_level(&img, Usage::Single).unwrap();
    let dec = blocks(&bc4, 8, &|b, t| {
        let mut r = [0u8; 16];
        bcdec_rs::bc4(b, &mut r, 4, false);
        for i in 0..16 {
            t[i * 4] = r[i];
        }
    });
    let r = |v: &[u8]| v.chunks(4).map(|p| p[0]).collect::<Vec<u8>>();
    let p = psnr(&r(&src), &r(&dec));
    assert!(p > 40.0, "BC4 PSNR {p:.1} dB");
}
