//! glTF 2.0 (`.gltf` with its buffers, or `.glb`): meshes, materials and
//! the model that places them (D104).
//!
//! Names (D101): the model is the file's own path; its parts are
//! `<path>#mesh/<mesh>/<primitive>` and `<path>#material/<index>`.
//! Images that are files become textures named by their own path (shared
//! by every model that uses them); embedded images become
//! `<path>#image/<index>`.

use crate::image::Usage;
use kiln_core::Name;
use kiln_format::material::{AlphaMode, MaterialInfo, SamplerKey, Wrap};
use kiln_format::model::ModelPart;
use kiln_format::scene::{NodeSource, ParamSource};
use kiln_format::{Vertex, mesh, model};
use kiln_math::{Quat, Transform, Vec2, Vec3};
use kiln_physics::Triangle;
use std::path::Path;

/// An image a model uses.
#[derive(Clone, Debug)]
pub struct ImageUse {
    /// The texture's name, as a path string.
    pub label: String,
    /// Its bytes, if embedded in the glTF (else read from `label`'s file).
    pub embedded: Option<Vec<u8>>,
    /// What the material uses it for.
    pub usage: Usage,
}

/// A glTF read and checked, not yet baked.
pub struct Source {
    /// The file's path from the source root.
    pub label: String,
    doc: gltf::Document,
    buffers: Vec<Vec<u8>>,
    /// Every file it reads besides itself (buffers), as paths from the
    /// source root: not baked as data files of their own.
    pub uses_files: Vec<String>,
    /// The images its materials use.
    pub images: Vec<ImageUse>,
    /// XXH3 of the glTF and its buffers.
    pub content_hash: u64,
}

