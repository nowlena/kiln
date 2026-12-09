//! Mesh data on the CPU: [`Vertex`], [`MeshData`] and the built-in shapes.

use kiln_math::{Vec2, Vec3, sin_cos};

/// A handle to a mesh in a [`MeshRenderer`](crate::MeshRenderer). The type
/// itself is only a label for [`MeshHandle`].
#[derive(Debug)]
pub struct Mesh {
    _private: (),
}

/// Refers to a mesh a [`MeshRenderer`](crate::MeshRenderer) holds (D79).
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
/// between them. Hand it to
/// [`MeshRenderer::add_mesh`](crate::MeshRenderer::add_mesh); after that
/// the GPU has its own copy and this one can be dropped or reused.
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

#[cfg(test)]
mod tests {
    use super::*;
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
