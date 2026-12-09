//! Meshes (D76): 24-byte vertices and `u32` indices, as the renderer's
//! `MeshData` holds them, plus a [`MeshInfo`].
//!
//! Sections: [`SectionKind::MESH_INFO`], [`SectionKind::VERTICES`] and
//! [`SectionKind::INDICES`]. The baker has already put the triangles in
//! the GPU's vertex-cache order (meshoptimizer, D104).

use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;
use kiln_math::{Vec2, Vec3};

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

/// A mesh's counts, bounds and default material.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct MeshInfo {
    /// Vertices in [`SectionKind::VERTICES`].
    pub vertex_count: u32,
    /// Indices in [`SectionKind::INDICES`]; a multiple of 3.
    pub index_count: u32,
    /// The material the source gave it ([`Name`] bits; 0 for none).
    pub material: u64,
    /// The bounding sphere's centre, in the mesh's own space.
    pub center: [f32; 3],
    /// The bounding sphere's radius.
    pub radius: f32,
    /// Zero.
    pub reserved: [u32; 4],
}

const _: () = assert!(size_of::<MeshInfo>() == 48);

/// A mesh file, checked, pointing into the file's buffer.
#[derive(Clone, Copy, Debug)]
pub struct Mesh<'a> {
    /// Counts, bounds, material.
    pub info: MeshInfo,
    /// The corners.
    pub vertices: &'a [Vertex],
    /// Three per triangle, each below `vertices.len()`.
    pub indices: &'a [u32],
}

impl<'a> Mesh<'a> {
    /// Reads and checks a mesh: the counts match the sections, and every
    /// index names a vertex (one pass over the indices: ~0.1 ms per
    /// million; a bad index would read past the GPU's vertex buffer).
    ///
    /// # Errors
    /// The first failing check's [`FormatError`].
    pub fn read(file: &BakedFile<'a>) -> Result<Mesh<'a>, FormatError> {
        file.expect(AssetKind::Mesh)?;
        let info: MeshInfo = file.record(SectionKind::MESH_INFO)?;
        let vertices: &[Vertex] = file.records(SectionKind::VERTICES)?;
        let indices: &[u32] = file.records(SectionKind::INDICES)?;
        if vertices.len() != info.vertex_count as usize
            || indices.len() != info.index_count as usize
            || !indices.len().is_multiple_of(3)
        {
            return Err(FormatError::Invalid("mesh counts"));
        }
        // `max` over the slice vectorizes; a branch per index wouldn't.
        let top = indices.iter().copied().max().unwrap_or(0);
        if !indices.is_empty() && top as usize >= vertices.len() {
            return Err(FormatError::Invalid("index past the vertices"));
        }
        if info.radius.is_nan() || info.radius < 0.0 || !info.center.iter().all(|c| c.is_finite()) {
            return Err(FormatError::Invalid("mesh bounds"));
        }
        Ok(Mesh {
            info,
            vertices,
            indices,
        })
    }

    /// The material the source gave it, or [`Name::NONE`].
    #[must_use]
    pub fn material(&self) -> Name {
        Name::from_bits(self.info.material)
    }
}

/// Writes a mesh file. The bounding sphere is worked out here.
///
/// # Panics
/// With 2^32 vertices or indices or more.
#[must_use]
pub fn write(
    name: Name,
    baker_version: u32,
    key: u64,
    vertices: &[Vertex],
    indices: &[u32],
    material: Name,
) -> Vec<u8> {
    let (center, radius) = bounding_sphere(vertices);
    let info = MeshInfo {
        vertex_count: u32::try_from(vertices.len()).expect("under 2^32 vertices"),
        index_count: u32::try_from(indices.len()).expect("under 2^32 indices"),
        material: material.to_bits(),
        center: [center.x, center.y, center.z],
        radius,
        reserved: [0; 4],
    };
    let mut w = Writer::new(AssetKind::Mesh, name, baker_version);
    w.set_key(key)
        .records(SectionKind::MESH_INFO, &[info])
        .records(SectionKind::VERTICES, vertices)
        .records(SectionKind::INDICES, indices);
    if !material.is_none() {
        w.dependencies(&[material]);
    }
    w.finish()
}

/// The sphere around the box that holds every vertex: centre, radius.
/// The renderer culls instances by it (D74). `(0, 0)` for no vertices.
#[must_use]
pub fn bounding_sphere(vertices: &[Vertex]) -> (Vec3, f32) {
    let Some(first) = vertices.first() else {
        return (Vec3::ZERO, 0.0);
    };
    let (mut min, mut max) = (first.position(), first.position());
    for v in vertices {
        min = min.min(v.position());
        max = max.max(v.position());
    }
    let center = (min + max) * 0.5;
    let mut r2 = 0.0f32;
    for v in vertices {
        r2 = r2.max((v.position() - center).length_squared());
    }
    (center, r2.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    fn tri() -> Vec<Vertex> {
        vec![
            Vertex::new(Vec3::ZERO, Vec3::Y, Vec2::ZERO),
            Vertex::new(Vec3::Z, Vec3::Y, Vec2::Y),
            Vertex::new(Vec3::X, Vec3::Y, Vec2::X),
        ]
    }

    fn read(bytes: &[u8]) -> Result<(), FormatError> {
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(bytes);
        let file = BakedFile::parse(buf.as_bytes())?;
        Mesh::read(&file).map(|_| ())
    }

    #[test]
    fn round_trip() {
        let v = tri();
        let bytes = write(name!("m"), 1, 0, &v, &[0, 1, 2], name!("mat"));
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let m = Mesh::read(&file).unwrap();
        assert_eq!(m.vertices, &v[..]);
        assert_eq!(m.indices, &[0, 1, 2]);
        assert_eq!(m.material(), name!("mat"));
        assert_eq!(file.dependencies().unwrap(), &[name!("mat").to_bits()]);
        assert!(m.info.radius > 0.7 && m.info.radius < 0.71);
    }

    #[test]
    fn rejects_bad_indices() {
        let v = tri();
        assert!(read(&write(name!("m"), 1, 0, &v, &[0, 1, 3], Name::NONE)).is_err());
        assert!(read(&write(name!("m"), 1, 0, &v, &[0, 1], Name::NONE)).is_err());
        assert!(read(&write(name!("m"), 1, 0, &[], &[], Name::NONE)).is_ok());
    }

    #[test]
    fn normals_survive_encoding() {
        let mut rng = kiln_math::Rng::new(5);
        for _ in 0..10_000 {
            let n = Vec3::new(
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
            );
            if n.length_squared() < 1e-6 {
                continue;
            }
            let back = Vertex::new(Vec3::ZERO, n, Vec2::ZERO).normal();
            assert!(back.dot(n.normalize()) > 0.99999, "{n:?} -> {back:?}");
        }
    }
}
