//! Models: a scene from one source file (a glTF), flattened to a list of
//! parts, each a mesh drawn with a material at a place. The baker works
//! out every node's world transform, so loading a model is adding one
//! instance per part.
//!
//! One [`SectionKind::MODEL_PARTS`] section; every mesh and material the
//! parts name is listed as a dependency (D106).

use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;
use kiln_math::{Quat, Vec3};

/// One mesh placed in a model.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct ModelPart {
    /// The mesh ([`Name`] bits).
    pub mesh: u64,
    /// Its material ([`Name`] bits; 0 for the default material).
    pub material: u64,
    /// Where, in the model's space.
    pub translation: [f32; 3],
    /// Zero.
    pub pad0: f32,
    /// Its rotation, a unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Its scale per axis.
    pub scale: [f32; 3],
    /// Zero.
    pub pad1: f32,
}

const _: () = assert!(size_of::<ModelPart>() == 64);

impl ModelPart {
    /// A part from its pieces.
    #[must_use]
    pub fn new(
        mesh: Name,
        material: Name,
        translation: Vec3,
        rotation: Quat,
        scale: Vec3,
    ) -> ModelPart {
        ModelPart {
            mesh: mesh.to_bits(),
            material: material.to_bits(),
            translation: [translation.x, translation.y, translation.z],
            pad0: 0.0,
            rotation: [rotation.x, rotation.y, rotation.z, rotation.w],
            scale: [scale.x, scale.y, scale.z],
            pad1: 0.0,
        }
    }

    /// The mesh.
    #[must_use]
    pub fn mesh(&self) -> Name {
        Name::from_bits(self.mesh)
    }

    /// The material.
    #[must_use]
    pub fn material(&self) -> Name {
        Name::from_bits(self.material)
    }

    /// Where.
    #[must_use]
    pub fn translation(&self) -> Vec3 {
        let [x, y, z] = self.translation;
        Vec3::new(x, y, z)
    }

    /// Which way.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        let [x, y, z, w] = self.rotation;
        Quat { x, y, z, w }
    }

    /// How big.
    #[must_use]
    pub fn scale(&self) -> Vec3 {
        let [x, y, z] = self.scale;
        Vec3::new(x, y, z)
    }
}

/// Reads and checks a model file: finite transforms, a mesh for every
/// part.
///
/// # Errors
/// The first failing check's [`FormatError`].
pub fn read<'a>(file: &BakedFile<'a>) -> Result<&'a [ModelPart], FormatError> {
    file.expect(AssetKind::Model)?;
    let parts: &[ModelPart] = file.records(SectionKind::MODEL_PARTS)?;
    for p in parts {
        let numbers = p.translation.iter().chain(&p.rotation).chain(&p.scale);
        if p.mesh == 0 || !numbers.into_iter().all(|f| f.is_finite()) {
            return Err(FormatError::Invalid("model part"));
        }
    }
    Ok(parts)
}

/// Writes a model file. Its dependencies are every distinct mesh and
/// material the parts name, sorted.
#[must_use]
pub fn write(name: Name, baker_version: u32, key: u64, parts: &[ModelPart]) -> Vec<u8> {
    let mut deps: Vec<Name> = parts
        .iter()
        .flat_map(|p| [p.mesh(), p.material()])
        .filter(|n| !n.is_none())
        .collect();
    deps.sort_unstable();
    deps.dedup();
    let mut w = Writer::new(AssetKind::Model, name, baker_version);
    w.set_key(key)
        .records(SectionKind::MODEL_PARTS, parts)
        .dependencies(&deps);
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    #[test]
    fn round_trip() {
        let parts = [
            ModelPart::new(
                name!("m#0"),
                name!("mat"),
                Vec3::X,
                Quat::IDENTITY,
                Vec3::ONE,
            ),
            ModelPart::new(
                name!("m#1"),
                name!("mat"),
                Vec3::Y,
                Quat::IDENTITY,
                Vec3::splat(2.0),
            ),
        ];
        let bytes = write(name!("m"), 1, 0, &parts);
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let back = read(&file).unwrap();
        assert_eq!(back, &parts);
        assert_eq!(back[1].scale(), Vec3::splat(2.0));
        // Three distinct names, sorted.
        assert_eq!(file.dependencies().unwrap().len(), 3);

        let bad = [ModelPart::new(
            Name::NONE,
            Name::NONE,
            Vec3::X,
            Quat::IDENTITY,
            Vec3::ONE,
        )];
        let bytes = write(name!("m"), 1, 0, &bad);
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        assert!(read(&BakedFile::parse(buf.as_bytes()).unwrap()).is_err());
    }
}
