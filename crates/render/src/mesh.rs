//! Mesh data on the CPU: [`Vertex`], [`MeshData`], the built-in shapes,
//! and the [`Meshes`] store the game keeps.

use kiln_core::Pool;
use kiln_math::{Vec2, Vec3, sin_cos};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A mesh in a [`Meshes`] store. The type itself is only a label for
/// [`MeshHandle`].
#[derive(Debug)]
pub struct Mesh {
    _private: (),
}

/// Refers to a mesh in a [`Meshes`] store (D79, D90).
pub type MeshHandle = kiln_core::Handle<Mesh>;

/// One corner of a mesh, as the GPU reads it: 24 bytes (D76).
///
/// The normal (which way the surface faces, for lighting) is squeezed
/// from three floats into two 16-bit numbers with an *octahedral* mapping:
/// accurate to a few thousandths of a degree, a third of the size.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    position: [f32; 3],
    normal: [i16; 2],
    uv: [f32; 2],
}

const _: () = assert!(size_of::<Vertex>() == 24);

impl Vertex {
    /// A vertex at `position` (in the mesh's own space) facing `normal`
    /// (any length but zero), with texture coordinate `uv`.
    #[must_use]
    pub fn new(position: Vec3, normal: Vec3, uv: Vec2) -> Vertex {
        Vertex {
            position: [position.x, position.y, position.z],
            normal: encode_normal(normal),
            uv: [uv.x, uv.y],
        }
    }

    /// Where it is.
    #[must_use]
    pub fn position(&self) -> Vec3 {
        Vec3::new(self.position[0], self.position[1], self.position[2])
    }

    /// Which way it faces: unit length, as the shader will decode it.
    #[must_use]
    pub fn normal(&self) -> Vec3 {
        let e = Vec2::new(
            f32::from(self.normal[0]) / 32767.0,
            f32::from(self.normal[1]) / 32767.0,
        );
        let z = 1.0 - e.x.abs() - e.y.abs();
        let t = (-z).max(0.0);
        Vec3::new(
            e.x + if e.x >= 0.0 { -t } else { t },
            e.y + if e.y >= 0.0 { -t } else { t },
            z,
        )
        .normalize()
    }

    /// Its texture coordinate.
    #[must_use]
    pub fn uv(&self) -> Vec2 {
        Vec2::new(self.uv[0], self.uv[1])
    }
}

/// Octahedral encoding (Cigolle et al. 2014, D76): project the unit vector
/// onto the octahedron |x| + |y| + |z| = 1, then unfold the lower half
/// over the square.
fn encode_normal(n: Vec3) -> [i16; 2] {
    let sum = n.x.abs() + n.y.abs() + n.z.abs();
    debug_assert!(sum > 0.0, "a normal can't be zero");
    let n = n * (1.0 / sum);
    let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
    let (x, y) = if n.z >= 0.0 {
        (n.x, n.y)
    } else {
        ((1.0 - n.y.abs()) * sign(n.x), (1.0 - n.x.abs()) * sign(n.y))
    };
    #[allow(clippy::cast_possible_truncation, reason = "clamped to ±32767")]
    let snorm = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    [snorm(x), snorm(y)]
}

/// A mesh being put together on the CPU: corners and the triangles
/// between them. Hand it to a [`Meshes`] store, which keeps it and gives
/// back its handle; a renderer copies it to the GPU.
///
/// Triangles are three indices into `vertices`, counter-clockwise when
/// seen from the front (the back isn't drawn).
///
/// ```
/// use kiln_math::{Vec2, Vec3};
/// use kiln_render::{MeshData, Vertex};
/// // One triangle in the ground plane, facing up.
/// let mut m = MeshData::new();
/// let a = m.vertex(Vertex::new(Vec3::ZERO, Vec3::Y, Vec2::ZERO));
/// let b = m.vertex(Vertex::new(Vec3::Z, Vec3::Y, Vec2::Y));
/// let c = m.vertex(Vertex::new(Vec3::X, Vec3::Y, Vec2::X));
/// m.triangle(a, b, c);
/// assert_eq!(m.triangles(), 1);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshData {
    /// The corners.
    pub vertices: Vec<Vertex>,
    /// Three per triangle, each an index into `vertices`.
    pub indices: Vec<u32>,
}

