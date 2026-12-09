//! [`MeshRenderer`]: meshes on the GPU, instances culled by a compute pass
//! and drawn with indirect draws (D74–D77, D81, D83–D85, D90).

use crate::frame::{FrameEncoder, Pass};
use crate::instances::{Instance, Instances};
use crate::material::{AlphaMode, Material, Materials};
use crate::mesh::{MeshData, Meshes, Vertex};
use crate::ranges::Ranges;
use crate::shader::{self, ShaderFile, shader_file};
use crate::textures::{SLOT_LOADING, Textures, sampler_slot};
use crate::{DepthUse, Gpu, TargetFormat};
use kiln_alloc::Scope;
use kiln_math::{Frustum, LinearRgba, Mat4, Vec3};
use kiln_trace::{counter, zone};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// A mesh's place in the shared buffers, and its bounds.
#[derive(Clone, Copy, Debug, Default)]
struct MeshEntry {
    vertex_start: u32,
    vertex_count: u32,
    index_start: u32,
    /// As allocated: for `u16` indices rounded up to an even number, so
    /// uploads are whole multiples of 4 bytes.
    index_room: u32,
    index_count: u32,
    /// Its indices are `u32`: it has more than 65,535 vertices (D76).
    wide: bool,
    center: Vec3,
    radius: f32,
    /// The live mesh's handle generation; 0 for an empty slot (D79).
    generation: u32,
}

/// `Batch` in cull.wgsl: one per mesh slot.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BatchRaw {
    center: [f32; 3],
    radius: f32,
    first: u32,
    args: u32,
    /// The live mesh's: an instance added with an older handle to this
    /// slot isn't drawn (D79).
    generation: u32,
    /// Its material's index in the materials buffer (0: the default).
    material: u32,
}

/// A mesh slot nothing is drawn for (no generation is 0).
const NO_BATCH: BatchRaw = BatchRaw {
    center: [0.0; 3],
    radius: -1.0,
    first: 0,
    args: 0,
    generation: 0,
    material: 0,
};

/// `Material` in mesh.wgsl: 80 bytes.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MaterialRaw {
    base_color: [f32; 4],
    emissive: [f32; 3],
    alpha_cutoff: f32,
    normal_scale: f32,
    occlusion_strength: f32,
    sampler_index: u32,
    flags: u32,
    /// Bindless array indices: base colour, metallic-roughness, normal,
    /// occlusion.
    textures: [u32; 4],
    emissive_texture: u32,
    metallic: f32,
    roughness: f32,
    pad: u32,
}

const _: () = assert!(size_of::<MaterialRaw>() == 80);

impl MaterialRaw {
    fn new(m: &Material, t: &Textures) -> MaterialRaw {
        let c = |c: kiln_math::LinearRgba| [c.r, c.g, c.b, c.a];
        let e = m.emissive;
        MaterialRaw {
            base_color: c(m.base_color),
            emissive: [e.r, e.g, e.b],
            alpha_cutoff: if m.alpha == AlphaMode::Opaque {
                0.0
            } else {
                m.alpha_cutoff
            },
            // The flat placeholder is 128/255, a hair off 0.5: with no
            // normal map, no tilt at all.
            normal_scale: if m.normal_texture.is_some() {
                m.normal_scale
            } else {
                0.0
            },
            occlusion_strength: m.occlusion_strength,
            sampler_index: sampler_slot(m.sampler),
            flags: u32::from(m.double_sided),
            textures: [
                t.resolve(m.base_color_texture),
                t.resolve(m.metallic_roughness_texture),
                // No normal map: the grey placeholder is a flat one.
                m.normal_texture
                    .map_or(SLOT_LOADING, |h| t.resolve(Some(h))),
                t.resolve(m.occlusion_texture),
            ],
            emissive_texture: t.resolve(m.emissive_texture),
            metallic: m.metallic,
            roughness: m.roughness,
            pad: 0,
        }
    }
}

/// The four draw pipelines, by `Material::class`: opaque, alpha-tested,
/// and each two-sided.
const CLASSES: usize = 4;

/// `wgpu::util::DrawIndexedIndirectArgs`, as plain data.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct DrawArgs {
    index_count: u32,
    instance_count: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
}

const ARGS_SIZE: u64 = size_of::<DrawArgs>() as u64;
const _: () = assert!(ARGS_SIZE == 20);

/// `Cull` in cull.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CullRaw {
    planes: [[f32; 4]; 5],
    count: u32,
    /// How far between the previous tick and the latest (D112).
    alpha: f32,
    pad: [u32; 2],
}

/// `View` in mesh.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ViewRaw {
    view_proj: [f32; 16],
    to_sun: [f32; 4],
    sun: [f32; 4],
    ambient: [f32; 4],
}

/// The scene's light: one sun and the light that reaches everywhere.
/// Phase 16 brings more lights and shadows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    /// The way the sunlight travels (any length but zero): `-Vec3::Y` is
    /// straight down.
    pub direction: Vec3,
    /// The sun's colour and strength. Values above 1 are fine: the scene
    /// is HDR.
    pub sun: LinearRgba,
    /// Light on every surface whichever way it faces, so shadowed sides
    /// aren't black.
    pub ambient: LinearRgba,
}

impl Default for Light {
    /// A white sun from above and a little to one side, with soft blue-grey
    /// ambient light.
    fn default() -> Light {
        Light {
            direction: Vec3::new(-0.45, -1.0, -0.3),
            sun: LinearRgba::rgb(1.0, 0.98, 0.94),
            ambient: LinearRgba::rgb(0.16, 0.18, 0.22),
        }
    }
}

/// What a [`MeshRenderer`] drew, read back from the GPU (D74: the GPU
/// decides what is visible, so only it knows).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MeshStats {
    /// Instances in the store that frame.
    pub instances: u32,
    /// Instances the cull pass kept.
    pub visible: u32,
    /// Triangles drawn.
    pub triangles: u64,
    /// Indirect draws: one per mesh that has instances.
    pub batches: u32,
}

/// A GPU buffer that is replaced by a bigger one when it must grow.
struct Buf {
    label: &'static str,
    usage: wgpu::BufferUsages,
    buffer: wgpu::Buffer,
    capacity: u64,
}

