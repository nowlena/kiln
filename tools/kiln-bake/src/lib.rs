//! # kiln-bake (Phase 11: the offline asset baker)
//!
//! Turns a game's source assets into kiln's baked format (D32, D100),
//! one file per asset (D99). Like a web bundler's build step: sources in
//! one folder, optimized output in another, only what changed rebuilt.
//!
//! ## What it bakes
//! - `.gltf` / `.glb` → a model (its parts placed), a mesh per primitive
//!   (vertex-cache ordered, D104) and a material per material, named
//!   `file.gltf`, `file.gltf#mesh/<m>/<p>`, `file.gltf#material/<i>`.
//! - Images a model uses → textures, by use: colour BC7 sRGB (alpha
//!   coverage kept when alpha-tested), data BC7, normal maps BC5,
//!   occlusion BC4 (D103). Mips made here, in linear light (D104).
//! - `.png` / `.jpg` no model uses → colour textures (normal maps if the
//!   file name contains `normal` or ends `_n`).
//! - `.scene` text files, and glTF files whose nodes have a `kind`
//!   custom property (as `file.gltf#scene`) → scenes: things to spawn
//!   (D113; the [`scene`] module describes both forms).
//! - glTF files whose nodes have a `collision` custom property (`true`,
//!   or `"only"` for shapes that aren't drawn), or whose scene has
//!   `"collision": "all"` → a collision level as `file.gltf#level`: the
//!   marked meshes' triangles in world space, in a BVH (D117).
//! - `.wav`, `.flac`, `.ogg` (Vorbis), `.mp3` → sounds at 48 kHz: 16-bit
//!   PCM up to 10 seconds, QOA beyond (D126, the [`sound`] module).
//! - Any other file → a data asset holding its bytes (levels, tuning
//!   tables: D106's simulation data).
//!
//! ## Rules
//! - **Names** (D101) are paths from the source folder, lower-cased. Two
//!   different paths with the same 64-bit name stop the bake, naming both.
//! - **Cache keys** (D100): a texture's or data file's is the hash of its
//!   source bytes, its use, and the baker and format versions; a model's
//!   covers the glTF and its buffers. Unchanged assets aren't rewritten.
//!   A model's parts are keyed by their own contents, so changing one
//!   mesh rewrites only that mesh.
//! - **Atomic writes**, then the **journal** gets each rewritten name
//!   (D105) and an end marker; `names.txt` lists every name's path (for
//!   messages), `errors.txt` the sources that failed.
//! - A source that fails to bake keeps its old baked file (D105).
//!
//! The baker runs on Linux (in WSL during development; D104). Its
//! libraries never reach a game (D32).
#![cfg(unix)]

pub mod encode;
pub mod gltf;
pub mod image;
pub mod out;
pub mod scene;
pub mod sound;
pub mod watch;

use crate::image::Usage;
use kiln_core::Name;
use kiln_format::{AssetKind, FORMAT_VERSION, LooseFileName, SectionKind, Writer, texture};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The baker's own version: part of every cache key. Bump it when a
/// change to the baker changes what it writes.
pub const BAKER_VERSION: u32 = 1;

/// How to bake.
#[derive(Clone, Debug)]
pub struct Options {
    /// Threads for textures (default: every core).
    pub threads: usize,
    /// Print each asset written.
    pub verbose: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            threads: std::thread::available_parallelism().map_or(4, std::num::NonZero::get),
            verbose: false,
        }
    }
}

/// What a bake did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Assets the sources make.
    pub assets: usize,
    /// Assets written this time, with their labels.
    pub written: Vec<(Name, String)>,
    /// Bytes written.
    pub bytes_written: u64,
    /// Sources that failed: `(label, message)`. Their old files stay.
    pub errors: Vec<(String, String)>,
    /// Things skipped with a reason (unsupported primitives).
    pub warnings: Vec<String>,
    /// Stale baked files removed.
    pub pruned: usize,
    /// Wall time, seconds.
    pub seconds: f64,
}

/// A texture to bake.
struct TextureJob {
    label: String,
    usage: Usage,
    embedded: Option<Vec<u8>>,
}

