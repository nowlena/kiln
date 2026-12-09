//! [`Material`]: how a surface looks; the [`Materials`] store the game
//! keeps (D103).

use crate::textures::TextureHandle;
use kiln_core::Pool;
pub use kiln_format::material::{AlphaMode, SamplerKey, Wrap};
use kiln_math::LinearRgba;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A material in a [`Materials`] store. The type itself is only a label
/// for [`MaterialHandle`].
#[derive(Debug)]
pub struct MaterialTag {
    _private: (),
}

/// Refers to a material in a [`Materials`] store.
pub type MaterialHandle = kiln_core::Handle<MaterialTag>;

/// How a surface looks: glTF's metallic-roughness model.
///
/// A mesh is drawn with its material ([`Meshes::set_material`]); each
/// instance's tint multiplies the base colour. Textures are optional; a
/// texture still loading draws as grey, a failed one as a magenta checker
/// (D106).
///
/// Lighting today is one sun and ambient light (Phase 10); `metallic` and
/// `roughness` are kept for Phase 16's lighting, which uses them.
///
/// [`Meshes::set_material`]: crate::Meshes::set_material
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// Multiplies the base colour texture.
    pub base_color: LinearRgba,
    /// Light the surface gives off whether lit or not (HDR: may exceed 1).
    pub emissive: LinearRgba,
    /// 0 for a dielectric, 1 for a metal (Phase 16).
    pub metallic: f32,
    /// 0 mirror-smooth to 1 fully rough (Phase 16).
    pub roughness: f32,
    /// Scales the normal map's tilt.
    pub normal_scale: f32,
    /// How much the occlusion texture darkens ambient light.
    pub occlusion_strength: f32,
    /// Opaque, alpha-tested ([`AlphaMode::Mask`]) or blended (drawn as
    /// `Mask` until Phase 16's transparent pass).
    pub alpha: AlphaMode,
    /// For [`AlphaMode::Mask`]: alpha below this isn't drawn.
    pub alpha_cutoff: f32,
    /// Draw the back faces too (leaves, cloth).
    pub double_sided: bool,
    /// How its textures are sampled.
    pub sampler: SamplerKey,
    /// Colour and alpha (sRGB).
    pub base_color_texture: Option<TextureHandle>,
    /// G roughness, B metallic.
    pub metallic_roughness_texture: Option<TextureHandle>,
    /// A tangent-space normal map (X and Y).
    pub normal_texture: Option<TextureHandle>,
    /// Ambient occlusion in R.
    pub occlusion_texture: Option<TextureHandle>,
    /// Emissive colour (sRGB).
    pub emissive_texture: Option<TextureHandle>,
}

impl Default for Material {
    /// White, untextured, opaque: an instance's tint alone decides its
    /// colour, as before materials existed.
    fn default() -> Material {
        Material {
            base_color: LinearRgba::WHITE,
            emissive: LinearRgba::BLACK,
            metallic: 0.0,
            roughness: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            alpha: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            sampler: SamplerKey::DEFAULT,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
        }
    }
}

impl Material {
    /// A plain colour.
    #[must_use]
    pub fn color(base_color: LinearRgba) -> Material {
        Material {
            base_color,
            ..Material::default()
        }
    }

    /// Which of the four pipelines draws it: bit 0 alpha-tested, bit 1
    /// double-sided.
    pub(crate) fn class(&self) -> usize {
        usize::from(self.alpha != AlphaMode::Opaque) | (usize::from(self.double_sided) << 1)
    }
}

/// The game's materials, in plain memory: hands out the
/// [`MaterialHandle`]s meshes name. Like [`Meshes`](crate::Meshes), it
/// lives through a lost GPU; a renderer copies it to the GPU whenever it
/// changed.
#[derive(Debug)]
pub struct Materials {
    id: u64,
    pool: Pool<Material>,
    changes: u64,
}

impl Default for Materials {
    fn default() -> Materials {
        Materials::new()
    }
}

impl Clone for Materials {
    /// A copy is a new store: renderers send it whole.
    fn clone(&self) -> Materials {
        Materials {
            id: next_id(),
            pool: self.pool.clone(),
            changes: self.changes,
        }
    }
}

fn next_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Relaxed)
}

impl Materials {
    /// An empty store.
    #[must_use]
    pub fn new() -> Materials {
        Materials {
            id: next_id(),
            pool: Pool::new(),
            changes: 0,
        }
    }

    /// Adds a material.
    pub fn add(&mut self, material: Material) -> MaterialHandle {
        self.changes += 1;
        self.pool.insert(material).cast()
    }

    /// Changes a material (every mesh using it changes look). `false` if
    /// the handle is stale.
    pub fn set(&mut self, handle: MaterialHandle, material: Material) -> bool {
        let Some(m) = self.pool.get_mut(handle.cast()) else {
            return false;
        };
        *m = material;
        self.changes += 1;
        true
    }

    /// Removes a material; meshes that used it draw with the default.
    pub fn remove(&mut self, handle: MaterialHandle) -> Option<Material> {
        let m = self.pool.remove(handle.cast())?;
        self.changes += 1;
        Some(m)
    }

    /// The material, or `None` if the handle is stale.
    #[must_use]
    pub fn get(&self, handle: MaterialHandle) -> Option<&Material> {
        self.pool.get(handle.cast())
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pool.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pool.is_empty()
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    /// Slot `slot`'s material, if live.
    pub(crate) fn at(&self, slot: u32) -> Option<&Material> {
        self.pool.handle_at(slot).and_then(|h| self.pool.get(h))
    }

    /// Slots in use or free.
    pub(crate) fn slots(&self) -> u32 {
        u32::try_from(self.pool.slots()).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_counts_changes_and_refuses_stale_handles() {
        let mut m = Materials::new();
        let a = m.add(Material::color(LinearRgba::rgb(1.0, 0.0, 0.0)));
        assert_eq!(m.changes(), 1);
        assert!(m.set(a, Material::default()));
        assert_eq!(m.get(a), Some(&Material::default()));
        assert!(m.remove(a).is_some());
        assert!(!m.set(a, Material::default()));
        assert_eq!(m.changes(), 3);
        assert_eq!(m.at(a.index()), None);
        let b = m.add(Material::default());
        assert_eq!(m.at(b.index()), Some(&Material::default()));
        assert_ne!(m.clone().id(), m.id());
        assert_eq!(Material::default().class(), 0);
        let leaf = Material {
            alpha: AlphaMode::Mask,
            double_sided: true,
            ..Material::default()
        };
        assert_eq!(leaf.class(), 3);
    }
}
