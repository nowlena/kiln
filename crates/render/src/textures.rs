//! [`Textures`]: every texture the scene samples, in one bindless array
//! (D103); [`TextureLoader`] and [`PendingTexture`]: how a texture gets
//! there from another thread (D102).

use crate::frame::FrameEncoder;
use crate::{Gpu, RenderError};
use kiln_alloc::Scope;
use kiln_format::material::{SamplerKey, Wrap};
use kiln_format::texture::{MipInfo, TexelFormat};
use kiln_trace::zone;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A texture in [`Textures`]. The type itself is only a label for
/// [`TextureHandle`].
#[derive(Debug)]
pub struct Texture {
    _private: (),
}

/// Refers to a texture. The asset store hands these out (D106); the
/// handle's index is the texture's place in the bindless array.
pub type TextureHandle = kiln_core::Handle<Texture>;

/// The bindless array's built-in slots, before the game's textures.
/// White: for "no texture" (factors alone decide).
pub(crate) const SLOT_WHITE: u32 = 0;
/// Grey: still loading (D106). Also a flat normal map (0.5, 0.5).
pub(crate) const SLOT_LOADING: u32 = 1;
/// A magenta and black checker: failed to load (D106).
pub(crate) const SLOT_ERROR: u32 = 2;
const BUILTIN: u32 = 3;

/// The array starts with room for this many views and grows ×4 (D103).
const START_CAPACITY: u32 = 256;

/// Every sampler a material can ask for: 3 × 3 wraps × 8 filter choices.
pub(crate) const SAMPLER_COUNT: u32 = 72;

/// The array index of a sampler key's sampler.
pub(crate) fn sampler_slot(key: SamplerKey) -> u32 {
    let wrap = |w: Wrap| w as u32;
    let filters = (key.0 >> 4) & 7;
    (wrap(key.wrap_u()) * 3 + wrap(key.wrap_v())) * 8 + filters
}

/// One texture's state, by handle index.
enum Slot {
    Empty,
    Loading,
    Failed {
        generation: u32,
    },
    Ready {
        generation: u32,
        view: wgpu::TextureView,
        bytes: u64,
    },
}

/// The scene's textures on the GPU: the bindless array the mesh shader
/// samples (D103), with built-in white, "loading" grey and "error"
/// checker textures, and every sampler a material can name.
///
/// A GPU object: make it in `setup_gpu`, again after a lost GPU (the
/// asset store does this, and reloads each texture from disk, D106).
/// Handles come from whoever allocates them (the asset store); this
/// store only keeps each one's state: loading, ready or failed. A handle
/// it doesn't know, or a stale one, draws as "loading".
///
/// The array has room for 256 views to start and grows ×4; unused slots
/// hold the grey placeholder (DX12 is slow at partially bound arrays,
/// D103). Its bind group is rebuilt at most once a frame, in
/// [`update`](Textures::update), when something changed (60 ns a view).
pub struct Textures {
    id: u64,
    bindless: bool,
    slots: Vec<Slot>,
    builtin: [wgpu::TextureView; BUILTIN as usize],
    samplers: Vec<wgpu::Sampler>,
    capacity: u32,
    /// The GPU's limit on the array's length.
    max_capacity: u32,
    layout: Option<wgpu::BindGroupLayout>,
    group: Option<wgpu::BindGroup>,
    dirty: bool,
    /// Moves whenever any texture's array index changes (it arrived,
    /// failed, left): materials must be sent again.
    changes: u64,
    /// Moves when the layout is replaced (the array grew).
    layout_version: u64,
    gpu_bytes: u64,
    ready: usize,
}

impl std::fmt::Debug for Textures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Textures")
            .field("bindless", &self.bindless)
            .field("ready", &self.ready)
            .field("capacity", &self.capacity)
            .field("gpu_bytes", &self.gpu_bytes)
            .finish_non_exhaustive()
    }
}

fn next_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Relaxed)
}