impl MeshData {
    /// An empty mesh.
    #[must_use]
    pub fn new() -> MeshData {
        MeshData::default()
    }

    /// Removes everything, keeping the memory (to rebuild a mesh in place,
    /// such as terrain, without allocating).
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
    }

    /// Adds a corner and returns its index.
    pub fn vertex(&mut self, v: Vertex) -> u32 {
        let i = u32::try_from(self.vertices.len()).expect("a mesh has under 2^32 vertices");
        self.vertices.push(v);
        i
    }

    /// Adds a triangle between three corners, counter-clockwise seen from
    /// its front.
    pub fn triangle(&mut self, a: u32, b: u32, c: u32) {
        self.indices.extend_from_slice(&[a, b, c]);
    }

    /// How many triangles it has.
    #[must_use]
    pub fn triangles(&self) -> usize {
        self.indices.len() / 3
    }

    /// The smallest sphere around the box that holds every vertex: its
    /// centre and radius. The renderer culls instances by it (D74).
    #[must_use]
    pub fn bounding_sphere(&self) -> (Vec3, f32) {
        let Some(first) = self.vertices.first() else {
            return (Vec3::ZERO, 0.0);
        };
        let (mut min, mut max) = (first.position(), first.position());
        for v in &self.vertices {
            min = min.min(v.position());
            max = max.max(v.position());
        }
        let center = (min + max) * 0.5;
        let mut r2 = 0.0f32;
        for v in &self.vertices {
            r2 = r2.max((v.position() - center).length_squared());
        }
        (center, r2.sqrt())
    }

    /// A cube 1 unit on a side, centred on the origin: 24 vertices (each
    /// face has its own, for flat shading), 12 triangles.
    #[must_use]
    pub fn cube() -> MeshData {
        let mut m = MeshData {
            vertices: Vec::with_capacity(24),
            indices: Vec::with_capacity(36),
        };
        // Each face: its normal and two edge directions with u × v = n.
        let faces = [
            (Vec3::X, Vec3::Y, Vec3::Z),
            (-Vec3::X, Vec3::Z, Vec3::Y),
            (Vec3::Y, Vec3::Z, Vec3::X),
            (-Vec3::Y, Vec3::X, Vec3::Z),
            (Vec3::Z, Vec3::X, Vec3::Y),
            (-Vec3::Z, Vec3::Y, Vec3::X),
        ];
        for (n, u, v) in faces {
            let corner = |su: f32, sv: f32| {
                Vertex::new(
                    (n + u * su + v * sv) * 0.5,
                    n,
                    Vec2::new(su * 0.5 + 0.5, sv * 0.5 + 0.5),
                )
            };
            let a = m.vertex(corner(-1.0, -1.0));
            let b = m.vertex(corner(1.0, -1.0));
            let c = m.vertex(corner(1.0, 1.0));
            let d = m.vertex(corner(-1.0, 1.0));
            m.triangle(a, b, c);
            m.triangle(a, c, d);
        }
        m
    }

    /// A sphere 1 unit across (radius 0.5), centred on the origin, with
    /// `segments` slices around (at least 3) and `rings` bands from pole
    /// to pole (at least 2). `sphere(32, 16)` is round enough up close:
    /// 561 vertices, 960 triangles.
    #[must_use]
    pub fn sphere(segments: u32, rings: u32) -> MeshData {
        let (segments, rings) = (segments.max(3), rings.max(2));
        let mut m = MeshData {
            vertices: Vec::with_capacity(((segments + 1) * (rings + 1)) as usize),
            indices: Vec::with_capacity((segments * (rings - 1) * 6) as usize),
        };
        #[allow(clippy::cast_precision_loss, reason = "small counts")]
        for ring in 0..=rings {
            let v = ring as f32 / rings as f32;
            let (sin_t, cos_t) = sin_cos(v * std::f32::consts::PI);
            for seg in 0..=segments {
                let u = seg as f32 / segments as f32;
                let (sin_p, cos_p) = sin_cos(u * std::f32::consts::TAU);
                let n = Vec3::new(sin_t * cos_p, cos_t, sin_t * sin_p);
                // The poles' sin isn't exactly 0: give them the exact
                // normal.
                let n = if ring == 0 {
                    Vec3::Y
                } else if ring == rings {
                    -Vec3::Y
                } else {
                    n
                };
                m.vertex(Vertex::new(n * 0.5, n, Vec2::new(u, v)));
            }
        }
        // Row by row, in strip order, so the GPU reuses the vertices it
        // has just transformed (D76).
        for ring in 0..rings {
            for seg in 0..segments {
                let a = ring * (segments + 1) + seg;
                let b = a + 1;
                let c = a + segments + 1;
                let d = c + 1;
                // The top and bottom rows are fans: one triangle a cell.
                if ring != 0 {
                    m.triangle(a, b, c);
                }
                if ring != rings - 1 {
                    m.triangle(b, d, c);
                }
            }
        }
        m
    }

    /// A flat square 1 unit on a side in the ground (XZ) plane, centred on
    /// the origin and facing up, cut into `cells` × `cells` squares (at
    /// least 1). UVs run 0 to 1 across it. Scale it per instance for a
    /// floor; more cells only matter once vertices are moved (terrain).
    #[must_use]
    pub fn plane(cells: u32) -> MeshData {
        let cells = cells.max(1);
        let side = cells + 1;
        let mut m = MeshData {
            vertices: Vec::with_capacity((side * side) as usize),
            indices: Vec::with_capacity((cells * cells * 6) as usize),
        };
        #[allow(clippy::cast_precision_loss, reason = "small counts")]
        for z in 0..side {
            for x in 0..side {
                let uv = Vec2::new(x as f32 / cells as f32, z as f32 / cells as f32);
                m.vertex(Vertex::new(
                    Vec3::new(uv.x - 0.5, 0.0, uv.y - 0.5),
                    Vec3::Y,
                    uv,
                ));
            }
        }
        for z in 0..cells {
            for x in 0..cells {
                let a = z * side + x;
                let b = a + 1;
                let c = a + side;
                let d = c + 1;
                m.triangle(a, c, b);
                m.triangle(b, c, d);
            }
        }
        m
    }
}