impl Buf {
    fn new(gpu: &Gpu, label: &'static str, usage: wgpu::BufferUsages, capacity: u64) -> Buf {
        // Growing copies the old contents across; a buffer that is mapped
        // for reading may only be copied *into*.
        let usage = if usage.contains(wgpu::BufferUsages::MAP_READ) {
            usage | wgpu::BufferUsages::COPY_DST
        } else {
            usage | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC
        };
        let capacity = capacity.max(64).next_multiple_of(4);
        Buf {
            label,
            usage,
            buffer: Buf::make(gpu, label, usage, capacity),
            capacity,
        }
    }

    fn make(gpu: &Gpu, label: &str, usage: wgpu::BufferUsages, size: u64) -> wgpu::Buffer {
        gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage,
            mapped_at_creation: false,
        })
    }

    /// Replaces the buffer with one of exactly `bytes` (rounded up to 4),
    /// its contents not kept.
    fn replace(&mut self, gpu: &Gpu, bytes: u64) {
        let capacity = bytes.max(64).next_multiple_of(4);
        self.buffer = Buf::make(gpu, self.label, self.usage, capacity);
        self.capacity = capacity;
    }

    /// Makes room for `bytes`. If the buffer had to be replaced, returns
    /// `true`; the new one starts with the old one's first `keep` bytes
    /// and zeros after.
    fn ensure(&mut self, gpu: &Gpu, bytes: u64, keep: u64) -> bool {
        if bytes <= self.capacity {
            return false;
        }
        let capacity = bytes.max(self.capacity * 2).next_power_of_two();
        let bigger = Buf::make(gpu, self.label, self.usage, capacity);
        if keep > 0 {
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_buffer_to_buffer(
                &self.buffer,
                0,
                &bigger,
                0,
                keep.next_multiple_of(4).min(self.capacity),
            );
            gpu.queue.submit([encoder.finish()]);
        }
        self.buffer = bigger;
        self.capacity = capacity;
        true
    }
}

/// Where the last-arrived [`MeshStats`] come from: a copy of the indirect
/// arguments, mapped a frame or two later. Never waited for.
struct Readback {
    buffer: Buf,
    state: ReadState,
    ready: Arc<AtomicBool>,
    /// Bytes of arguments in the copy, and the instances that frame.
    bytes: u64,
    instances: u32,
    last: MeshStats,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadState {
    Idle,
    /// A copy was recorded into a frame; it is submitted by the next.
    Copied,
    /// `map_async` was called; `ready` turns true when it is done.
    Mapping,
}

/// Draws instances of meshes: lit, depth-tested, culled on the GPU.
///
/// It keeps GPU copies of a [`Meshes`] store (in shared GPU buffers, D76)
/// and of an [`Instances`] store; both stores are the game's, in plain
/// memory. A frame is two calls (D81): [`prepare`](MeshRenderer::prepare)
/// before the scene pass opens (sends what changed, and has the GPU work
/// out which instances the camera can see), then
/// [`draw`](MeshRenderer::draw) inside it (one indirect draw per kind of
/// index, however many instances there are).
///
/// ```no_run
/// # use kiln_render::*;
/// # use kiln_math::*;
/// # fn f(gpu: &Gpu, scene: &SceneTargets, frame: &mut FrameEncoder<'_>, view_proj: &Mat4) {
/// // The game's, made once, no GPU needed:
/// let materials = Materials::new();
/// let mut meshes = Meshes::new();
/// let cube = meshes.add(MeshData::cube());
/// let mut instances = Instances::with_capacity(1000);
/// instances.add(cube, Instance::new(Vec3::new(0.0, 0.5, -4.0)));
///
/// // Once, and again after a lost GPU:
/// let mut renderer = MeshRenderer::new(gpu, scene.format());
/// let mut textures = Textures::new(gpu);
///
/// // Each frame:
/// renderer.prepare(frame, &meshes, &materials, &mut textures, &mut instances, view_proj);
/// let mut pass = frame.pass(scene.target(), Some(LinearRgba::BLACK), "scene");
/// renderer.draw(&mut pass);
/// # }
/// ```
///
/// After a lost GPU, make a new renderer: it sends both stores whole, so
/// every handle still means what it did (D83, D90).
pub struct MeshRenderer {
    format: TargetFormat,
    /// Indirect draws may start at any instance (D74). Without it: one
    /// draw per batch, its region's start in a uniform (D85).
    first_instance: bool,

    // The meshes: a GPU copy of a `Meshes` store.
    /// By mesh slot.
    entries: Vec<MeshEntry>,
    /// The store copied (its id), and its change count when it was.
    mesh_store: Option<(u64, u64)>,
    vertex_ranges: Ranges,
    index16_ranges: Ranges,
    index32_ranges: Ranges,
    vertices: Buf,
    indices16: Buf,
    indices32: Buf,
    scratch16: Vec<u16>,
    meshes_changed: bool,

    // The GPU's copy of the instances: as of the latest tick (`instances`)
    // and the tick before (`previous`); the cull pass blends the two by
    // the frame's alpha into `drawn`, which the vertex shader reads (D112).
    instances: Buf,
    previous: Buf,
    drawn: Buf,
    mesh_of: Buf,
    visible: Buf,
    /// Instance slots the buffers above hold: they grow together (D90,
    /// P5).
    slot_capacity: usize,
    /// The tick count (`Blend::tick`) of the last `prepare`: when it
    /// changes, `instances` is copied to `previous` before the new tick's
    /// changes are sent.
    last_tick: Option<u64>,
    /// `previous` holds the same as `instances`: nothing to copy at the
    /// next tick (a scene that doesn't move costs nothing per tick).
    previous_same: bool,
    /// The store the copy is of (its id), and the epoch it was last
    /// synced at: changes stamped later are sent next (D90).
    synced: Option<(u64, u64)>,

    // Batches: one per mesh that has instances, `u16` meshes first.
    batches: Buf,
    args: Buf,
    regions: Buf,
    region_align: u64,
    batches_cpu: Vec<BatchRaw>,
    args_cpu: Vec<DrawArgs>,
    regions_cpu: Vec<u8>,
    /// Each multi-draw's first argument and count, by class × index
    /// width (`u16` then `u32`): batches are ordered that way.
    draw_ranges: [(u32, u32); CLASSES * 2],

