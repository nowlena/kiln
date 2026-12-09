//! [`MeshRenderer`]: meshes on the GPU, instances culled by a compute pass
//! and drawn with indirect draws (D74–D77, D81, D83–D85).

use crate::frame::{FrameEncoder, Pass};
use crate::instances::{Instance, Instances};
use crate::mesh::{MeshData, MeshHandle, Vertex};
use crate::ranges::Ranges;
use crate::shader::{self, ShaderFile, shader_file};
use crate::{DepthUse, Gpu, TargetFormat};
use kiln_alloc::Scope;
use kiln_core::Pool;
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
    pad: u32,
}

/// A mesh slot nothing is drawn for (no generation is 0).
const NO_BATCH: BatchRaw = BatchRaw {
    center: [0.0; 3],
    radius: -1.0,
    first: 0,
    args: 0,
    generation: 0,
    pad: 0,
};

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
    pad: [u32; 3],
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
/// It holds the meshes (in shared GPU buffers, D76) and a GPU copy of an
/// [`Instances`] store. A frame is two calls (D81):
/// [`prepare`](MeshRenderer::prepare) before the scene pass opens (sends
/// what changed, and has the GPU work out which instances the camera can
/// see), then [`draw`](MeshRenderer::draw) inside it (one indirect draw
/// per kind of index, however many instances there are).
///
/// ```no_run
/// # use kiln_render::*;
/// # use kiln_math::*;
/// # fn f(gpu: &Gpu, scene: &SceneTargets, frame: &mut FrameEncoder<'_>, view_proj: &Mat4) {
/// // Once (and again after a lost GPU):
/// let mut meshes = MeshRenderer::new(gpu, scene.format());
/// let cube = meshes.add_mesh(gpu, &MeshData::cube());
/// let mut instances = Instances::with_capacity(1000);
/// instances.add(cube, Instance::new(Vec3::new(0.0, 0.5, -4.0)));
///
/// // Each frame:
/// meshes.prepare(frame, &mut instances, view_proj);
/// let mut pass = frame.pass(scene.target(), Some(LinearRgba::BLACK), "scene");
/// meshes.draw(&mut pass);
/// # }
/// ```
///
/// After a lost GPU, make a new renderer and add the meshes again, in the
/// same order: the handles come out the same, and the `Instances` store
/// (plain memory) is sent again whole (D83).
pub struct MeshRenderer {
    format: TargetFormat,
    /// Indirect draws may start at any instance (D74). Without it: one
    /// draw per batch, its region's start in a uniform (D85).
    first_instance: bool,

    // The meshes.
    pool: Pool<()>,
    /// By mesh slot.
    entries: Vec<MeshEntry>,
    vertex_ranges: Ranges,
    index16_ranges: Ranges,
    index32_ranges: Ranges,
    vertices: Buf,
    indices16: Buf,
    indices32: Buf,
    scratch16: Vec<u16>,
    meshes_changed: bool,

    // The GPU's copy of the instances.
    instances: Buf,
    mesh_of: Buf,
    visible: Buf,
    /// The store the copy is of, and how many of its slots are uploaded.
    synced: Option<u64>,

    // Batches: one per mesh that has instances, `u16` meshes first.
    batches: Buf,
    args: Buf,
    regions: Buf,
    region_align: u64,
    batches_cpu: Vec<BatchRaw>,
    args_cpu: Vec<DrawArgs>,
    regions_cpu: Vec<u8>,
    draws16: u32,

    cull_uniform: wgpu::Buffer,
    view_uniform: wgpu::Buffer,
    light: Light,

    cull_shader: ShaderFile,
    cull_pipeline: wgpu::ComputePipeline,
    cull_layout: wgpu::BindGroupLayout,
    cull_pipeline_layout: wgpu::PipelineLayout,
    draw_shader: ShaderFile,
    draw_pipeline: wgpu::RenderPipeline,
    draw_layout: wgpu::BindGroupLayout,
    draw_pipeline_layout: wgpu::PipelineLayout,
    /// Rebuilt when a buffer they name is replaced.
    groups: Option<(wgpu::BindGroup, wgpu::BindGroup)>,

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
            .field("meshes", &self.pool.len())
            .field("first_instance", &self.first_instance)
            .finish_non_exhaustive()
    }
}

const STORAGE: wgpu::BufferUsages = wgpu::BufferUsages::STORAGE;