fn key_of(parts: &[&[u8]]) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    for p in parts {
        h.update(p);
    }
    h.update(&BAKER_VERSION.to_le_bytes());
    h.update(&FORMAT_VERSION.to_le_bytes());
    h.digest()
}

/// Every file under `root`, as `/`-separated paths from it, sorted;
/// hidden files and folders, `.tmp` files and `skip` (the output folder,
/// if inside) left out.
fn walk(root: &Path, skip: &Path) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let path = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name.ends_with(".tmp") || path == skip {
                continue;
            }
            if e.file_type()?.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                let rel: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                out.push(rel.join("/"));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn extension(label: &str) -> String {
    label
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Bakes `src` into `out` (created if missing).
///
/// # Errors
/// Only for problems that stop the whole bake: an unreadable source
/// folder, an unwritable output folder, a name collision. A source that
/// fails is listed in [`Report::errors`] instead.
pub fn bake(src: &Path, out: &Path, opts: &Options) -> Result<Report, String> {
    #[allow(clippy::disallowed_methods, reason = "timing the bake, not simulation")]
    let start = std::time::Instant::now();
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let out_abs = out.canonicalize().unwrap_or_else(|_| out.to_path_buf());
    let files = walk(src, &out_abs).map_err(|e| format!("{}: {e}", src.display()))?;
    let mut report = Report::default();

    // Read every glTF: what it makes, which images and buffers it uses.
    let mut models = Vec::new();
    let mut used = Vec::new();
    let mut textures: Vec<TextureJob> = Vec::new();
    for label in &files {
        if matches!(extension(label).as_str(), "gltf" | "glb") {
            match gltf::Source::read(src, label) {
                Ok(m) => {
                    used.extend(m.uses_files.iter().cloned());
                    for img in &m.images {
                        add_texture(
                            &mut textures,
                            img.label.clone(),
                            img.usage,
                            img.embedded.clone(),
                            &mut report,
                        );
                    }
                    models.push(m);
                }
                Err(e) => report.errors.push((label.clone(), e)),
            }
        }
    }
    used.sort();
    let mut data = Vec::new();
    let mut scenes = Vec::new();
    let mut sounds = Vec::new();
    for label in &files {
        let ext = extension(label);
        if matches!(ext.as_str(), "gltf" | "glb") || used.binary_search(label).is_ok() {
            continue;
        }
        if ext == "scene" {
            scenes.push(label.clone());
        } else if sound::EXTENSIONS.contains(&ext.as_str()) {
            sounds.push(label.clone());
        } else if matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
            if !textures.iter().any(|t| t.label == *label) {
                let stem = label
                    .rsplit('/')
                    .next()
                    .unwrap_or(label)
                    .to_ascii_lowercase();
                let stem = stem.rsplit_once('.').map_or(stem.as_str(), |(s, _)| s);
                let usage = if stem.contains("normal") || stem.ends_with("_n") {
                    Usage::Normal
                } else {
                    Usage::Color { cutoff: None }
                };
                add_texture(&mut textures, label.clone(), usage, None, &mut report);
            }
        } else {
            data.push(label.clone());
        }
    }

    // Every name, checked for collisions before anything is written.
    let mut names: Vec<(Name, String, AssetKind)> = Vec::new();
    for m in &models {
        let labels = m.part_labels();
        names.push((Name::new(&labels[0]), labels[0].clone(), AssetKind::Model));
        for l in &labels[1..] {
            let kind = if l.contains("#mesh/") {
                AssetKind::Mesh
            } else {
                AssetKind::Material
            };
            names.push((Name::new(l), l.clone(), kind));
        }
    }
    names.extend(
        textures
            .iter()
            .map(|t| (Name::new(&t.label), t.label.clone(), AssetKind::Texture)),
    );
    names.extend(
        data.iter()
            .map(|l| (Name::new(l), l.clone(), AssetKind::Data)),
    );
    names.extend(
        sounds
            .iter()
            .map(|l| (Name::new(l), l.clone(), AssetKind::Sound)),
    );
    // glTF files with `kind` nodes make a scene each, beside their model.
    let mut gltf_scenes = Vec::new();
    for m in &models {
        let nodes = m.scene_nodes(&mut report.warnings);
        if !nodes.is_empty() {
            let label = format!("{}#scene", m.label);
            names.push((Name::new(&label), label.clone(), AssetKind::Scene));
            gltf_scenes.push((label, nodes, m.content_hash));
        }
    }
    names.extend(
        scenes
            .iter()
            .map(|l| (Name::new(l), l.clone(), AssetKind::Scene)),
    );
    // glTF files with `collision` nodes make a level each (D117).
    let mut levels = Vec::new();
    for m in &models {
        if let Some(tris) = m.collision_triangles(&mut report.warnings) {
            let label = format!("{}#level", m.label);
            names.push((Name::new(&label), label.clone(), AssetKind::Level));
            levels.push((label, tris, m.content_hash));
        }
    }
    names.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for w in names.windows(2) {
        if w[0].0 == w[1].0 {
            return Err(if w[0].1.eq_ignore_ascii_case(&w[1].1) {
                format!(
                    "\"{}\" and \"{}\" differ only in case: one asset name (D101)",
                    w[0].1, w[1].1
                )
            } else {
                format!(
                    "name collision: \"{}\" and \"{}\" hash to {:?}; rename one (D101)",
                    w[0].1, w[1].1, w[0].0
                )
            });
        }
    }
    report.assets = names.len();

    // Textures, in parallel: one per thread (D104).
    let written = Mutex::new(Vec::new());
    let errors = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..opts.threads.max(1).min(textures.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = textures.get(i) else { break };
                    match bake_texture(src, out, job) {
                        Ok(Some(w)) => written
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(w),
                        Ok(None) => {}
                        Err(e) => errors
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push((job.label.clone(), e)),
                    }
                }
            });
        }
    });
    let mut written: Vec<(Name, String, u64)> = written.into_inner().unwrap_or_default();
    report
        .errors
        .extend(errors.into_inner().unwrap_or_default());

    // Models.
    for m in &models {
        let key = key_of(&[&m.content_hash.to_le_bytes()]);
        let labels = m.part_labels();
        let fresh = out::existing_key(out, Name::new(&m.label)) == Some(key)
            && labels[1..]
                .iter()
                .all(|l| out::path_of(out, Name::new(l)).exists());
        if fresh {
            continue;
        }
        match m.bake(BAKER_VERSION, key, &mut report.warnings) {
            Ok(parts) => {
                for (label, bytes) in parts {
                    let name = Name::new(&label);
                    let header =
                        kiln_format::BakedFile::header(&bytes).map_err(|e| e.to_string())?;
                    if out::existing_key(out, name) == Some(header.key) {
                        continue;
                    }
                    match out::write_atomic(&out::path_of(out, name), &bytes) {
                        Ok(()) => written.push((name, label, bytes.len() as u64)),
                        Err(e) => report.errors.push((label, e.to_string())),
                    }
                }
            }
            Err(e) => report.errors.push((m.label.clone(), e)),
        }
    }

    // Data files.
    for label in &data {
        match bake_data(src, out, label) {
            Ok(Some(w)) => written.push(w),
            Ok(None) => {}
            Err(e) => report.errors.push((label.clone(), e)),
        }
    }

    // Sounds, in parallel: a long one takes a while to convert.
    let next = AtomicUsize::new(0);
    let baked_sounds = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..opts.threads.max(1).min(sounds.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(label) = sounds.get(i) else { break };
                    let r = bake_sound(src, out, label);
                    baked_sounds
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((label.clone(), r));
                }
            });
        }
    });
    for (label, r) in baked_sounds.into_inner().unwrap_or_default() {
        match r {
            Ok(Some(w)) => written.push(w),
            Ok(None) => {}
            Err(e) => report.errors.push((label, e)),
        }
    }

    // Scenes.
    for label in &scenes {
        let baked = std::fs::read(src.join(label))
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                let text = std::str::from_utf8(&bytes).map_err(|_| "not UTF-8 text".to_string())?;
                let nodes = scene::parse_text(text)?;
                write_scene(out, label, &nodes, key_of(&[&bytes, b"scene"]))
            });
        match baked {
            Ok(Some(w)) => written.push(w),
            Ok(None) => {}
            Err(e) => report.errors.push((label.clone(), e)),
        }
    }
    for (label, nodes, hash) in &gltf_scenes {
        match write_scene(out, label, nodes, key_of(&[&hash.to_le_bytes(), b"scene"])) {
            Ok(Some(w)) => written.push(w),
            Ok(None) => {}
            Err(e) => report.errors.push((label.clone(), e)),
        }
    }

    // Levels: a BVH over each one's triangles (D117).
    for (label, tris, hash) in &levels {
        let name = Name::new(label);
        let key = key_of(&[&hash.to_le_bytes(), b"level"]);
        if out::existing_key(out, name) == Some(key) {
            continue;
        }
        let level = kiln_physics::Level::build(tris);
        if level.triangles().len() < tris.len() {
            report.warnings.push(format!(
                "{label}: {} degenerate triangles dropped",
                tris.len() - level.triangles().len()
            ));
        }
        let (nodes, records) = level.to_records();
        let file = kiln_format::level::write(name, BAKER_VERSION, key, &nodes, &records);
        match out::write_atomic(&out::path_of(out, name), &file) {
            Ok(()) => written.push((name, label.clone(), file.len() as u64)),
            Err(e) => report.errors.push((label.clone(), e.to_string())),
        }
    }

    written.sort();
    report.bytes_written = written.iter().map(|w| w.2).sum();
    report.written = written.into_iter().map(|(n, l, _)| (n, l)).collect();
    if opts.verbose {
        for (_, l) in &report.written {
            println!("  baked {l}");
        }
    }

    // names.txt and errors.txt, then the journal.
    let mut list = String::new();
    for (n, l, k) in &names {
        list.push_str(&format!("{:016x} {} {l}\n", n.to_bits(), k.label()));
    }
    write_if_changed(&out.join("names.txt"), list.as_bytes())
        .map_err(|e| format!("names.txt: {e}"))?;
    report.errors.sort();
    let mut errs = String::new();
    for (l, e) in &report.errors {
        errs.push_str(&format!("{:016x} {l}: {e}\n", Name::new(l).to_bits()));
    }
    write_if_changed(&out.join("errors.txt"), errs.as_bytes())
        .map_err(|e| format!("errors.txt: {e}"))?;
    let journaled: Vec<Name> = report.written.iter().map(|w| w.0).collect();
    out::journal(out, &journaled).map_err(|e| format!("journal: {e}"))?;

    // Stale files (sources deleted or renamed), unless something failed:
    // a failed glTF's parts are unknown this time, and must stay.
    if report.errors.is_empty() {
        let live: Vec<Name> = names.iter().map(|n| n.0).collect();
        if let Ok(dir) = std::fs::read_dir(out) {
            for e in dir.flatten() {
                let file = e.file_name();
                if let Some(n) = LooseFileName::parse(&file.to_string_lossy())
                    && live.binary_search(&n).is_err()
                    && std::fs::remove_file(e.path()).is_ok()
                {
                    report.pruned += 1;
                }
            }
        }
    }
    report.seconds = start.elapsed().as_secs_f64();
    Ok(report)
}