/// The game's meshes, in plain memory: hands out the [`MeshHandle`]s
/// instances name (D90).
///
/// Like [`Instances`](crate::Instances), it has no GPU inside, so it lives
/// through a lost GPU. A [`MeshRenderer`](crate::MeshRenderer) copies
/// each mesh to the GPU the first time it sees the store, and after that
/// only the meshes that were added, replaced or removed. After a loss, the
/// new renderer copies every live mesh into its old handle by itself:
/// handles never change, whatever was removed before (R3: with handles
/// that came from the renderer, a game that had removed a mesh got
/// different handles after a loss, and instances drew the wrong mesh).
///
/// The price is a copy of each mesh in normal memory beside the GPU's
/// (24 bytes a vertex, 4 an index). Phase 11's asset store will be able to
/// reload from disk instead.
///
/// ```
/// use kiln_math::Vec3;
/// use kiln_render::{Instance, Instances, MeshData, Meshes};
/// // When the game starts (no GPU needed):
/// let mut meshes = Meshes::new();
/// let cube = meshes.add(MeshData::cube());
/// let mut instances = Instances::new();
/// instances.add(cube, Instance::new(Vec3::ZERO));
/// // Each frame: `renderer.prepare(frame, &meshes, &mut instances, &view_proj)`.
/// ```
#[derive(Debug)]
pub struct Meshes {
    /// Tells stores apart, so a renderer knows when it is given another.
    id: u64,
    pool: Pool<MeshData>,
    /// By slot: the change count when the slot last changed.
    changed: Vec<u64>,
    /// Counts every add, replace and remove.
    changes: u64,
}

impl Default for Meshes {
    fn default() -> Meshes {
        Meshes::new()
    }
}

impl Clone for Meshes {
    /// A copy with an identity of its own: a renderer given it copies it
    /// whole, as for any other store.
    fn clone(&self) -> Meshes {
        Meshes {
            id: Meshes::next_id(),
            pool: self.pool.clone(),
            changed: self.changed.clone(),
            changes: self.changes,
        }
    }
}