impl Textures {
    /// The store for `gpu`, holding only the built-in textures.
    #[must_use]
    pub fn new(gpu: &Gpu) -> Textures {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let small = |label, w: u32, pixel: &dyn Fn(u32, u32) -> [u8; 4]| {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: w,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let mut data = Vec::with_capacity((w * w * 4) as usize);
            for y in 0..w {
                for x in 0..w {
                    data.extend_from_slice(&pixel(x, y));
                }
            }
            gpu.queue.write_texture(
                texture.as_image_copy(),
                &data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: w,
                    height: w,
                    depth_or_array_layers: 1,
                },
            );
            texture.create_view(&wgpu::TextureViewDescriptor::default())
        };
        let builtin = [
            small("texture white", 4, &|_, _| [255; 4]),
            small("texture loading", 4, &|_, _| [128, 128, 128, 255]),
            small("texture error", 16, &|x, y| {
                if (x / 4 + y / 4) % 2 == 0 {
                    [255, 0, 255, 255]
                } else {
                    [0, 0, 0, 255]
                }
            }),
        ];
        let samplers = (0..SAMPLER_COUNT)
            .map(|i| {
                let wrap = |w: u32| match w {
                    1 => wgpu::AddressMode::ClampToEdge,
                    2 => wgpu::AddressMode::MirrorRepeat,
                    _ => wgpu::AddressMode::Repeat,
                };
                let filter = |nearest: bool| {
                    if nearest {
                        wgpu::FilterMode::Nearest
                    } else {
                        wgpu::FilterMode::Linear
                    }
                };
                let mip = |nearest: bool| {
                    if nearest {
                        wgpu::MipmapFilterMode::Nearest
                    } else {
                        wgpu::MipmapFilterMode::Linear
                    }
                };
                let filters = i % 8;
                let (mag, min, mipf) = (filters & 1 != 0, filters & 2 != 0, filters & 4 != 0);
                gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("material sampler"),
                    address_mode_u: wrap(i / 8 / 3),
                    address_mode_v: wrap(i / 8 % 3),
                    mag_filter: filter(mag),
                    min_filter: filter(min),
                    mipmap_filter: mip(mipf),
                    // Anisotropy needs every filter linear (D103).
                    anisotropy_clamp: if filters == 0 { 16 } else { 1 },
                    ..Default::default()
                })
            })
            .collect();
        let mut t = Textures {
            id: next_id(),
            bindless: gpu.bindless,
            slots: Vec::new(),
            builtin,
            samplers,
            capacity: START_CAPACITY,
            max_capacity: gpu.max_textures.max(START_CAPACITY),
            layout: None,
            group: None,
            dirty: true,
            changes: 1,
            layout_version: 1,
            gpu_bytes: 0,
            ready: 0,
        };
        if t.bindless {
            t.layout = Some(t.make_layout(gpu));
        }
        t
    }

    fn make_layout(&self, gpu: &Gpu) -> wgpu::BindGroupLayout {
        gpu.device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("textures"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: NonZeroU32::new(self.capacity),
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: NonZeroU32::new(SAMPLER_COUNT),
                    },
                ],
            })
    }

    fn slot_mut(&mut self, handle: TextureHandle) -> &mut Slot {
        let i = handle.index() as usize;
        if i >= self.slots.len() {
            self.slots.resize_with(i + 1, || Slot::Empty);
        }
        &mut self.slots[i]
    }

    fn set(&mut self, handle: TextureHandle, slot: Slot) {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let old = std::mem::replace(self.slot_mut(handle), slot);
        if let Slot::Ready { bytes, .. } = old {
            self.gpu_bytes -= bytes;
            self.ready -= 1;
        }
        if let Slot::Ready { bytes, .. } = self.slots[handle.index() as usize] {
            self.gpu_bytes += bytes;
            self.ready += 1;
        }
        // Grow before the index passes the array's end (a texture past
        // the GPU's limit draws as "loading").
        while BUILTIN + handle.index() >= self.capacity && self.capacity < self.max_capacity {
            self.capacity = (self.capacity * 4).min(self.max_capacity);
            self.layout = None;
            self.layout_version += 1;
        }
        self.changes += 1;
        self.dirty = true;
    }

    /// Marks a texture as loading: it draws as grey until it arrives.
    /// Whatever it held before is dropped.
    pub fn set_loading(&mut self, handle: TextureHandle) {
        self.set(handle, Slot::Loading);
    }

    /// Marks a texture as failed: it draws as the error checker (D106).
    pub fn set_failed(&mut self, handle: TextureHandle) {
        self.set(
            handle,
            Slot::Failed {
                generation: handle.generation(),
            },
        );
    }

    /// Forgets a texture, freeing its GPU memory once the GPU is done
    /// with it.
    pub fn remove(&mut self, handle: TextureHandle) {
        if (handle.index() as usize) < self.slots.len() {
            self.set(handle, Slot::Empty);
        }
    }

    /// Records the copies that put `pending`'s texels into its texture,
    /// into the frame's upload encoder (D102), and makes it the texture
    /// `handle` draws with from this frame on (a texture being replaced
    /// by a hot reload swaps here, at a frame boundary). Returns the bytes
    /// copied, for the per-frame budget.
    ///
    /// A texture made for an earlier GPU (before a loss) is dropped and
    /// `None` returned: nothing changes.
    pub fn upload(
        &mut self,
        frame: &mut FrameEncoder<'_>,
        handle: TextureHandle,
        pending: PendingTexture,
    ) -> Option<u64> {
        zone!("render::textures::upload");
        let PendingTexture {
            texture,
            staging,
            format,
            mips,
            bytes,
            gpu: made_for,
        } = pending;
        let (gpu, encoder, _) = frame.uploads();
        if made_for != gpu.id {
            return None;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let side = format.block_side();
        for (level, m) in mips.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation, reason = "at most 14 levels")]
            let mip_level = level as u32;
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: m.offset,
                        bytes_per_row: Some(m.bytes_per_row),
                        rows_per_image: Some(m.rows),
                    },
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                // Whole blocks: a 2 × 2 level is still one 4 × 4 block.
                wgpu::Extent3d {
                    width: m.width.next_multiple_of(side),
                    height: m.height.next_multiple_of(side),
                    depth_or_array_layers: 1,
                },
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.set(
            handle,
            Slot::Ready {
                generation: handle.generation(),
                view,
                bytes,
            },
        );
        // The staging buffer and texture stay alive inside wgpu until the
        // copies have run.
        Some(bytes)
    }

    /// Rebuilds the bind group if anything changed since the last call:
    /// at most once a frame. Call it after the frame's uploads, before
    /// any renderer's `prepare` (the asset store does).
    pub fn update(&mut self, gpu: &Gpu) {
        if !self.bindless || !self.dirty {
            return;
        }
        zone!("render::textures::bind_group");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        if self.layout.is_none() {
            self.layout = Some(self.make_layout(gpu));
        }
        let loading = &self.builtin[SLOT_LOADING as usize];
        let mut views: Vec<&wgpu::TextureView> = Vec::with_capacity(self.capacity as usize);
        views.extend(self.builtin.iter());
        views.extend(self.slots.iter().map(|s| match s {
            Slot::Ready { view, .. } => view,
            Slot::Failed { .. } => &self.builtin[SLOT_ERROR as usize],
            _ => loading,
        }));
        views.resize(self.capacity as usize, loading);
        let samplers: Vec<&wgpu::Sampler> = self.samplers.iter().collect();
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("textures"),
            layout: self.layout.as_ref().expect("made above"),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureViewArray(&views),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::SamplerArray(&samplers),
                },
            ],
        });
        self.group = Some(group);
        self.dirty = false;
    }

    /// The array index a material should use for `handle`: white for no
    /// texture, grey while loading (or for a handle this store doesn't
    /// know), the checker if it failed.
    #[must_use]
    pub(crate) fn resolve(&self, handle: Option<TextureHandle>) -> u32 {
        let Some(h) = handle else { return SLOT_WHITE };
        match self.slots.get(h.index() as usize) {
            Some(Slot::Ready { generation, .. })
                if *generation == h.generation() && BUILTIN + h.index() < self.capacity =>
            {
                BUILTIN + h.index()
            }
            Some(Slot::Failed { generation }) if *generation == h.generation() => SLOT_ERROR,
            _ => SLOT_LOADING,
        }
    }

    /// Whether the texture is on the GPU and drawing.
    #[must_use]
    pub fn is_ready(&self, handle: TextureHandle) -> bool {
        self.resolve(Some(handle)) == BUILTIN + handle.index()
    }

    /// Whether this GPU samples textures through a bindless array. Without
    /// one (OpenGL), meshes draw with their materials' colours only.
    #[must_use]
    pub fn is_bindless(&self) -> bool {
        self.bindless
    }

    /// GPU memory the loaded textures take, in bytes (D106).
    #[must_use]
    pub fn gpu_bytes(&self) -> u64 {
        self.gpu_bytes
    }

    /// How many textures are on the GPU.
    #[must_use]
    pub fn ready(&self) -> usize {
        self.ready
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    pub(crate) fn layout_version(&self) -> u64 {
        self.layout_version
    }

    /// The layout and bind group; `None` without binding arrays.
    pub(crate) fn binding(&self) -> Option<(&wgpu::BindGroupLayout, Option<&wgpu::BindGroup>)> {
        self.layout.as_ref().map(|l| (l, self.group.as_ref()))
    }
}

