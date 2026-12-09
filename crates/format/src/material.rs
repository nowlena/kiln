//! Materials: how a surface looks (glTF's metallic-roughness model). One
//! [`SectionKind::MATERIAL`] record; its textures are named, and listed as
//! dependencies so they load with it (D106).

use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;

/// How a material treats alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum AlphaMode {
    /// Alpha is ignored.
    #[default]
    Opaque = 0,
    /// Texels whose alpha is under the cutoff aren't drawn (foliage,
    /// fences): the alpha-tested pipeline.
    Mask = 1,
    /// Blended over what is behind (Phase 16's transparent pass; drawn as
    /// `Mask` until then).
    Blend = 2,
}

impl AlphaMode {
    /// The mode with this number, if there is one.
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<AlphaMode> {
        match v {
            0 => Some(AlphaMode::Opaque),
            1 => Some(AlphaMode::Mask),
            2 => Some(AlphaMode::Blend),
            _ => None,
        }
    }
}

/// How texture coordinates outside 0–1 wrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum Wrap {
    /// Tile.
    #[default]
    Repeat = 0,
    /// Stretch the edge texel.
    Clamp = 1,
    /// Tile, mirrored every other time.
    Mirror = 2,
}

/// A sampler's settings packed into one number: the renderer keeps one
/// sampler per distinct value (glTF's few combinations).
///
/// Bits 0–1 wrap U, 2–3 wrap V, bit 4 magnify nearest, 5 minify nearest,
/// 6 mips nearest. 0 is "repeat, linear everything, anisotropic", the
/// usual case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SamplerKey(pub u32);

impl SamplerKey {
    /// Repeat, linear filtering.
    pub const DEFAULT: SamplerKey = SamplerKey(0);

    /// A key from its parts.
    #[must_use]
    pub const fn new(
        wrap_u: Wrap,
        wrap_v: Wrap,
        mag_nearest: bool,
        min_nearest: bool,
        mip_nearest: bool,
    ) -> SamplerKey {
        SamplerKey(
            (wrap_u as u32)
                | ((wrap_v as u32) << 2)
                | ((mag_nearest as u32) << 4)
                | ((min_nearest as u32) << 5)
                | ((mip_nearest as u32) << 6),
        )
    }

    fn wrap(bits: u32) -> Wrap {
        match bits & 3 {
            1 => Wrap::Clamp,
            2 => Wrap::Mirror,
            _ => Wrap::Repeat,
        }
    }

    /// Wrapping across U.
    #[must_use]
    pub fn wrap_u(self) -> Wrap {
        Self::wrap(self.0)
    }

    /// Wrapping across V.
    #[must_use]
    pub fn wrap_v(self) -> Wrap {
        Self::wrap(self.0 >> 2)
    }

    /// Nearest-texel magnification.
    #[must_use]
    pub fn mag_nearest(self) -> bool {
        self.0 & (1 << 4) != 0
    }

    /// Nearest-texel minification.
    #[must_use]
    pub fn min_nearest(self) -> bool {
        self.0 & (1 << 5) != 0
    }

    /// Nearest mip level.
    #[must_use]
    pub fn mip_nearest(self) -> bool {
        self.0 & (1 << 6) != 0
    }
}

/// One material, as baked. Colours are linear (glTF's factors already
/// are); textures are [`Name`] bits, 0 for none.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct MaterialInfo {
    /// Multiplies the base colour texture: linear RGBA.
    pub base_color: [f32; 4],
    /// Light the surface gives off: linear RGB.
    pub emissive: [f32; 3],
    /// For [`AlphaMode::Mask`]: alpha below this isn't drawn.
    pub alpha_cutoff: f32,
    /// Multiplies the metallic channel (B of the metallic-roughness map).
    pub metallic: f32,
    /// Multiplies the roughness channel (G).
    pub roughness: f32,
    /// Scales the normal map's X and Y.
    pub normal_scale: f32,
    /// How much the occlusion map darkens (R).
    pub occlusion_strength: f32,
    /// Colour and alpha (BC7 sRGB).
    pub base_color_texture: u64,
    /// G roughness, B metallic (BC7).
    pub metallic_roughness_texture: u64,
    /// Tangent-space normals (BC5).
    pub normal_texture: u64,
    /// Ambient occlusion, R (BC4).
    pub occlusion_texture: u64,
    /// Emissive colour (BC7 sRGB).
    pub emissive_texture: u64,
    /// An [`AlphaMode`] number.
    pub alpha_mode: u32,
    /// Bit 0: double-sided (back faces drawn).
    pub flags: u32,
    /// A [`SamplerKey`] for every texture of the material.
    pub sampler: u32,
    /// Zero.
    pub reserved: u32,
}