impl MeshRenderer {
    /// A renderer for passes of `format` (the scene's:
    /// [`SceneTargets::format`](crate::SceneTargets::format)). Its buffers
    /// start small and grow.
    #[must_use]
    pub fn new(gpu: &Gpu, format: TargetFormat) -> MeshRenderer {
        let cull_shader = shader_file!("cull.wgsl");
        let draw_shader = shader_file!("mesh.wgsl");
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
        let cull_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mesh cull"),
            entries: &[
                buffer_entry(0, compute, uniform, false, size_of::<CullRaw>() as u64),
                buffer_entry(1, compute, read, false, 0),
                buffer_entry(2, compute, read, false, 0),
                buffer_entry(3, compute, read, false, 0),
                buffer_entry(4, compute, write, false, 0),
                buffer_entry(5, compute, write, false, 0),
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
        let draw_pipeline_layout = layout("mesh draw", &draw_layout);
        let cull_pipeline = shader::initial(gpu, &cull_shader, |m| {
            cull_pipeline(gpu, &cull_pipeline_layout, m)
        });
        let draw_pipeline = shader::initial(gpu, &draw_shader, |m| {
            draw_pipeline(gpu, &draw_pipeline_layout, m, format)
        });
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
            pool: Pool::new(),
            entries: Vec::new(),
            vertex_ranges: Ranges::default(),
            index16_ranges: Ranges::default(),
            index32_ranges: Ranges::default(),
            vertices: Buf::new(gpu, "mesh vertices", wgpu::BufferUsages::VERTEX, 1 << 16),
            indices16: Buf::new(gpu, "mesh indices u16", wgpu::BufferUsages::INDEX, 1 << 14),
            indices32: Buf::new(gpu, "mesh indices u32", wgpu::BufferUsages::INDEX, 64),
            scratch16: Vec::new(),
            meshes_changed: true,
            instances: Buf::new(gpu, "mesh instances", STORAGE, 1 << 16),
            mesh_of: Buf::new(gpu, "mesh instance meshes", STORAGE, 1 << 12),
            visible: Buf::new(gpu, "mesh visible list", STORAGE, 1 << 12),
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
            draws16: 0,
            cull_uniform: small("mesh cull uniform", size_of::<CullRaw>() as u64),
            view_uniform: small("mesh view uniform", size_of::<ViewRaw>() as u64),
            light: Light::default(),
            cull_shader,
            cull_pipeline,
            cull_layout,
            cull_pipeline_layout,
            draw_shader,
            draw_pipeline,
            draw_layout,
            draw_pipeline_layout,
            groups: None,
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

    /// How many meshes it holds.
    #[must_use]
    pub fn mesh_count(&self) -> usize {
        self.pool.len()
    }

    /// Copies a mesh to the GPU and returns its handle. `mesh` can be
    /// dropped or reused afterwards. Works while the game runs: generated
    /// terrain goes the same way as a built-in cube (D76).
    ///
    /// # Panics
    /// If the indices aren't whole triangles, or name a vertex that
    /// doesn't exist.
    pub fn add_mesh(&mut self, gpu: &Gpu, mesh: &MeshData) -> MeshHandle {
        let entry = self.upload(gpu, mesh);
        let handle = self.pool.insert(());
        let slot = handle.index() as usize;
        if slot == self.entries.len() {
            self.entries.push(entry);
        } else {
            self.entries[slot] = entry;
        }
        self.meshes_changed = true;
        handle.cast()
    }

    /// Swaps a mesh's geometry for `mesh`, keeping its handle, so every
    /// instance of it changes shape. `false` (and nothing changes) if the
    /// handle is stale.
    ///
    /// # Panics
    /// As [`add_mesh`](MeshRenderer::add_mesh).
    pub fn replace_mesh(&mut self, gpu: &Gpu, handle: MeshHandle, mesh: &MeshData) -> bool {
        if !self.pool.contains(handle.cast()) {
            return false;
        }
        let slot = handle.index() as usize;
        self.release(self.entries[slot]);
        self.entries[slot] = self.upload(gpu, mesh);
        self.meshes_changed = true;
        true
    }

    /// Forgets a mesh and frees its room in the buffers. Its instances
    /// stop being drawn; remove them too, or a later mesh that takes over
    /// the slot may not show for them either. `false` if the handle was
    /// already stale.
    pub fn remove_mesh(&mut self, handle: MeshHandle) -> bool {
        if self.pool.remove(handle.cast()).is_none() {
            return false;
        }
        let slot = handle.index() as usize;
        self.release(self.entries[slot]);
        self.entries[slot] = MeshEntry::default();
        self.meshes_changed = true;
        true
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
    fn upload(&mut self, gpu: &Gpu, mesh: &MeshData) -> MeshEntry {
        let vertex_count =
            u32::try_from(mesh.vertices.len()).expect("a mesh has under 2^32 vertices");
        let index_count = u32::try_from(mesh.indices.len()).expect("a mesh has under 2^32 indices");
        assert!(
            index_count.is_multiple_of(3),
            "a mesh's indices come in threes (triangles)"
        );
        assert!(
            mesh.indices.iter().all(|&i| i < vertex_count),
            "a mesh index names a vertex that doesn't exist"
        );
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
        }
    }

    /// One batch per mesh that has instances: where its region of the
    /// visible list starts, and its indirect draw arguments. `u16` meshes
    /// first, then `u32` ones, so each kind is one multi-draw (D76, D77).
    fn rebuild_batches(&mut self, instances: &Instances) {
        let per_mesh = instances.per_mesh();
        self.batches_cpu.clear();
        self.batches_cpu.resize(self.entries.len(), NO_BATCH);
        self.args_cpu.clear();
        self.regions_cpu.clear();
        let mut first = 0u32;
        for wide in [false, true] {
            for (slot, e) in self.entries.iter().enumerate() {
                #[allow(clippy::cast_possible_truncation, reason = "the pool's u32 slots")]
                let Some(handle) = self.pool.handle_at(slot as u32) else {
                    continue;
                };
                // Counts every instance naming the slot, including any
                // added for an earlier mesh there: the region may be a
                // little big, never too small. The cull skips those by
                // generation (D79).
                let count = per_mesh.get(slot).copied().unwrap_or(0);
                if e.wide != wide || count == 0 || e.index_count == 0 {
                    continue;
                }
                #[allow(clippy::cast_possible_truncation, reason = "fewer batches than meshes")]
                let args = self.args_cpu.len() as u32;
                self.batches_cpu[slot] = BatchRaw {
                    center: [e.center.x, e.center.y, e.center.z],
                    radius: e.radius,
                    first,
                    args,
                    generation: handle.generation(),
                    pad: 0,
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
            if !wide {
                #[allow(clippy::cast_possible_truncation, reason = "fewer batches than meshes")]
                let n = self.args_cpu.len() as u32;
                self.draws16 = n;
            }
        }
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
    /// A store is drawn by one renderer: `prepare` takes its list of
    /// changes. Given another store (or a store another renderer drew), it
    /// sends that store whole.
    ///
    /// Allocates nothing once its buffers have grown to the scene's size
    /// (wgpu's own allocations aside, D22).
    ///
    /// # Panics
    /// If there are more instance slots than the GPU can cull in one pass
    /// (4 million on most).
    pub fn prepare(
        &mut self,
        frame: &mut FrameEncoder<'_>,
        instances: &mut Instances,
        view_proj: &Mat4,
    ) {
        zone!("render::meshes::prepare");
        let frame_id = frame.id();
        let (gpu, _, _) = frame.uploads();
        shader::reload(gpu, &mut self.cull_shader, &mut self.cull_pipeline, |m| {
            cull_pipeline(gpu, &self.cull_pipeline_layout, m)
        });
        shader::reload(gpu, &mut self.draw_shader, &mut self.draw_pipeline, |m| {
            draw_pipeline(gpu, &self.draw_pipeline_layout, m, self.format)
        });
        let _scope = kiln_alloc::enter(Scope::Renderer);
        self.poll_readback();

        // 1. The instance buffers: big enough, then whatever changed.
        let slots = instances.slots();
        let slot_count = u32::try_from(slots).expect("under 2^32 instance slots");
        let groups = slot_count.div_ceil(64);
        assert!(
            groups <= gpu.device.limits().max_compute_workgroups_per_dimension,
            "too many instances for one cull pass"
        );
        let record = size_of::<Instance>() as u64;
        let mut regrown = self.instances.ensure(gpu, slots as u64 * record, 0);
        regrown |= self.mesh_of.ensure(gpu, slots as u64 * 8, 0);
        regrown |= self.visible.ensure(gpu, slots as u64 * 4, 0);
        let resync = regrown || self.synced != Some(instances.id());
        self.synced = Some(instances.id());
        let counts_changed = instances.take_counts_changed();
        if resync || counts_changed || self.meshes_changed {
            self.meshes_changed = false;
            self.rebuild_batches(instances);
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
        {
            let (_, upload, belt) = frame.uploads();
            let (records, dirty_records, meshes, dirty_meshes) = instances.sync_parts();
            let records: &[u8] = bytemuck::cast_slice(records);
            let meshes: &[u8] = bytemuck::cast_slice(meshes);
            let mut sent = 0u64;
            if resync {
                // A new store, a new renderer (after a lost GPU, D83) or
                // new buffers: everything.
                dirty_records.drain_runs(slots, |_| {});
                dirty_meshes.drain_runs(slots, |_| {});
                write(upload, belt, &self.instances.buffer, 0, records);
                write(upload, belt, &self.mesh_of.buffer, 0, meshes);
                sent = records.len() as u64;
            } else {
                dirty_records.drain_runs(slots, |run| {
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
                dirty_meshes.drain_runs(slots, |run| {
                    let bytes = &meshes[run.start * 8..run.end * 8];
                    write(
                        upload,
                        belt,
                        &self.mesh_of.buffer,
                        run.start as u64 * 8,
                        bytes,
                    );
                });
            }
            counter!("mesh upload KB", sent / 1024);
        }

        // 2. This frame's draw arguments (every count back to 0), the
        // camera and the light.
        let frustum = Frustum::from_view_proj(view_proj);
        let cull = CullRaw {
            planes: frustum.planes.map(|p| [p.x, p.y, p.z, p.w]),
            count: slot_count,
            pad: [0; 3],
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
            ],
        });
        let draw = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh draw"),
            layout: &self.draw_layout,
            entries: &[
                entry(0, &self.view_uniform),
                entry(1, &self.instances.buffer),
                entry(2, &self.visible.buffer),
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.regions.buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(16),
                    }),
                },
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
        let Some((_, group)) = self.groups.as_ref() else {
            return;
        };
        #[allow(clippy::cast_possible_truncation, reason = "fewer batches than meshes")]
        let draws = self.args_cpu.len() as u32;
        let draws16 = self.draws16;
        let u16s = wgpu::IndexFormat::Uint16;
        let u32s = wgpu::IndexFormat::Uint32;
        if self.first_instance {
            pass.count_draw(0);
            if draws16 > 0 && draws > draws16 {
                pass.count_draw(0);
            }
        } else {
            for _ in 0..draws {
                pass.count_draw(0);
            }
        }
        let rp = pass.rp();
        rp.set_pipeline(&self.draw_pipeline);
        rp.set_vertex_buffer(0, self.vertices.buffer.slice(..));
        if self.first_instance {
            rp.set_bind_group(0, group, &[0]);
            if draws16 > 0 {
                rp.set_index_buffer(self.indices16.buffer.slice(..), u16s);
                rp.multi_draw_indexed_indirect(&self.args.buffer, 0, draws16);
            }
            if draws > draws16 {
                rp.set_index_buffer(self.indices32.buffer.slice(..), u32s);
                rp.multi_draw_indexed_indirect(
                    &self.args.buffer,
                    u64::from(draws16) * ARGS_SIZE,
                    draws - draws16,
                );
            }
        } else {
            // D85: each batch's region start comes from a uniform.
            for i in 0..draws {
                if i == 0 && draws16 > 0 {
                    rp.set_index_buffer(self.indices16.buffer.slice(..), u16s);
                }
                if i == draws16 {
                    rp.set_index_buffer(self.indices32.buffer.slice(..), u32s);
                }
                #[allow(clippy::cast_possible_truncation, reason = "a few hundred batches")]
                let offset = (u64::from(i) * self.region_align) as u32;
                rp.set_bind_group(0, group, &[offset]);
                rp.draw_indexed_indirect(&self.args.buffer, u64::from(i) * ARGS_SIZE);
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

fn draw_pipeline(
    gpu: &Gpu,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: TargetFormat,
) -> wgpu::RenderPipeline {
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
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: format.color,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                // Counter-clockwise is the front; backs aren't drawn.
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: format.depth_state(DepthUse::TestAndWrite),
            multisample: format.multisample(),
            multiview_mask: None,
            cache: None,
        })
}