impl Meshes {
    /// An empty store.
    #[must_use]
    pub fn new() -> Meshes {
        Meshes {
            id: Meshes::next_id(),
            pool: Pool::new(),
            changed: Vec::new(),
            changes: 0,
        }
    }

    fn next_id() -> u64 {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        NEXT_ID.fetch_add(1, Relaxed)
    }

    fn touch(&mut self, slot: u32) {
        let slot = slot as usize;
        if slot >= self.changed.len() {
            self.changed.resize(slot + 1, 0);
        }
        self.changes += 1;
        self.changed[slot] = self.changes;
    }

    /// Adds a mesh and returns its handle. Works while the game runs:
    /// generated terrain goes the same way as a built-in cube (D76); the
    /// renderer copies it to the GPU at its next `prepare`.
    ///
    /// # Panics
    /// If the indices aren't whole triangles, or name a vertex that
    /// doesn't exist.
    pub fn add(&mut self, mesh: MeshData) -> MeshHandle {
        check(&mesh);
        let h = self.pool.insert(mesh);
        self.touch(h.index());
        h.cast()
    }

    /// Swaps a mesh's geometry for `mesh`, keeping its handle, so every
    /// instance of it changes shape. `false` (and nothing changes) if the
    /// handle is stale.
    ///
    /// # Panics
    /// As [`add`](Meshes::add).
    pub fn replace(&mut self, handle: MeshHandle, mesh: MeshData) -> bool {
        check(&mesh);
        let Some(slot) = self.pool.get_mut(handle.cast()) else {
            return false;
        };
        *slot = mesh;
        self.touch(handle.index());
        true
    }

    /// Removes a mesh and gives its data back. Its instances stop being
    /// drawn; a later mesh that takes over the slot isn't drawn for them
    /// either (D79). `None` if the handle was already stale.
    pub fn remove(&mut self, handle: MeshHandle) -> Option<MeshData> {
        let data = self.pool.remove(handle.cast())?;
        self.touch(handle.index());
        Some(data)
    }

    /// The mesh, or `None` if the handle is stale.
    #[must_use]
    pub fn get(&self, handle: MeshHandle) -> Option<&MeshData> {
        self.pool.get(handle.cast())
    }

    /// Whether the handle names a live mesh.
    #[must_use]
    pub fn contains(&self, handle: MeshHandle) -> bool {
        self.pool.contains(handle.cast())
    }

    /// How many meshes there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pool.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pool.is_empty()
    }

    // What the renderer reads.

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The change count: it moves with every add, replace and remove.
    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    /// How many slots exist, live or free.
    pub(crate) fn slots(&self) -> usize {
        self.changed.len()
    }

    /// Slot `slot`'s change count, its mesh and its handle (if live).
    pub(crate) fn slot(&self, slot: usize) -> (u64, Option<(MeshHandle, &MeshData)>) {
        #[allow(clippy::cast_possible_truncation, reason = "the pool's u32 slots")]
        let live = self.pool.handle_at(slot as u32).map(|h| {
            let data = self.pool.get(h).expect("handle_at gives live handles");
            (h.cast(), data)
        });
        (self.changed[slot], live)
    }
}