    // Materials: a GPU copy of a `Materials` store, its textures resolved
    // to bindless array indices (D103).
    materials_buf: Buf,
    materials_cpu: Vec<MaterialRaw>,
    /// (store id, its changes, textures id, their changes) last sent.
    materials_seen: Option<(u64, u64, u64, u64)>,
    /// The GPU samples textures through a bindless array; without one
    /// (OpenGL) `mesh_flat.wgsl` draws colours only.
    bindless: bool,

    cull_uniform: wgpu::Buffer,
    view_uniform: wgpu::Buffer,
    light: Light,

    cull_shader: ShaderFile,
    cull_pipeline: wgpu::ComputePipeline,
    cull_layout: wgpu::BindGroupLayout,
    cull_pipeline_layout: wgpu::PipelineLayout,
    draw_shader: ShaderFile,
    /// The module the draw pipelines were last built from (to rebuild
    /// them when the texture array's layout changes).
    draw_module: wgpu::ShaderModule,
    draw_layout: wgpu::BindGroupLayout,
    /// Built at the first `prepare`, and again when the texture array
    /// grows (its layout is part of theirs): the textures' layout version
    /// they were made for, the layout, and one pipeline per class.
    draw: Option<(u64, wgpu::PipelineLayout, [wgpu::RenderPipeline; CLASSES])>,
    /// Rebuilt when a buffer they name is replaced.
    groups: Option<(wgpu::BindGroup, wgpu::BindGroup)>,
    /// The texture array's bind group this frame.
    texture_group: Option<wgpu::BindGroup>,

    /// The frame `prepare` last ran for, and whether it left anything to
    /// draw.
    prepared: Option<u64>,
    drawable: bool,
    readback: Readback,
}

impl std::fmt::Debug for MeshRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeshRenderer")
            .field("format", &self.format)
            .field(
                "meshes",
                &self.entries.iter().filter(|e| e.generation != 0).count(),
            )
            .field("first_instance", &self.first_instance)
            .finish_non_exhaustive()
    }
}

const STORAGE: wgpu::BufferUsages = wgpu::BufferUsages::STORAGE;
/// Instance slots the buffers start with room for.
const START_SLOTS: usize = 1024;