/// Normalizes `dir/uri`: `\` to `/`, `.` and `..` resolved, `%xx` decoded.
pub fn join(dir: &str, uri: &str) -> String {
    let uri = percent_decode(uri);
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in uri.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            #[allow(clippy::cast_possible_truncation, reason = "two hex digits")]
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes base64 (a `data:` URI's payload).
fn base64(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Err("bad base64".into()),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            #[allow(clippy::cast_possible_truncation, reason = "one byte")]
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

fn data_uri(uri: &str) -> Option<Result<Vec<u8>, String>> {
    let rest = uri.strip_prefix("data:")?;
    let (_, payload) = rest.split_once(";base64,")?;
    Some(base64(payload))
}

fn dir_of(label: &str) -> &str {
    label.rsplit_once('/').map_or("", |(d, _)| d)
}

impl Source {
    /// Reads a glTF and its buffers, and works out which images it uses
    /// for what.
    ///
    /// # Errors
    /// A message naming what failed.
    pub fn read(root: &Path, label: &str) -> Result<Source, String> {
        let bytes = std::fs::read(root.join(label)).map_err(|e| format!("read: {e}"))?;
        let g = gltf::Gltf::from_slice(&bytes).map_err(|e| format!("glTF: {e}"))?;
        let dir = dir_of(label);
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        hasher.update(&bytes);
        let mut buffers = Vec::new();
        let mut uses_files = Vec::new();
        for b in g.buffers() {
            let data = match b.source() {
                gltf::buffer::Source::Bin => g.blob.clone().ok_or("missing GLB binary chunk")?,
                gltf::buffer::Source::Uri(uri) => {
                    if let Some(d) = data_uri(uri) {
                        d?
                    } else {
                        let path = join(dir, uri);
                        let d = std::fs::read(root.join(&path))
                            .map_err(|e| format!("buffer {path}: {e}"))?;
                        uses_files.push(path);
                        d
                    }
                }
            };
            if data.len() < b.length() {
                return Err(format!("buffer {} is shorter than declared", b.index()));
            }
            hasher.update(&data);
            buffers.push(data);
        }
        let doc = g.document;

        // What each image is used for; the strongest use wins (`rank`).
        let mut usage: Vec<Option<Usage>> = vec![None; doc.images().len()];
        let mut claim = |tex: gltf::Texture<'_>, u: Usage| {
            let i = tex.source().index();
            if usage[i].is_none_or(|old| u.rank() > old.rank()) {
                usage[i] = Some(u);
            }
        };
        for m in doc.materials() {
            let cutoff = (m.alpha_mode() != gltf::material::AlphaMode::Opaque)
                .then(|| m.alpha_cutoff().unwrap_or(0.5));
            let pbr = m.pbr_metallic_roughness();
            if let Some(t) = pbr.base_color_texture() {
                claim(t.texture(), Usage::Color { cutoff });
            }
            if let Some(t) = pbr.metallic_roughness_texture() {
                claim(t.texture(), Usage::Data);
            }
            if let Some(t) = m.normal_texture() {
                claim(t.texture(), Usage::Normal);
            }
            if let Some(t) = m.occlusion_texture() {
                claim(t.texture(), Usage::Single);
            }
            if let Some(t) = m.emissive_texture() {
                claim(t.texture(), Usage::Color { cutoff: None });
            }
        }
        let mut images = Vec::new();
        for img in doc.images() {
            let Some(u) = usage[img.index()] else {
                continue;
            };
            let (label, embedded) = match img.source() {
                gltf::image::Source::Uri { uri, .. } => match data_uri(uri) {
                    Some(d) => (format!("{label}#image/{}", img.index()), Some(d?)),
                    None => (join(dir, uri), None),
                },
                gltf::image::Source::View { view, .. } => {
                    let buf = &buffers[view.buffer().index()];
                    let bytes = buf
                        .get(view.offset()..view.offset() + view.length())
                        .ok_or("image view outside its buffer")?;
                    (
                        format!("{label}#image/{}", img.index()),
                        Some(bytes.to_vec()),
                    )
                }
            };
            images.push(ImageUse {
                label,
                embedded,
                usage: u,
            });
        }
        Ok(Source {
            label: label.to_string(),
            doc,
            buffers,
            uses_files,
            images,
            content_hash: hasher.digest(),
        })
    }

    /// The name of the texture an image index bakes to.
    fn image_name(&self, index: usize) -> Name {
        let img = self
            .doc
            .images()
            .nth(index)
            .expect("index from the document");
        match img.source() {
            gltf::image::Source::Uri { uri, .. } if !uri.starts_with("data:") => {
                Name::new(&join(dir_of(&self.label), uri))
            }
            _ => Name::new(&format!("{}#image/{index}", self.label)),
        }
    }

    /// The labels of every asset [`bake`](Source::bake) writes, model
    /// first: for the collision check, before any baking.
    pub fn part_labels(&self) -> Vec<String> {
        let mut out = vec![self.label.clone()];
        let hidden = self.collision_only_meshes();
        for m in self.doc.meshes().filter(|m| !hidden[m.index()]) {
            for p in m.primitives() {
                out.push(mesh_label(&self.label, m.index(), p.index()));
            }
        }
        for m in self.doc.materials() {
            if let Some(i) = m.index() {
                out.push(material_label(&self.label, i));
            }
        }
        out
    }

    /// Bakes every mesh and material, then the model. Returns
    /// `(label, file bytes)` with the model first; a part's cache key is
    /// the hash of its own contents, so an unchanged part isn't
    /// rewritten when another part of the file changes. Warnings (parts
    /// skipped) go to `warn`.
    ///
    /// # Errors
    /// A message naming what failed.
    pub fn bake(
        &self,
        baker_version: u32,
        model_key: u64,
        warn: &mut Vec<String>,
    ) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut files = Vec::new();
        for m in self.doc.materials() {
            let Some(i) = m.index() else { continue };
            let info = self.material(&m);
            let label = material_label(&self.label, i);
            let bytes = keyed(|key| info.write(Name::new(&label), baker_version, key));
            files.push((label, bytes));
        }
        let mut baked_meshes = vec![Vec::new(); self.doc.meshes().len()];
        let hidden = self.collision_only_meshes();
        for m in self.doc.meshes() {
            if hidden[m.index()] {
                continue; // only collides: no mesh file
            }
            for p in m.primitives() {
                let label = mesh_label(&self.label, m.index(), p.index());
                if p.mode() != gltf::mesh::Mode::Triangles {
                    warn.push(format!(
                        "{label}: {:?} primitives aren't supported, skipped",
                        p.mode()
                    ));
                    baked_meshes[m.index()].push(None);
                    continue;
                }
                let (vertices, indices) = match self.primitive(&p) {
                    Ok(v) => v,
                    Err(e) => {
                        warn.push(format!("{label}: {e}, skipped"));
                        baked_meshes[m.index()].push(None);
                        continue;
                    }
                };
                let material = p
                    .material()
                    .index()
                    .map_or(Name::NONE, |i| Name::new(&material_label(&self.label, i)));
                let name = Name::new(&label);
                let bytes = keyed(|key| {
                    mesh::write(name, baker_version, key, &vertices, &indices, material)
                });
                baked_meshes[m.index()].push(Some((name, material)));
                files.push((label, bytes));
            }
        }
        let mut parts = Vec::new();
        let scene = self
            .doc
            .default_scene()
            .or_else(|| self.doc.scenes().next());
        if let Some(scene) = scene {
            let mut stack: Vec<(gltf::Node<'_>, [[f32; 4]; 4])> =
                scene.nodes().map(|n| (n, IDENTITY)).collect();
            while let Some((node, parent)) = stack.pop() {
                if collision_of(&node) == Collision::Only {
                    continue; // collision only: not drawn
                }
                let world = mul(&parent, &node.transform().matrix());
                if let Some(m) = node.mesh() {
                    let (t, r, s) = decompose(&world);
                    for (mesh, material) in baked_meshes[m.index()].iter().flatten() {
                        parts.push(ModelPart::new(*mesh, *material, t, r, s));
                    }
                }
                stack.extend(node.children().map(|c| (c, world)));
            }
        }
        // Traversal order is a stack's: sort for a stable file.
        parts.sort_by_key(|p| (p.mesh, p.material, p.translation.map(f32::to_bits)));
        let model_bytes = model::write(Name::new(&self.label), baker_version, model_key, &parts);
        files.insert(0, (self.label.clone(), model_bytes));
        Ok(files)
    }

    /// The nodes with a `kind` custom property, as scene records (D113),
    /// parents first; each placed relative to its nearest ancestor that
    /// has a `kind` too. Empty if no node has one. Properties that aren't
    /// numbers, booleans or strings are skipped with a warning.
    pub fn scene_nodes(&self, warn: &mut Vec<String>) -> Vec<NodeSource> {
        let mut out: Vec<NodeSource> = Vec::new();
        let Some(scene) = self
            .doc
            .default_scene()
            .or_else(|| self.doc.scenes().next())
        else {
            return out;
        };
        // (node, the record it hangs under, its transform since that record)
        let mut stack: Vec<(gltf::Node<'_>, Option<usize>, [[f32; 4]; 4])> =
            scene.nodes().map(|n| (n, None, IDENTITY)).collect();
        stack.reverse();
        while let Some((node, under, since)) = stack.pop() {
            let m = mul(&since, &node.transform().matrix());
            let props = node
                .extras()
                .as_ref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok());
            let kind = props
                .as_ref()
                .and_then(|p| p.get("kind"))
                .and_then(serde_json::Value::as_str);
            let (next_under, next_since) = match (kind, &props) {
                (Some(kind), Some(serde_json::Value::Object(map))) => {
                    let (t, r, s) = decompose(&m);
                    let mut rec = NodeSource {
                        kind: kind.to_string(),
                        name: node.name().unwrap_or_default().to_string(),
                        model: String::new(),
                        parent: under,
                        local: Transform::new(t, r, s),
                        tick: 0,
                        params: Vec::new(),
                    };
                    for (key, value) in map {
                        let label = || format!("{}: node {:?}: `{key}`", self.label, node.name());
                        match (key.as_str(), value) {
                            ("kind", _) => {}
                            ("model", serde_json::Value::String(v)) => rec.model = v.clone(),
                            ("tick", v) if v.as_u64().is_some() => {
                                rec.tick =
                                    u32::try_from(v.as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
                            }
                            (_, serde_json::Value::Number(v)) => {
                                #[allow(
                                    clippy::cast_possible_truncation,
                                    reason = "f32 parameters"
                                )]
                                let x = v.as_f64().unwrap_or(0.0) as f32;
                                rec.params.push((key.clone(), ParamSource::Number(x)));
                            }
                            (_, serde_json::Value::Bool(b)) => rec
                                .params
                                .push((key.clone(), ParamSource::Number(f32::from(u8::from(*b))))),
                            (_, serde_json::Value::String(v)) => {
                                rec.params.push((key.clone(), ParamSource::Text(v.clone())));
                            }
                            _ => warn.push(format!("{}: skipped (not a number or text)", label())),
                        }
                    }
                    out.push(rec);
                    (Some(out.len() - 1), IDENTITY)
                }
                _ => (under, m),
            };
            let children: Vec<_> = node.children().collect();
            for c in children.into_iter().rev() {
                stack.push((c, next_under, next_since));
            }
        }
        out
    }

    /// Per mesh: whether only `collision: "only"` branches use it (so it
    /// isn't drawn and needs no mesh file).
    fn collision_only_meshes(&self) -> Vec<bool> {
        let n = self.doc.meshes().len();
        let (mut drawn, mut only) = (vec![false; n], vec![false; n]);
        let mut stack: Vec<(gltf::Node<'_>, bool)> = self
            .doc
            .scenes()
            .flat_map(|s| s.nodes())
            .map(|n| (n, false))
            .collect();
        while let Some((node, hidden)) = stack.pop() {
            let hidden = hidden || collision_of(&node) == Collision::Only;
            if let Some(m) = node.mesh() {
                if hidden {
                    only[m.index()] = true;
                } else {
                    drawn[m.index()] = true;
                }
            }
            stack.extend(node.children().map(|c| (c, hidden)));
        }
        (0..n).map(|i| only[i] && !drawn[i]).collect()
    }

    /// The collision triangles (D117) in world space, or `None` if the
    /// file marks none. A node's `collision` custom property marks its
    /// meshes and its children's: `true` (drawn too) or `"only"` (it and
    /// its children left out of the model); `false` unmarks a branch. `"collision": "all"`
    /// on the glTF scene marks every mesh. Triangles that aren't in
    /// `Triangles` mode are skipped with a warning.
    pub fn collision_triangles(&self, warn: &mut Vec<String>) -> Option<Vec<Triangle>> {
        let scene = self
            .doc
            .default_scene()
            .or_else(|| self.doc.scenes().next())?;
        let all = scene
            .extras()
            .as_ref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
            .and_then(|v| v.get("collision").cloned())
            .is_some_and(|v| v.as_str() == Some("all") || v.as_bool() == Some(true));
        let mut marked = all;
        let mut out = Vec::new();
        let mut stack: Vec<(gltf::Node<'_>, [[f32; 4]; 4], bool)> =
            scene.nodes().map(|n| (n, IDENTITY, all)).collect();
        while let Some((node, parent, inherited)) = stack.pop() {
            let world = mul(&parent, &node.transform().matrix());
            let on = match collision_of(&node) {
                Collision::Unset => inherited,
                Collision::Off => false,
                Collision::On | Collision::Only => {
                    marked = true;
                    true
                }
            };
            if on && let Some(m) = node.mesh() {
                for p in m.primitives() {
                    if p.mode() != gltf::mesh::Mode::Triangles {
                        warn.push(format!(
                            "{}: mesh {} primitive {}: {:?} primitives can't collide, skipped",
                            self.label,
                            m.index(),
                            p.index(),
                            p.mode()
                        ));
                        continue;
                    }
                    let r = p.reader(|b| self.buffers.get(b.index()).map(Vec::as_slice));
                    let Some(pos) = r.read_positions() else {
                        continue;
                    };
                    let pos: Vec<Vec3> = pos.map(|v| transform_point(&world, v)).collect();
                    let n = pos.len();
                    let indices: Vec<usize> = match r.read_indices() {
                        Some(i) => i.into_u32().map(|i| i as usize).collect(),
                        None => (0..n).collect(),
                    };
                    if indices.iter().any(|&i| i >= n) {
                        warn.push(format!(
                            "{}: mesh {}: bad indices, skipped",
                            self.label,
                            m.index()
                        ));
                        continue;
                    }
                    for t in indices.as_chunks::<3>().0 {
                        out.push(Triangle::new(pos[t[0]], pos[t[1]], pos[t[2]]));
                    }
                }
            }
            stack.extend(node.children().map(|c| (c, world, on)));
        }
        marked.then_some(out)
    }

    fn material(&self, m: &gltf::Material<'_>) -> MaterialInfo {
        let pbr = m.pbr_metallic_roughness();
        let tex = |t: Option<gltf::Texture<'_>>| {
            t.map_or(0, |t| self.image_name(t.source().index()).to_bits())
        };
        // One sampler per material (D103): the base colour's, else the
        // first texture's.
        let sampler = [
            pbr.base_color_texture().map(|t| t.texture()),
            pbr.metallic_roughness_texture().map(|t| t.texture()),
            m.normal_texture().map(|t| t.texture()),
        ]
        .into_iter()
        .flatten()
        .next()
        .map_or(SamplerKey::DEFAULT, |t| sampler_key(&t.sampler()));
        MaterialInfo {
            base_color: pbr.base_color_factor(),
            emissive: m
                .emissive_factor()
                .map(|e| e * m.emissive_strength().unwrap_or(1.0)),
            alpha_cutoff: m.alpha_cutoff().unwrap_or(0.5),
            metallic: pbr.metallic_factor(),
            roughness: pbr.roughness_factor(),
            normal_scale: m.normal_texture().map_or(1.0, |t| t.scale()),
            occlusion_strength: m.occlusion_texture().map_or(1.0, |t| t.strength()),
            base_color_texture: tex(pbr.base_color_texture().map(|t| t.texture())),
            metallic_roughness_texture: tex(pbr.metallic_roughness_texture().map(|t| t.texture())),
            normal_texture: tex(m.normal_texture().map(|t| t.texture())),
            occlusion_texture: tex(m.occlusion_texture().map(|t| t.texture())),
            emissive_texture: tex(m.emissive_texture().map(|t| t.texture())),
            alpha_mode: match m.alpha_mode() {
                gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
                gltf::material::AlphaMode::Mask => AlphaMode::Mask,
                gltf::material::AlphaMode::Blend => AlphaMode::Blend,
            } as u32,
            flags: if m.double_sided() {
                MaterialInfo::DOUBLE_SIDED
            } else {
                0
            },
            sampler: sampler.0,
            reserved: 0,
        }
    }

    fn primitive(&self, p: &gltf::Primitive<'_>) -> Result<(Vec<Vertex>, Vec<u32>), String> {
        let r = p.reader(|b| self.buffers.get(b.index()).map(Vec::as_slice));
        let pos: Vec<[f32; 3]> = r.read_positions().ok_or("no positions")?.collect();
        let n = pos.len();
        if n == 0 {
            return Err("no vertices".into());
        }
        let indices: Vec<u32> = match r.read_indices() {
            Some(i) => i.into_u32().collect(),
            None => (0..u32::try_from(n).map_err(|_| "too many vertices")?).collect(),
        };
        if !indices.len().is_multiple_of(3) || indices.iter().any(|&i| i as usize >= n) {
            return Err("bad indices".into());
        }
        let normals: Vec<[f32; 3]> = match r.read_normals() {
            Some(it) => it.collect(),
            None => smooth_normals(&pos, &indices),
        };
        let uvs: Vec<[f32; 2]> = match r.read_tex_coords(0) {
            Some(it) => it.into_f32().collect(),
            None => vec![[0.0; 2]; n],
        };
        if normals.len() != n || uvs.len() != n {
            return Err("attribute counts differ".into());
        }
        let vertices: Vec<Vertex> = (0..n)
            .map(|i| {
                let [x, y, z] = normals[i];
                let normal = if x * x + y * y + z * z > 1e-12 {
                    Vec3::new(x, y, z)
                } else {
                    Vec3::Y
                };
                Vertex::new(
                    Vec3::new(pos[i][0], pos[i][1], pos[i][2]),
                    normal,
                    Vec2::new(uvs[i][0], uvs[i][1]),
                )
            })
            .collect();
        // Triangles in the order the GPU's vertex cache likes, then the
        // vertices in the order the triangles first use them (D76, D104).
        let mut indices = meshopt::optimize_vertex_cache(&indices, n);
        let vertices = meshopt::optimize_vertex_fetch(&mut indices, &vertices);
        Ok((vertices, indices))
    }
}

/// Runs `write` with key 0, then again with the hash of that output as
/// the key: a part's key names its own contents.
fn keyed(write: impl Fn(u64) -> Vec<u8>) -> Vec<u8> {
    let key = xxhash_rust::xxh3::xxh3_64(&write(0));
    write(key)
}

/// A mesh part's label.
pub fn mesh_label(file: &str, mesh: usize, primitive: usize) -> String {
    format!("{file}#mesh/{mesh}/{primitive}")
}

/// A material's label.
pub fn material_label(file: &str, index: usize) -> String {
    format!("{file}#material/{index}")
}

fn sampler_key(s: &gltf::texture::Sampler<'_>) -> SamplerKey {
    use gltf::texture::{MagFilter, MinFilter, WrappingMode};
    let wrap = |w: WrappingMode| match w {
        WrappingMode::ClampToEdge => Wrap::Clamp,
        WrappingMode::MirroredRepeat => Wrap::Mirror,
        WrappingMode::Repeat => Wrap::Repeat,
    };
    let mag_nearest = s.mag_filter() == Some(MagFilter::Nearest);
    let (min_nearest, mip_nearest) = match s.min_filter() {
        Some(MinFilter::Nearest | MinFilter::NearestMipmapNearest) => (true, true),
        Some(MinFilter::NearestMipmapLinear) => (true, false),
        Some(MinFilter::LinearMipmapNearest) => (false, true),
        _ => (false, false),
    };
    SamplerKey::new(
        wrap(s.wrap_s()),
        wrap(s.wrap_t()),
        mag_nearest,
        min_nearest,
        mip_nearest,
    )
}

/// Normals for a mesh that has none: each vertex the normalized sum of
/// its triangles' (area-weighted) normals.
fn smooth_normals(pos: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut out = vec![[0.0f32; 3]; pos.len()];
    for t in indices.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|i| {
            let p = pos[i as usize];
            Vec3::new(p[0], p[1], p[2])
        });
        let n = (b - a).cross(c - a);
        for &i in t {
            let o = &mut out[i as usize];
            o[0] += n.x;
            o[1] += n.y;
            o[2] += n.z;
        }
    }
    out
}