fn add_texture(
    list: &mut Vec<TextureJob>,
    label: String,
    usage: Usage,
    embedded: Option<Vec<u8>>,
    report: &mut Report,
) {
    if let Some(t) = list.iter_mut().find(|t| t.label == label) {
        if t.usage != usage {
            if usage.rank() > t.usage.rank() {
                report.warnings.push(format!(
                    "{label}: used as {:?} and {usage:?}; baked as {usage:?}",
                    t.usage
                ));
                t.usage = usage;
            } else {
                report.warnings.push(format!(
                    "{label}: used as {:?} and {usage:?}; baked as {:?}",
                    t.usage, t.usage
                ));
            }
        }
    } else {
        list.push(TextureJob {
            label,
            usage,
            embedded,
        });
    }
}

fn bake_texture(
    src: &Path,
    out: &Path,
    job: &TextureJob,
) -> Result<Option<(Name, String, u64)>, String> {
    let owned;
    let bytes = match &job.embedded {
        Some(b) => b.as_slice(),
        None => {
            owned = std::fs::read(src.join(&job.label)).map_err(|e| e.to_string())?;
            owned.as_slice()
        }
    };
    let name = Name::new(&job.label);
    let key = key_of(&[bytes, &job.usage.key().to_le_bytes()]);
    if out::existing_key(out, name) == Some(key) {
        return Ok(None);
    }
    let img = image::decode(bytes)?;
    let enc = encode::encode_texture(&img, job.usage)?;
    let refs: Vec<&[u8]> = enc.levels.iter().map(Vec::as_slice).collect();
    let file = texture::write(
        name,
        BAKER_VERSION,
        key,
        enc.format,
        enc.width,
        enc.height,
        &refs,
    );
    out::write_atomic(&out::path_of(out, name), &file).map_err(|e| e.to_string())?;
    Ok(Some((name, job.label.clone(), file.len() as u64)))
}