impl MeshRenderer {
    /// A renderer for passes of `format` (the scene's:
    /// [`SceneTargets::format`](crate::SceneTargets::format)). Its buffers
    /// start small and grow.
    #[must_use]
    pub fn new(gpu: &Gpu, format: TargetFormat) -> MeshRenderer {
        let cull_shader = shader_file!("cull.wgsl");
        let draw_shader = if gpu.bindless {
            shader_file!("mesh.wgsl")
        } else {
            shader_file!("mesh_flat.wgsl")
        };
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let device = &gpu.device;
        let buffer_entry =
            |binding, visibility, ty, dynamic, size: u64| wgpu::BindGroupLayoutEntry {
                binding,
                visibility,
                ty: wgpu::BindingType::Buffer {
                    ty,
                    has_dynamic_offset: dynamic,
                    min_binding_size: wgpu::BufferSize::new(size),
                },
                count: None,
            };
        let uniform = wgpu::BufferBindingType::Uniform;
        let read = wgpu::BufferBindingType::Storage { read_only: true };
        let write = wgpu::BufferBindingType::Storage { read_only: false };
        let compute = wgpu::ShaderStages::COMPUTE;
        let vertex = wgpu::ShaderStages::VERTEX;
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let cull_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh cull"),
            entries: &[
                buffer_entry(0, compute, uniform, false, size_of::<CullRaw>() as u64),
                buffer_entry(1, compute, read, false, 0),
                buffer_entry(2, compute, read, false, 0),
                buffer_entry(3, compute, read, false, 0),
                buffer_entry(4, compute, write, false, 0),
                buffer_entry(5, compute, write, false, 0),
                buffer_entry(6, compute, read, false, 0),
                buffer_entry(7, compute, write, false, 0),
            ],
        });
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh draw"),
            entries: &[
                buffer_entry(
                    0,
                    vertex | wgpu::ShaderStages::FRAGMENT,
                    uniform,
                    false,
                    size_of::<ViewRaw>() as u64,
                ),
                buffer_entry(1, vertex, read, false, 0),
                buffer_entry(2, vertex, read, false, 0),
                buffer_entry(3, vertex, uniform, true, 4),
                buffer_entry(4, vertex | fragment, read, false, 0),
                buffer_entry(5, vertex, read, false, 0),
                buffer_entry(6, vertex, read, false, 0),
            ],
        });
        let layout = |label, group| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(group)],
                immediate_size: 0,
            })
        };
        let cull_pipeline_layout = layout("mesh cull", &cull_layout);
        let cull_pipeline = shader::initial(gpu, &cull_shader, |m| {
            cull_pipeline(gpu, &cull_pipeline_layout, m)
        });
        // The draw pipelines wait for the first `prepare`: their layout
        // includes the texture array's.
        let draw_module = shader::initial(gpu, &draw_shader, Clone::clone);
        let small = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let region_align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(16);
        MeshRenderer {
            format,
            first_instance: gpu.first_instance,
            entries: Vec::new(),
            mesh_store: None,
            vertex_ranges: Ranges::default(),
            index16_ranges: Ranges::default(),
            index32_ranges: Ranges::default(),
            vertices: Buf::new(gpu, "mesh vertices", wgpu::BufferUsages::VERTEX, 1 << 16),
            indices16: Buf::new(gpu, "mesh indices u16", wgpu::BufferUsages::INDEX, 1 << 14),
            indices32: Buf::new(gpu, "mesh indices u32", wgpu::BufferUsages::INDEX, 64),
            scratch16: Vec::new(),
            meshes_changed: true,
            instances: Buf::new(gpu, "mesh instances", STORAGE, START_SLOTS as u64 * 48),
            previous: Buf::new(
                gpu,
                "mesh instances, previous tick",
                STORAGE,
                START_SLOTS as u64 * 48,
            ),
            drawn: Buf::new(
                gpu,
                "mesh instances, blended",
                STORAGE,
                START_SLOTS as u64 * 48,
            ),
            mesh_of: Buf::new(gpu, "mesh instance meshes", STORAGE, START_SLOTS as u64 * 8),
            visible: Buf::new(gpu, "mesh visible list", STORAGE, START_SLOTS as u64 * 4),
            slot_capacity: START_SLOTS,
            last_tick: None,
            previous_same: false,
            synced: None,
            batches: Buf::new(gpu, "mesh batches", STORAGE, 1 << 10),
            args: Buf::new(
                gpu,
                "mesh draw arguments",
                STORAGE | wgpu::BufferUsages::INDIRECT,
                1 << 10,
            ),
            regions: Buf::new(
                gpu,
                "mesh regions",
                wgpu::BufferUsages::UNIFORM,
                region_align,
            ),
            region_align,
            batches_cpu: Vec::new(),
            args_cpu: Vec::new(),
            regions_cpu: Vec::new(),
            draw_ranges: [(0, 0); CLASSES * 2],
            materials_buf: Buf::new(gpu, "mesh materials", STORAGE, 64 * 80),
            materials_cpu: Vec::new(),
            materials_seen: None,
            bindless: gpu.bindless,
            cull_uniform: small("mesh cull uniform", size_of::<CullRaw>() as u64),
            view_uniform: small("mesh view uniform", size_of::<ViewRaw>() as u64),
            light: Light::default(),
            cull_shader,
            cull_pipeline,
            cull_layout,
            cull_pipeline_layout,
            draw_shader,
            draw_module,
            draw_layout,
            draw: None,
            groups: None,
            texture_group: None,
            prepared: None,
            drawable: false,
            readback: Readback {
                buffer: Buf::new(
                    gpu,
                    "mesh stats readback",
                    wgpu::BufferUsages::MAP_READ,
                    1 << 10,
                ),
                state: ReadState::Idle,
                ready: Arc::new(AtomicBool::new(false)),
                bytes: 0,
                instances: 0,
                last: MeshStats::default(),
            },
        }
    }

    /// Draws as a GPU without `INDIRECT_FIRST_INSTANCE` must: one indirect
    /// draw per batch (D85). A GPU that lacks the feature (OpenGL), or a
    /// run with `KILN_NO_FIRST_INSTANCE=1`, does this by itself; calling
    /// it lets a test compare both ways on one GPU.
    pub fn draw_batch_by_batch(&mut self) {
        self.first_instance = false;
        self.meshes_changed = true;
    }

    /// The light the meshes are lit by.
    #[must_use]
    pub fn light(&self) -> Light {
        self.light
    }

    /// Changes the light, from the next [`prepare`](MeshRenderer::prepare).
    pub fn set_light(&mut self, light: Light) {
        self.light = light;
    }

    /// Brings the GPU's meshes up to date with `meshes`: every live mesh
    /// the first time a store is seen (a new renderer after a lost GPU, or
    /// another store), then only the slots changed since (D90).
    fn sync_meshes(&mut self, gpu: &Gpu, meshes: &Meshes) {
        let fresh = self.mesh_store.map(|s| s.0) != Some(meshes.id());
        let seen = match self.mesh_store {
            Some((_, seen)) if !fresh => seen,
            _ => 0,
        };
        if !fresh && meshes.changes() == seen {
            return;
        }
        zone!("render::meshes::upload");
        if fresh {
            // Another store's meshes (if any) go.
            self.entries.clear();
            self.vertex_ranges = Ranges::default();
            self.index16_ranges = Ranges::default();
            self.index32_ranges = Ranges::default();
        }
        if self.entries.len() < meshes.slots() {
            self.entries.resize(meshes.slots(), MeshEntry::default());
        }
        for slot in 0..meshes.slots() {
            let (changed, live) = meshes.slot(slot);
            if !fresh && changed <= seen {
                continue;
            }
            let old = std::mem::take(&mut self.entries[slot]);
            if old.generation != 0 {
                self.release(old);
            }
            if let Some((handle, data)) = live {
                self.entries[slot] = self.upload(gpu, data, handle.generation());
            }
        }
        self.mesh_store = Some((meshes.id(), meshes.changes()));
        self.meshes_changed = true;
    }

    fn release(&mut self, e: MeshEntry) {
        self.vertex_ranges.free(e.vertex_start, e.vertex_count);
        if e.wide {
            self.index32_ranges.free(e.index_start, e.index_room);
        } else {
            self.index16_ranges.free(e.index_start, e.index_room);
        }
    }

    /// Finds room for a mesh in the shared buffers and copies it in.
    /// [`Meshes::add`] checked it.
    fn upload(&mut self, gpu: &Gpu, mesh: &MeshData, generation: u32) -> MeshEntry {
        let vertex_count =
            u32::try_from(mesh.vertices.len()).expect("a mesh has under 2^32 vertices");
        let index_count = u32::try_from(mesh.indices.len()).expect("a mesh has under 2^32 indices");
        let (center, radius) = mesh.bounding_sphere();
        let wide = vertex_count > u32::from(u16::MAX);
        let _scope = kiln_alloc::enter(Scope::Renderer);

        let vertex_size = size_of::<Vertex>() as u64;
        let old_end = u64::from(self.vertex_ranges.end());
        let vertex_start = self.vertex_ranges.alloc(vertex_count);
        self.vertices.ensure(
            gpu,
            u64::from(self.vertex_ranges.end()) * vertex_size,
            old_end * vertex_size,
        );
        gpu.queue.write_buffer(
            &self.vertices.buffer,
            u64::from(vertex_start) * vertex_size,
            bytemuck::cast_slice(&mesh.vertices),
        );

        let (index_start, index_room) = if wide {
            let old_end = u64::from(self.index32_ranges.end());
            let start = self.index32_ranges.alloc(index_count);
            self.indices32
                .ensure(gpu, u64::from(self.index32_ranges.end()) * 4, old_end * 4);
            gpu.queue.write_buffer(
                &self.indices32.buffer,
                u64::from(start) * 4,
                bytemuck::cast_slice(&mesh.indices),
            );
            (start, index_count)
        } else {
            // Buffer writes are whole multiples of 4 bytes: an odd number
            // of `u16`s gets one spare.
            let room = index_count.next_multiple_of(2);
            self.scratch16.clear();
            #[allow(clippy::cast_possible_truncation, reason = "under 65,536 vertices")]
            self.scratch16
                .extend(mesh.indices.iter().map(|&i| i as u16));
            self.scratch16.resize(room as usize, 0);
            let old_end = u64::from(self.index16_ranges.end());
            let start = self.index16_ranges.alloc(room);
            self.indices16
                .ensure(gpu, u64::from(self.index16_ranges.end()) * 2, old_end * 2);
            gpu.queue.write_buffer(
                &self.indices16.buffer,
                u64::from(start) * 2,
                bytemuck::cast_slice(&self.scratch16),
            );
            (start, room)
        };
        MeshEntry {
            vertex_start,
            vertex_count,
            index_start,
            index_room,
            index_count,
            wide,
            center,
            radius,
            generation,
        }
    }

    /// One batch per mesh that has instances: where its region of the
    /// visible list starts, its material, and its indirect draw
    /// arguments. Ordered by pipeline class (opaque, alpha-tested, each
    /// two-sided), then `u16` meshes before `u32` ones, so each class and
    /// index width is one multi-draw (D76, D77, D103).
    fn rebuild_batches(&mut self, instances: &Instances, meshes: &Meshes, materials: &Materials) {
        let per_mesh = instances.per_mesh();
        self.batches_cpu.clear();
        self.batches_cpu.resize(self.entries.len(), NO_BATCH);
        self.args_cpu.clear();
        self.regions_cpu.clear();
        // Each slot's material index (0: the default) and class.
        let material_of = |slot: usize| -> (u32, usize) {
            meshes
                .material_at(slot)
                .and_then(|h| materials.get(h).map(|m| (h.index() + 1, m.class())))
                .unwrap_or((0, 0))
        };
        let mut first = 0u32;
        for class in 0..CLASSES {
            for wide in [false, true] {
                #[allow(clippy::cast_possible_truncation, reason = "fewer batches than meshes")]
                let start = self.args_cpu.len() as u32;
                for (slot, e) in self.entries.iter().enumerate() {
                    if e.generation == 0 || e.wide != wide {
                        continue;
                    }
                    // Counts every instance naming the slot, including any
                    // added for an earlier mesh there: the region may be a
                    // little big, never too small. The cull skips those by
                    // generation (D79).
                    let count = per_mesh.get(slot).copied().unwrap_or(0);
                    if count == 0 || e.index_count == 0 {
                        continue;
                    }
                    let (material, c) = material_of(slot);
                    if c != class {
                        continue;
                    }
                    #[allow(clippy::cast_possible_truncation, reason = "fewer batches than meshes")]
                    let args = self.args_cpu.len() as u32;
                    self.batches_cpu[slot] = BatchRaw {
                        center: [e.center.x, e.center.y, e.center.z],
                        radius: e.radius,
                        first,
                        args,
                        generation: e.generation,
                        material,
                    };
                    self.args_cpu.push(DrawArgs {
                        index_count: e.index_count,
                        instance_count: 0,
                        first_index: e.index_start,
                        #[allow(
                            clippy::cast_possible_wrap,
                            reason = "mesh buffers stay under 2^31 vertices"
                        )]
                        base_vertex: e.vertex_start as i32,
                        first_instance: if self.first_instance { first } else { 0 },
                    });
                    if !self.first_instance {
                        let at = self.regions_cpu.len();
                        #[allow(clippy::cast_possible_truncation, reason = "256 or so")]
                        self.regions_cpu.resize(at + self.region_align as usize, 0);
                        self.regions_cpu[at..at + 4].copy_from_slice(&first.to_le_bytes());
                    }
                    first += count;
                }
                #[allow(clippy::cast_possible_truncation, reason = "fewer batches than meshes")]
                let end = self.args_cpu.len() as u32;
                self.draw_ranges[class * 2 + usize::from(wide)] = (start, end - start);
            }
        }
    }

    /// Sends the materials when they, or the state of any texture, changed
    /// since the last frame: every slot, the default first (a few dozen
    /// bytes each; materials change at load time, not per frame).
    fn sync_materials(
        &mut self,
        gpu: &Gpu,
        frame_upload: (&mut wgpu::CommandEncoder, &mut wgpu::util::StagingBelt),
        materials: &Materials,
        textures: &Textures,
    ) -> bool {
        let now = (
            materials.id(),
            materials.changes(),
            textures.id(),
            textures.changes(),
        );
        if self.materials_seen == Some(now) {
            return false;
        }
        zone!("render::meshes::materials");
        self.materials_seen = Some(now);
        self.materials_cpu.clear();
        self.materials_cpu
            .push(MaterialRaw::new(&Material::default(), textures));
        for slot in 0..materials.slots() {
            let m = materials.at(slot).copied().unwrap_or_default();
            self.materials_cpu.push(MaterialRaw::new(&m, textures));
        }
        let bytes = self.materials_cpu.len() as u64 * size_of::<MaterialRaw>() as u64;
        if self.materials_buf.ensure(gpu, bytes, 0) {
            self.groups = None;
        }
        let (upload, belt) = frame_upload;
        write(
            upload,
            belt,
            &self.materials_buf.buffer,
            0,
            bytemuck::cast_slice(&self.materials_cpu),
        );
        true
    }

    /// (Re)builds the draw pipelines for the texture array's current
    /// layout: at the first `prepare`, and when the array grows.
    fn build_draw(&mut self, gpu: &Gpu, textures: &Textures) {
        let version = textures.layout_version();
        if !self.bindless {
            if self.draw.is_some() {
                return;
            }
        } else if self.draw.as_ref().is_some_and(|d| d.0 == version) {
            return;
        }
        zone!("render::meshes::pipelines");
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let texture_layout = textures.binding().map(|b| b.0);
        let layouts: &[Option<&wgpu::BindGroupLayout>] = match texture_layout {
            Some(t) if self.bindless => &[Some(&self.draw_layout), Some(t)],
            _ => &[Some(&self.draw_layout)],
        };
        let layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("mesh draw"),
                bind_group_layouts: layouts,
                immediate_size: 0,
            });
        let built = shader::checked(gpu, || {
            draw_pipelines(gpu, &layout, &self.draw_module, self.format)
        });
        let pipelines = match built {
            Ok(p) => p,
            Err(e) => {
                // A reloaded module that doesn't fit: back to the built-in.
                eprintln!(
                    "kiln: {}: {e}; using the built-in shader",
                    self.draw_shader.name
                );
                self.draw_module = shader::initial(gpu, &self.draw_shader, Clone::clone);
                draw_pipelines(gpu, &layout, &self.draw_module, self.format)
            }
        };
        self.draw = Some((version, layout, pipelines));
    }

    /// The frame's work before the scene pass (D81): sends the instances
    /// that changed since the last frame (D84), and records the compute
    /// pass that picks the ones `view_proj`'s camera can see (D74). Call
    /// it once a frame, before opening the pass [`draw`](MeshRenderer::draw)
    /// is given.
    ///
    /// `view_proj` is projection × view, from
    /// `Mat4::perspective_infinite_reverse_rh` and a view matrix.
    ///
    /// Meshes added, replaced or removed in `meshes` since the last frame
    /// are copied to the GPU first (D90). Each mesh is drawn with its
    /// material from `materials` ([`Meshes::set_material`]), sampling
    /// `textures` (D103); materials are sent again whenever they or a
    /// texture's state changed. `textures` gets its bind group rebuilt
    /// here if a texture arrived ([`Textures::update`]).
    ///
    /// Several renderers may draw the same stores (shadow views, split
    /// screen): each sends what changed since its own last `prepare`
    /// (D90). Given another store than last frame, a renderer sends that
    /// store whole.
    ///
    /// Allocates nothing once its buffers have grown to the scene's size
    /// and no mesh changed (wgpu's own allocations aside, D22).
    ///
    /// # Panics
    /// If there are more instance slots than the GPU can cull in one pass
    /// (4 million on most) or hold in one storage buffer (2.8 million at
    /// the usual 128 MiB).
    pub fn prepare(
        &mut self,
        frame: &mut FrameEncoder<'_>,
        meshes: &Meshes,
        materials: &Materials,
        textures: &mut Textures,
        instances: &mut Instances,
        view_proj: &Mat4,
    ) {
        zone!("render::meshes::prepare");
        let frame_id = frame.id();
        let (gpu, _, _) = frame.uploads();
        shader::reload(gpu, &mut self.cull_shader, &mut self.cull_pipeline, |m| {
            cull_pipeline(gpu, &self.cull_pipeline_layout, m)
        });
        // A changed draw shader: its pipelines are rebuilt just below.
        let mut module = self.draw_module.clone();
        shader::reload(gpu, &mut self.draw_shader, &mut module, Clone::clone);
        if module != self.draw_module {
            self.draw_module = module;
            self.draw = None;
        }
        textures.update(gpu);
        self.build_draw(gpu, textures);
        self.texture_group = textures.binding().and_then(|b| b.1.cloned());
        let _scope = kiln_alloc::enter(Scope::Renderer);
        self.poll_readback();
        self.sync_meshes(gpu, meshes);
        {
            let (_, upload, belt) = frame.uploads();
            if self.sync_materials(gpu, (upload, belt), materials, textures) {
                // Batches carry material indices and are ordered by class.
                self.meshes_changed = true;
            }
        }

        // 1. The instance buffers: big enough, then whatever changed.
        let slots = instances.slots();
        let slot_count = u32::try_from(slots).expect("under 2^32 instance slots");
        let groups = slot_count.div_ceil(64);
        let record = size_of::<Instance>() as u64;
        let limits = gpu.device.limits();
        let max_slots = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size)
            / record;
        assert!(
            groups <= limits.max_compute_workgroups_per_dimension && slots as u64 <= max_slots,
            "too many instances: {slots} slots; this GPU culls at most {} in one pass and holds \
             at most {max_slots} in one storage buffer",
            u64::from(limits.max_compute_workgroups_per_dimension) * 64
        );
        // D90 (P5, R15): the three buffers grow together, from one slot
        // count, so a growing store is sent once per doubling, not once
        // per buffer; never past the GPU's limit.
        let regrown = slots > self.slot_capacity;
        if regrown {
            #[allow(clippy::cast_possible_truncation, reason = "below max_slots, a usize")]
            let cap = (slots.max(2 * self.slot_capacity) as u64).min(max_slots) as usize;
            self.slot_capacity = cap;
            self.instances.replace(gpu, cap as u64 * record);
            self.previous.replace(gpu, cap as u64 * record);
            self.drawn.replace(gpu, cap as u64 * record);
            self.mesh_of.replace(gpu, cap as u64 * 8);
            self.visible.replace(gpu, cap as u64 * 4);
        }
        let now = instances.begin_sync();
        let (resync, seen) = match self.synced {
            Some((id, seen)) if id == instances.id() && !regrown => (false, seen),
            _ => (true, 0),
        };
        self.synced = Some((instances.id(), now));
        let counts_changed = instances.counts_changed_since(seen);
        if resync || counts_changed || self.meshes_changed {
            self.meshes_changed = false;
            self.rebuild_batches(instances, meshes, materials);
            let mut replaced = self
                .batches
                .ensure(gpu, self.batches_cpu.len() as u64 * 32, 0);
            replaced |= self
                .args
                .ensure(gpu, self.args_cpu.len() as u64 * ARGS_SIZE, 0);
            replaced |= self.regions.ensure(gpu, self.regions_cpu.len() as u64, 0);
            if replaced || regrown {
                self.groups = None;
            }
            let (_, upload, belt) = frame.uploads();
            write(
                upload,
                belt,
                &self.batches.buffer,
                0,
                bytemuck::cast_slice(&self.batches_cpu),
            );
            write(upload, belt, &self.regions.buffer, 0, &self.regions_cpu);
        }
        let blend = frame.blend();
        let ticked = self.last_tick != Some(blend.tick);
        self.last_tick = Some(blend.tick);
        {
            let (_, upload, belt) = frame.uploads();
            let (records, changed_records, meshes, changed_meshes) = instances.sync_parts();
            let records: &[u8] = bytemuck::cast_slice(records);
            let meshes: &[u8] = bytemuck::cast_slice(meshes);
            let mut sent = 0u64;
            if resync {
                // A new store, a new renderer (after a lost GPU, D83) or
                // new buffers: everything, with nothing to blend from.
                write(upload, belt, &self.instances.buffer, 0, records);
                write(upload, belt, &self.previous.buffer, 0, records);
                write(upload, belt, &self.mesh_of.buffer, 0, meshes);
                sent = 2 * records.len() as u64;
                self.previous_same = true;
            } else {
                if ticked && !self.previous_same && !records.is_empty() {
                    // The latest tick on the GPU becomes the previous one,
                    // before this tick's changes land (recorded first in
                    // the upload encoder; ≤3 µs for 4.8 MB, D112).
                    upload.copy_buffer_to_buffer(
                        &self.instances.buffer,
                        0,
                        &self.previous.buffer,
                        0,
                        records.len() as u64,
                    );
                }
                if ticked {
                    self.previous_same = true;
                }
                let previous_same = &mut self.previous_same;
                changed_records.runs_since(seen, slots, |run| {
                    *previous_same = false;
                    let bytes = &records[run.start * 48..run.end * 48];
                    write(
                        upload,
                        belt,
                        &self.instances.buffer,
                        run.start as u64 * record,
                        bytes,
                    );
                    sent += bytes.len() as u64;
                });
                changed_meshes.runs_since(seen, slots, |run| {
                    let bytes = &meshes[run.start * 8..run.end * 8];
                    write(
                        upload,
                        belt,
                        &self.mesh_of.buffer,
                        run.start as u64 * 8,
                        bytes,
                    );
                });
                // Snapped instances (new, teleported) have no previous
                // place: their current one goes there too.
                match instances.snaps_since(seen) {
                    Some(runs) => {
                        for (first, n) in runs {
                            let (a, b) = (first as usize * 48, (first + n) as usize * 48);
                            let Some(bytes) = records.get(a..b.min(records.len())) else {
                                continue;
                            };
                            write(upload, belt, &self.previous.buffer, a as u64, bytes);
                            sent += bytes.len() as u64;
                        }
                    }
                    None => {
                        write(upload, belt, &self.previous.buffer, 0, records);
                        sent += records.len() as u64;
                    }
                }
            }
            counter!("mesh upload KB", sent / 1024);
        }

        // 2. This frame's draw arguments (every count back to 0), the
        // camera and the light.
        let frustum = Frustum::from_view_proj(view_proj);
        let cull = CullRaw {
            planes: frustum.planes.map(|p| [p.x, p.y, p.z, p.w]),
            count: slot_count,
            alpha: blend.alpha.clamp(0.0, 1.0),
            pad: [0; 2],
        };
        let c = &view_proj.cols;
        let to_sun = -self.light.direction.normalize();
        let view = ViewRaw {
            view_proj: [
                c[0].x, c[0].y, c[0].z, c[0].w, c[1].x, c[1].y, c[1].z, c[1].w, c[2].x, c[2].y,
                c[2].z, c[2].w, c[3].x, c[3].y, c[3].z, c[3].w,
            ],
            to_sun: [to_sun.x, to_sun.y, to_sun.z, 0.0],
            sun: [self.light.sun.r, self.light.sun.g, self.light.sun.b, 0.0],
            ambient: [
                self.light.ambient.r,
                self.light.ambient.g,
                self.light.ambient.b,
                0.0,
            ],
        };
        {
            let (_, upload, belt) = frame.uploads();
            write(
                upload,
                belt,
                &self.args.buffer,
                0,
                bytemuck::cast_slice(&self.args_cpu),
            );
            write(
                upload,
                belt,
                &self.cull_uniform,
                0,
                bytemuck::bytes_of(&cull),
            );
            write(
                upload,
                belt,
                &self.view_uniform,
                0,
                bytemuck::bytes_of(&view),
            );
        }
        self.prepared = Some(frame_id);
        self.drawable = slots > 0 && !self.args_cpu.is_empty();
        #[allow(clippy::cast_possible_truncation, reason = "fewer than slots")]
        let submitted = instances.len() as u32;
        if !self.drawable {
            // Nothing to draw, so no counts are coming: say so now (and
            // overwrite any older counts that land meanwhile).
            self.readback.last = MeshStats {
                instances: submitted,
                ..MeshStats::default()
            };
        }
        counter!("mesh instances", submitted);
        counter!("mesh batches", self.args_cpu.len());
        counter!("mesh visible", self.readback.last.visible);
        counter!("mesh triangles", self.readback.last.triangles);
        if !self.drawable {
            return;
        }

        // 3. The cull pass.
        if self.groups.is_none() {
            self.groups = Some(self.bind_groups(gpu));
        }
        let (cull_group, _) = self.groups.as_ref().expect("made just above");
        {
            let mut pass = frame.compute_pass("cull");
            pass.set_pipeline(&self.cull_pipeline);
            pass.set_bind_group(0, cull_group, &[]);
            pass.dispatch_workgroups(groups, 1, 1);
        }
        // 4. Now and then, a copy of the counts the cull wrote, for the
        // stats.
        if self.readback.state == ReadState::Idle {
            let bytes = self.args_cpu.len() as u64 * ARGS_SIZE;
            self.readback.buffer.ensure(gpu, bytes, 0);
            frame.main().copy_buffer_to_buffer(
                &self.args.buffer,
                0,
                &self.readback.buffer.buffer,
                0,
                bytes,
            );
            self.readback.bytes = bytes;
            self.readback.instances = submitted;
            self.readback.state = ReadState::Copied;
        }
    }

    /// Moves the stats readback along: never waits (D41's way).
    fn poll_readback(&mut self) {
        let r = &mut self.readback;
        match r.state {
            ReadState::Idle => {}
            ReadState::Copied => {
                // The frame that recorded the copy has been submitted.
                r.ready.store(false, Relaxed);
                let ready = r.ready.clone();
                r.buffer
                    .buffer
                    .map_async(wgpu::MapMode::Read, ..r.bytes, move |result| {
                        if result.is_ok() {
                            ready.store(true, Relaxed);
                        }
                    });
                r.state = ReadState::Mapping;
            }
            ReadState::Mapping => {
                if r.ready.load(Relaxed) {
                    if let Ok(mapped) = r.buffer.buffer.get_mapped_range(..r.bytes) {
                        r.last = stats_of(&mapped, r.instances);
                    }
                    r.buffer.buffer.unmap();
                    r.state = ReadState::Idle;
                }
            }
        }
    }

    /// What a recent frame drew: the newest counts that have come back
    /// from the GPU, a few frames old. All zeros until the first arrive.
    /// Also published as the counters "mesh instances", "mesh visible",
    /// "mesh triangles" and "mesh batches" (the overlay shows them).
    #[must_use]
    pub fn stats(&self) -> MeshStats {
        self.readback.last
    }

    /// What the last submitted frame drew, exactly: waits for the GPU to
    /// finish and reads the counts back. For tests and tools, not for
    /// frames.
    ///
    /// # Panics
    /// If the GPU is lost while waiting.
    #[must_use]
    pub fn read_stats(&self, gpu: &Gpu, instances: &Instances) -> MeshStats {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let bytes = self.args_cpu.len() as u64 * ARGS_SIZE;
        #[allow(clippy::cast_possible_truncation, reason = "fewer than 2^32 slots")]
        let submitted = instances.len() as u32;
        if bytes == 0 {
            return MeshStats {
                instances: submitted,
                ..MeshStats::default()
            };
        }
        let buffer = Buf::make(
            gpu,
            "mesh stats",
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            bytes,
        );
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(&self.args.buffer, 0, &buffer, 0, bytes);
        gpu.queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |r| {
            r.expect("couldn't map the stats buffer");
        });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the GPU was lost while reading mesh stats");
        let mapped = buffer
            .get_mapped_range(..)
            .expect("the stats buffer isn't mapped");
        stats_of(&mapped, submitted)
    }

    fn bind_groups(&self, gpu: &Gpu) -> (wgpu::BindGroup, wgpu::BindGroup) {
        let cull = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh cull"),
            layout: &self.cull_layout,
            entries: &[
                entry(0, &self.cull_uniform),
                entry(1, &self.instances.buffer),
                entry(2, &self.mesh_of.buffer),
                entry(3, &self.batches.buffer),
                entry(4, &self.args.buffer),
                entry(5, &self.visible.buffer),
                entry(6, &self.previous.buffer),
                entry(7, &self.drawn.buffer),
            ],
        });
        let draw = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh draw"),
            layout: &self.draw_layout,
            entries: &[
                entry(0, &self.view_uniform),
                entry(1, &self.drawn.buffer),
                entry(2, &self.visible.buffer),
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.regions.buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(16),
                    }),
                },
                entry(4, &self.materials_buf.buffer),
                entry(5, &self.mesh_of.buffer),
                entry(6, &self.batches.buffer),
            ],
        });
        (cull, draw)
    }

    /// Records the draws into the scene pass: every visible instance of
    /// every mesh, in one indirect multi-draw per kind of index (two at
    /// most), whatever the instance count.
    ///
    /// # Panics
    /// If [`prepare`](MeshRenderer::prepare) wasn't called for this frame,
    /// or the pass isn't of the format this renderer was made for.
    pub fn draw(&mut self, pass: &mut Pass<'_>) {
        zone!("render::meshes");
        pass.check_format(self.format, "MeshRenderer");
        assert_eq!(
            self.prepared,
            Some(pass.frame),
            "MeshRenderer::prepare must be called each frame, before the pass is opened (D81)"
        );
        if !self.drawable {
            return;
        }
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let (Some((_, group)), Some((_, _, pipelines))) =
            (self.groups.as_ref(), self.draw.as_ref())
        else {
            return;
        };
        if self.bindless && self.texture_group.is_none() {
            return;
        }
        let u16s = wgpu::IndexFormat::Uint16;
        let u32s = wgpu::IndexFormat::Uint32;
        for &(_, count) in &self.draw_ranges {
            if self.first_instance {
                if count > 0 {
                    pass.count_draw(0);
                }
            } else {
                for _ in 0..count {
                    pass.count_draw(0);
                }
            }
        }
        let rp = pass.rp();
        rp.set_vertex_buffer(0, self.vertices.buffer.slice(..));
        if let Some(t) = &self.texture_group {
            rp.set_bind_group(1, t, &[]);
        }
        if self.first_instance {
            rp.set_bind_group(0, group, &[0]);
        }
        for (i, &(start, count)) in self.draw_ranges.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let wide = i % 2 == 1;
            rp.set_pipeline(&pipelines[i / 2]);
            if wide {
                rp.set_index_buffer(self.indices32.buffer.slice(..), u32s);
            } else {
                rp.set_index_buffer(self.indices16.buffer.slice(..), u16s);
            }
            if self.first_instance {
                rp.multi_draw_indexed_indirect(
                    &self.args.buffer,
                    u64::from(start) * ARGS_SIZE,
                    count,
                );
            } else {
                // D85: each batch's region start comes from a uniform.
                for b in start..start + count {
                    #[allow(clippy::cast_possible_truncation, reason = "a few hundred batches")]
                    let offset = (u64::from(b) * self.region_align) as u32;
                    rp.set_bind_group(0, group, &[offset]);
                    rp.draw_indexed_indirect(&self.args.buffer, u64::from(b) * ARGS_SIZE);
                }
            }
        }
    }
}