const _: () = assert!(size_of::<MaterialInfo>() == 104);

impl Default for MaterialInfo {
    /// White, rough, not metallic, opaque: glTF's default material.
    fn default() -> MaterialInfo {
        MaterialInfo {
            base_color: [1.0; 4],
            emissive: [0.0; 3],
            alpha_cutoff: 0.5,
            metallic: 1.0,
            roughness: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: 0,
            metallic_roughness_texture: 0,
            normal_texture: 0,
            occlusion_texture: 0,
            emissive_texture: 0,
            alpha_mode: 0,
            flags: 0,
            sampler: 0,
            reserved: 0,
        }
    }
}

impl MaterialInfo {
    /// Bit in `flags`: back faces are drawn too.
    pub const DOUBLE_SIDED: u32 = 1;

    /// Its textures in a fixed order (base colour, metallic-roughness,
    /// normal, occlusion, emissive), [`Name::NONE`] where there is none.
    #[must_use]
    pub fn textures(&self) -> [Name; 5] {
        [
            self.base_color_texture,
            self.metallic_roughness_texture,
            self.normal_texture,
            self.occlusion_texture,
            self.emissive_texture,
        ]
        .map(Name::from_bits)
    }

    /// The alpha mode (unknown numbers read as opaque; `read` refuses them).
    #[must_use]
    pub fn alpha(&self) -> AlphaMode {
        AlphaMode::from_u32(self.alpha_mode).unwrap_or_default()
    }

    /// Reads and checks a material file: a known alpha mode, finite
    /// factors.
    ///
    /// # Errors
    /// The first failing check's [`FormatError`].
    pub fn read(file: &BakedFile<'_>) -> Result<MaterialInfo, FormatError> {
        file.expect(AssetKind::Material)?;
        let m: MaterialInfo = file.record(SectionKind::MATERIAL)?;
        if AlphaMode::from_u32(m.alpha_mode).is_none() {
            return Err(FormatError::Invalid("alpha mode"));
        }
        let scalars = [
            m.alpha_cutoff,
            m.metallic,
            m.roughness,
            m.normal_scale,
            m.occlusion_strength,
        ];
        let mut factors = m.base_color.iter().chain(&m.emissive).chain(&scalars);
        if !factors.all(|f| f.is_finite()) {
            return Err(FormatError::Invalid("material factor not finite"));
        }
        Ok(m)
    }

    /// Writes it as a material file named `name`, its textures listed as
    /// dependencies.
    #[must_use]
    pub fn write(&self, name: Name, baker_version: u32, key: u64) -> Vec<u8> {
        let deps: Vec<Name> = self
            .textures()
            .into_iter()
            .filter(|t| !t.is_none())
            .collect();
        let mut w = Writer::new(AssetKind::Material, name, baker_version);
        w.set_key(key)
            .records(SectionKind::MATERIAL, &[*self])
            .dependencies(&deps);
        w.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    #[test]
    fn round_trip() {
        let m = MaterialInfo {
            base_color_texture: name!("a.png").to_bits(),
            normal_texture: name!("n.png").to_bits(),
            alpha_mode: AlphaMode::Mask as u32,
            sampler: SamplerKey::new(Wrap::Clamp, Wrap::Mirror, true, false, true).0,
            ..MaterialInfo::default()
        };
        let bytes = m.write(name!("m"), 1, 0);
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(&bytes);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let back = MaterialInfo::read(&file).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.alpha(), AlphaMode::Mask);
        assert_eq!(
            file.dependencies().unwrap(),
            &[name!("a.png").to_bits(), name!("n.png").to_bits()]
        );
        let s = SamplerKey(back.sampler);
        assert_eq!((s.wrap_u(), s.wrap_v()), (Wrap::Clamp, Wrap::Mirror));
        assert!(s.mag_nearest() && !s.min_nearest() && s.mip_nearest());
    }

    #[test]
    fn rejects_bad_values() {
        let check = |m: MaterialInfo| {
            let mut w = Writer::new(AssetKind::Material, name!("m"), 1);
            w.records(SectionKind::MATERIAL, &[m]);
            let bytes = w.finish();
            let mut buf = AlignedBytes::new();
            buf.resize(bytes.len()).copy_from_slice(&bytes);
            MaterialInfo::read(&BakedFile::parse(buf.as_bytes()).unwrap()).map(|_| ())
        };
        assert!(check(MaterialInfo::default()).is_ok());
        assert!(
            check(MaterialInfo {
                alpha_mode: 7,
                ..MaterialInfo::default()
            })
            .is_err()
        );
        assert!(
            check(MaterialInfo {
                roughness: f32::NAN,
                ..MaterialInfo::default()
            })
            .is_err()
        );
    }
}