fn bake_data(src: &Path, out: &Path, label: &str) -> Result<Option<(Name, String, u64)>, String> {
    let bytes = std::fs::read(src.join(label)).map_err(|e| e.to_string())?;
    let name = Name::new(label);
    let key = key_of(&[&bytes]);
    if out::existing_key(out, name) == Some(key) {
        return Ok(None);
    }
    let mut w = Writer::new(AssetKind::Data, name, BAKER_VERSION);
    w.set_key(key).bytes(SectionKind::DATA, &bytes);
    let file = w.finish();
    out::write_atomic(&out::path_of(out, name), &file).map_err(|e| e.to_string())?;
    Ok(Some((name, label.to_string(), file.len() as u64)))
}

/// Bakes one sound, unless its baked file is up to date.
fn bake_sound(src: &Path, out: &Path, label: &str) -> Result<Option<(Name, String, u64)>, String> {
    let bytes = std::fs::read(src.join(label)).map_err(|e| e.to_string())?;
    let name = Name::new(label);
    let key = key_of(&[&bytes, b"sound"]);
    if out::existing_key(out, name) == Some(key) {
        return Ok(None);
    }
    let file = sound::bake(name, BAKER_VERSION, key, &bytes, &extension(label))?;
    out::write_atomic(&out::path_of(out, name), &file).map_err(|e| e.to_string())?;
    Ok(Some((name, label.to_owned(), file.len() as u64)))
}