const IDENTITY: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// A node's `collision` custom property.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Collision {
    /// Not given: as its parent.
    Unset,
    /// `false`.
    Off,
    /// `true`: collides and is drawn.
    On,
    /// `"only"`: collides, isn't drawn.
    Only,
}

fn collision_of(node: &gltf::Node<'_>) -> Collision {
    let v = node
        .extras()
        .as_ref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
        .and_then(|v| v.get("collision").cloned());
    match v {
        Some(serde_json::Value::Bool(true)) => Collision::On,
        Some(serde_json::Value::Bool(false)) => Collision::Off,
        Some(serde_json::Value::String(s)) if s == "only" => Collision::Only,
        _ => Collision::Unset,
    }
}

/// `m * (p, 1)`, column-major.
fn transform_point(m: &[[f32; 4]; 4], p: [f32; 3]) -> Vec3 {
    let r = |i: usize| m[0][i] * p[0] + m[1][i] * p[1] + m[2][i] * p[2] + m[3][i];
    Vec3::new(r(0), r(1), r(2))
}

/// `a * b`, column-major (`m[column][row]`, as glTF stores them).
fn mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    for (c, col) in out.iter_mut().enumerate() {
        for (r, v) in col.iter_mut().enumerate() {
            *v = a[0][r] * b[c][0] + a[1][r] * b[c][1] + a[2][r] * b[c][2] + a[3][r] * b[c][3];
        }
    }
    out
}