/// Panics unless the indices are whole triangles of existing vertices.
fn check(mesh: &MeshData) {
    let vertex_count = u32::try_from(mesh.vertices.len()).expect("a mesh has under 2^32 vertices");
    assert!(
        u32::try_from(mesh.indices.len()).is_ok(),
        "a mesh has under 2^32 indices"
    );
    assert!(
        mesh.indices.len().is_multiple_of(3),
        "a mesh's indices come in threes (triangles)"
    );
    assert!(
        mesh.indices.iter().all(|&i| i < vertex_count),
        "a mesh index names a vertex that doesn't exist"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meshes_hand_out_handles_and_count_changes() {
        let mut m = Meshes::new();
        let cube = m.add(MeshData::cube());
        let sphere = m.add(MeshData::sphere(4, 2));
        assert_eq!((m.len(), m.slots(), m.changes()), (2, 2, 2));
        assert_eq!(m.get(cube), Some(&MeshData::cube()));
        assert!(m.replace(cube, MeshData::plane(1)));
        assert_eq!(m.slot(0).0, 3);
        assert_eq!(m.remove(sphere), Some(MeshData::sphere(4, 2)));
        assert!(m.remove(sphere).is_none() && !m.replace(sphere, MeshData::cube()));
        assert!(!m.contains(sphere) && m.slot(1).1.is_none());
        assert_eq!(m.changes(), 4, "stale calls change nothing");
        let again = m.add(MeshData::cube());
        assert_eq!(again.index(), sphere.index());
        assert_ne!(again, sphere);
        let (changed, live) = m.slot(1);
        assert_eq!((changed, live.map(|l| l.0)), (5, Some(again)));
        assert_ne!(m.clone().id(), m.id());
    }

    #[test]
    #[should_panic(expected = "come in threes")]
    fn a_mesh_of_part_triangles_is_refused() {
        let mut d = MeshData::cube();
        d.indices.pop();
        Meshes::new().add(d);
    }
    use kiln_math::Rng;

    /// D76: within a few thousandths of a degree, for any direction.
    #[test]
    fn normals_survive_the_octahedral_round_trip() {
        let mut r = Rng::new(5);
        let mut worst = 1.0f32;
        let axes = [Vec3::X, Vec3::Y, Vec3::Z, -Vec3::X, -Vec3::Y, -Vec3::Z];
        let random = (0..20_000).filter_map(|_| {
            let n = Vec3::new(
                r.range_f32(-1.0, 1.0),
                r.range_f32(-1.0, 1.0),
                r.range_f32(-1.0, 1.0),
            );
            (n.length_squared() > 0.01).then(|| n.normalize())
        });
        for n in axes.into_iter().chain(random) {
            let back = Vertex::new(Vec3::ZERO, n * 3.0, Vec2::ZERO).normal();
            worst = worst.min(back.dot(n));
        }
        // cos(0.01°) = 0.99999998; allow for f32 rounding in the test.
        assert!(worst > 0.999_999, "worst cosine {worst}");
    }

    /// Every triangle of every built-in mesh faces the way its vertices'
    /// normals say (so it is counter-clockwise from outside), and every
    /// index is in range.
    #[test]
    fn built_in_meshes_face_outwards() {
        let meshes = [
            ("cube", MeshData::cube(), 12),
            ("sphere", MeshData::sphere(16, 8), 16 * 7 * 2),
            ("coarse sphere", MeshData::sphere(3, 2), 6),
            ("plane", MeshData::plane(4), 32),
            ("plane 1", MeshData::plane(1), 2),
        ];
        for (name, m, triangles) in meshes {
            assert_eq!(m.triangles(), triangles, "{name}");
            for t in m.indices.chunks(3) {
                let [a, b, c] = [t[0], t[1], t[2]].map(|i| m.vertices[i as usize]);
                let face = (b.position() - a.position()).cross(c.position() - a.position());
                assert!(face.length() > 1e-6, "{name}: an empty triangle");
                for v in [a, b, c] {
                    assert!(face.normalize().dot(v.normal()) > 0.3, "{name}: {t:?}");
                }
            }
        }
    }

    #[test]
    fn bounding_spheres() {
        let (c, r) = MeshData::cube().bounding_sphere();
        assert!(c.abs_diff_eq(Vec3::ZERO, 1e-6));
        assert!((r - 0.75f32.sqrt()).abs() < 1e-6, "half the diagonal");
        let (c, r) = MeshData::sphere(32, 16).bounding_sphere();
        assert!(c.abs_diff_eq(Vec3::ZERO, 1e-6) && (r - 0.5).abs() < 1e-5);
        let (c, r) = MeshData::plane(2).bounding_sphere();
        assert!(c.abs_diff_eq(Vec3::ZERO, 1e-6) && (r - 0.5f32.sqrt()).abs() < 1e-6);
        assert_eq!(MeshData::new().bounding_sphere(), (Vec3::ZERO, 0.0));
    }

    #[test]
    fn sphere_vertices_are_on_the_sphere_and_shared() {
        let m = MeshData::sphere(32, 16);
        assert_eq!(m.vertices.len(), 33 * 17);
        assert_eq!(m.triangles(), 960);
        for v in &m.vertices {
            assert!((v.position().length() - 0.5).abs() < 1e-6);
            assert!(v.normal().dot(v.position() * 2.0) > 0.9999);
        }
    }
}