fn write_scene(
    out: &Path,
    label: &str,
    nodes: &[kiln_format::scene::NodeSource],
    key: u64,
) -> Result<Option<(Name, String, u64)>, String> {
    let name = Name::new(label);
    if out::existing_key(out, name) == Some(key) {
        return Ok(None);
    }
    let file = kiln_format::scene::write(name, BAKER_VERSION, key, nodes);
    out::write_atomic(&out::path_of(out, name), &file).map_err(|e| e.to_string())?;
    Ok(Some((name, label.to_string(), file.len() as u64)))
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    out::write_atomic(path, bytes)
}

/// Packs every loose baked file in `baked` into one pack file (D99).
/// Returns the number of assets packed.
///
/// # Errors
/// A message naming what failed.
pub fn pack(baked: &Path, file: &Path) -> Result<usize, String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(baked)
        .map_err(|e| format!("{}: {e}", baked.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|f| LooseFileName::parse(&f.to_string_lossy()))
                .is_some()
        })
        .collect();
    paths.sort();
    let files: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display())))
        .collect::<Result<_, _>>()?;
    for (p, f) in paths.iter().zip(&files) {
        kiln_format::BakedFile::parse(f).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let refs: Vec<&[u8]> = files.iter().map(Vec::as_slice).collect();
    let mut bytes = Vec::new();
    kiln_format::pack::write(&mut bytes, &refs).map_err(|e| e.to_string())?;
    out::write_atomic(file, &bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(files.len())
}