/// A matrix as translation, rotation and scale (a shear, which a node
/// hierarchy with non-uniform scale can make, is lost).
fn decompose(m: &[[f32; 4]; 4]) -> (Vec3, Quat, Vec3) {
    let t = Vec3::new(m[3][0], m[3][1], m[3][2]);
    let cols = [0, 1, 2].map(|c| Vec3::new(m[c][0], m[c][1], m[c][2]));
    let mut s = cols.map(Vec3::length);
    // A mirrored matrix: flip one axis so the rest is a rotation.
    if cols[0].cross(cols[1]).dot(cols[2]) < 0.0 {
        s[0] = -s[0];
    }
    let [x, y, z] = [0, 1, 2].map(|i| {
        if s[i] == 0.0 {
            Vec3::ZERO
        } else {
            cols[i] * (1.0 / s[i])
        }
    });
    // Rotation matrix to quaternion (Shepperd's method: the largest of
    // the four candidates, for precision).
    let (m00, m11, m22) = (x.x, y.y, z.z);
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let r = (1.0 + trace).sqrt() * 2.0;
        Quat {
            x: (y.z - z.y) / r,
            y: (z.x - x.z) / r,
            z: (x.y - y.x) / r,
            w: 0.25 * r,
        }
    } else if m00 > m11 && m00 > m22 {
        let r = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        Quat {
            x: 0.25 * r,
            y: (y.x + x.y) / r,
            z: (z.x + x.z) / r,
            w: (y.z - z.y) / r,
        }
    } else if m11 > m22 {
        let r = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        Quat {
            x: (y.x + x.y) / r,
            y: 0.25 * r,
            z: (z.y + y.z) / r,
            w: (z.x - x.z) / r,
        }
    } else {
        let r = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        Quat {
            x: (z.x + x.z) / r,
            y: (z.y + y.z) / r,
            z: 0.25 * r,
            w: (x.y - y.x) / r,
        }
    };
    let q = if q.length_squared() > 0.0 {
        q.normalize()
    } else {
        Quat::IDENTITY
    };
    (t, q, Vec3::new(s[0], s[1], s[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            join("models/sponza", "textures/a.png"),
            "models/sponza/textures/a.png"
        );
        assert_eq!(
            join("models/sponza", "../shared/b%20c.png"),
            "models/shared/b c.png"
        );
        assert_eq!(join("", "./x.png"), "x.png");
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(
            data_uri("data:application/octet-stream;base64,AAEC")
                .unwrap()
                .unwrap(),
            [0, 1, 2]
        );
    }

    #[test]
    fn decomposes_what_it_composes() {
        let q = Quat::from_axis_angle(Vec3::new(1.0, 2.0, 3.0).normalize(), 1.1);
        let s = Vec3::new(2.0, 0.5, 3.0);
        let t = Vec3::new(4.0, -5.0, 6.0);
        // Columns: rotated, scaled axes; then the translation.
        let ax = [Vec3::X, Vec3::Y, Vec3::Z].map(|a| q.mul_vec3(a));
        let m = [
            [ax[0].x * s.x, ax[0].y * s.x, ax[0].z * s.x, 0.0],
            [ax[1].x * s.y, ax[1].y * s.y, ax[1].z * s.y, 0.0],
            [ax[2].x * s.z, ax[2].y * s.z, ax[2].z * s.z, 0.0],
            [t.x, t.y, t.z, 1.0],
        ];
        let (t2, q2, s2) = decompose(&m);
        assert!((t2 - t).length() < 1e-5);
        assert!((s2 - s).length() < 1e-5);
        assert!(q2.dot(q).abs() > 0.99999, "{q:?} {q2:?}");
        assert_eq!(mul(&IDENTITY, &m), m);
    }
}