fn entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

/// Sums the draw arguments the cull pass wrote.
fn stats_of(bytes: &[u8], instances: u32) -> MeshStats {
    let mut stats = MeshStats {
        instances,
        ..MeshStats::default()
    };
    for args in bytes.as_chunks::<{ size_of::<DrawArgs>() }>().0 {
        let args: DrawArgs = bytemuck::pod_read_unaligned(args);
        stats.batches += 1;
        stats.visible += args.instance_count;
        stats.triangles += u64::from(args.instance_count) * u64::from(args.index_count / 3);
    }
    stats
}

/// Copies `bytes` (a multiple of 4 long) into `buffer` through the frame's
/// staging belt: one block, built in normal memory first (D75).
fn write(
    upload: &mut wgpu::CommandEncoder,
    belt: &mut wgpu::util::StagingBelt,
    buffer: &wgpu::Buffer,
    offset: u64,
    bytes: &[u8],
) {
    if let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) {
        belt.write_buffer(upload, buffer, offset, size)
            .copy_from_slice(bytes);
    }
}

fn cull_pipeline(
    gpu: &Gpu,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
) -> wgpu::ComputePipeline {
    gpu.device
        .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("mesh cull"),
            layout: Some(layout),
            module,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        })
}

/// One draw pipeline per material class (`Material::class`): opaque or
/// alpha-tested (`fs_mask`), backs culled or drawn.
fn draw_pipelines(
    gpu: &Gpu,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: TargetFormat,
) -> [wgpu::RenderPipeline; CLASSES] {
    std::array::from_fn(|class| {
        let mask = class & 1 != 0;
        let double_sided = class & 2 != 0;
        gpu.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("mesh"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x3, // position
                            1 => Snorm16x2, // octahedral normal
                            2 => Float32x2, // uv
                        ],
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(if mask { "fs_mask" } else { "fs_main" }),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: format.color,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    // Counter-clockwise is the front; backs aren't drawn
                    // unless the material is two-sided.
                    cull_mode: if double_sided {
                        None
                    } else {
                        Some(wgpu::Face::Back)
                    },
                    ..Default::default()
                },
                depth_stencil: format.depth_state(DepthUse::TestAndWrite),
                multisample: format.multisample(),
                multiview_mask: None,
                cache: None,
            })
    })
}