/// Makes textures on another thread (the asset loader's, D102): holds a
/// handle to the GPU device, nothing else. Cheap to clone; give the
/// loader a new one after a lost GPU.
#[derive(Clone, Debug)]
pub struct TextureLoader {
    device: wgpu::Device,
    gpu: u64,
    bc: bool,
}

impl Gpu {
    /// A [`TextureLoader`] for this GPU, to hand to a loading thread.
    #[must_use]
    pub fn texture_loader(&self) -> TextureLoader {
        TextureLoader {
            device: self.device.clone(),
            gpu: self.id,
            bc: self.bc,
        }
    }
}

/// A texture made and filled off the main thread, waiting for the main
/// thread to record its copies ([`Textures::upload`]). Its staging buffer
/// is filled already: the main thread's cost is a few copy commands
/// (D102).
pub struct PendingTexture {
    texture: wgpu::Texture,
    staging: wgpu::Buffer,
    format: TexelFormat,
    mips: Vec<MipInfo>,
    bytes: u64,
    gpu: u64,
}

impl std::fmt::Debug for PendingTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingTexture")
            .field("format", &self.format)
            .field("mips", &self.mips.len())
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl PendingTexture {
    /// Bytes the copies move (the budget counts these).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

fn wgpu_format(f: TexelFormat) -> wgpu::TextureFormat {
    match f {
        TexelFormat::Bc7Srgb => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
        TexelFormat::Bc7 => wgpu::TextureFormat::Bc7RgbaUnorm,
        TexelFormat::Bc5 => wgpu::TextureFormat::Bc5RgUnorm,
        TexelFormat::Bc4 => wgpu::TextureFormat::Bc4RUnorm,
        TexelFormat::Rgba8Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        TexelFormat::Rgba8 => wgpu::TextureFormat::Rgba8Unorm,
    }
}

impl TextureLoader {
    /// Makes the GPU texture for a baked texture and a staging buffer
    /// holding its texels, mapped at creation and filled here (no wgpu
    /// lock taken, D102). `label` names it in GPU debuggers.
    ///
    /// # Errors
    /// [`RenderError::Device`] if the GPU can't sample the format (no BC
    /// support).
    pub fn prepare(
        &self,
        label: &str,
        tex: &kiln_format::texture::Texture<'_>,
    ) -> Result<PendingTexture, RenderError> {
        zone!("render::textures::prepare");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        if tex.format.block_side() == 4 && !self.bc {
            return Err(RenderError::Device(
                "this GPU can't sample BC-compressed textures".into(),
            ));
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: tex.info.width,
                height: tex.info.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: tex.info.mip_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_format(tex.format),
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let size = (tex.texels.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("texture staging"),
            size,
            // MAP_WRITE: the bytes go straight into memory the GPU copies
            // from. Without it wgpu maps a hidden staging buffer and, at
            // unmap, queues a second copy that takes the queue's lock and
            // runs in the main thread's next submit (measured: 0.7–1.8 ms
            // submits and 2.5 ms frames while loading, D107).
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        {
            let mut mapped = staging
                .get_mapped_range_mut(..)
                .map_err(|e| RenderError::Device(e.to_string()))?;
            mapped.slice(..tex.texels.len()).copy_from_slice(tex.texels);
        }
        staging.unmap();
        Ok(PendingTexture {
            texture,
            staging,
            format: tex.format,
            mips: tex.mips.to_vec(),
            bytes: tex.texels.len() as u64,
            gpu: self.gpu,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampler_slots_are_dense_and_distinct() {
        let mut seen = vec![false; SAMPLER_COUNT as usize];
        for wu in [Wrap::Repeat, Wrap::Clamp, Wrap::Mirror] {
            for wv in [Wrap::Repeat, Wrap::Clamp, Wrap::Mirror] {
                for f in 0..8u32 {
                    let key = SamplerKey::new(wu, wv, f & 1 != 0, f & 2 != 0, f & 4 != 0);
                    let s = sampler_slot(key) as usize;
                    assert!(!seen[s]);
                    seen[s] = true;
                }
            }
        }
        assert!(seen.iter().all(|&s| s));
        assert_eq!(sampler_slot(SamplerKey::DEFAULT), 0);
    }
}
