//! kiln-assets: the asset store (Phase 11; docs/DECISIONS.md D99–D106).
//!
//! A game asks for assets by [`Name`] and gets a handle back at once; one
//! loader thread reads the baked files ([`kiln-bake`] makes them), checks
//! them, and hands them to the main thread, which installs them at a frame
//! boundary within a per-frame upload budget (D102). Until an asset
//! arrives its handle draws a placeholder: grey for textures and
//! materials, nothing for meshes. One that fails draws as magenta (a
//! checker texture, a magenta cube for a mesh or model) and is listed in
//! [`problems`](Assets::problems) for the overlay (D106).
//!
//! In development the baked files are loose in a folder and the baker's
//! `--watch` mode rewrites them as sources are saved; the loader watches
//! the baker's journal and reloads what changed, swapping the new data in
//! behind the same handle (D105). A shipped game reads one pack file
//! instead (D99).
//!
//! ```no_run
//! use kiln_assets::{Assets, Name};
//! use kiln_core::name;
//! # fn f(gpu: &kiln_render::Gpu) -> Result<(), String> {
//! let mut assets = Assets::open("baked".as_ref())?;
//! // Requests return at once; the loader thread does the reading.
//! let ship = assets.load_model(name!("models/ship.gltf"));
//! // In `setup_gpu`, and again after a lost GPU (textures are re-read).
//! assets.setup_gpu(gpu);
//! // Each frame, in `render`: install what arrived, then draw with
//! // `assets.stores()` (the meshes, materials and textures) and place
//! // `assets.parts(ship)` as instances.
//! # Ok(()) }
//! ```
//!
//! **Simulation data** (levels, tuning tables) must be fully loaded before
//! the first tick that reads it, or replays could differ (D106): call
//! [`wait`](Assets::wait) after asking for it.
//!
//! Handles are `Copy` and not counted: an asset stays until it is
//! unloaded, by name or by [`Group`]. An asset loaded as another's
//! dependency (a material's texture) joins the group that asked first.
//!
//! [`kiln-bake`]: ../kiln_bake/index.html

mod loader;

use kiln_alloc::Scope;
pub use kiln_audio::{Sound, Sounds};
pub use kiln_core::Name;
use kiln_core::{Handle, Pool};
pub use kiln_format::AssetKind;
use kiln_format::material::MaterialInfo;
pub use kiln_format::scene::SceneView;
use kiln_math::{LinearRgba, Quat, Vec3};
use kiln_render::{
    FrameEncoder, Gpu, Instance, Material, MaterialHandle, Materials, MeshData, MeshHandle, Meshes,
    SamplerKey, TextureHandle, Textures,
};
use kiln_trace::zone;
use loader::{Ahead, FromLoader, Payload, Source, ToLoader};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;

/// The most texture bytes copied to the GPU in one frame: 8 MB (D107;
/// D102 guessed 32 MB, which measured a 1–29 ms frame at 144 Hz). A
/// texture bigger than this still goes, alone. A loading screen may raise
/// it ([`Assets::set_upload_budget`]).
pub const FRAME_UPLOAD_BUDGET: u64 = 8 << 20;

/// A model in an [`Assets`] store. The type itself is only a label for
/// [`ModelHandle`].
#[derive(Debug)]
pub struct ModelTag {
    _private: (),
}

/// Refers to a model: a list of [`Part`]s.
pub type ModelHandle = Handle<ModelTag>;

/// A data file in an [`Assets`] store. The type itself is only a label for
/// [`DataHandle`].
#[derive(Debug)]
pub struct DataTag {
    _private: (),
}

/// Refers to a data file: bytes the game reads itself (levels, tables).
pub type DataHandle = Handle<DataTag>;

/// A scene in an [`Assets`] store. The type itself is only a label for
/// [`SceneHandle`].
#[derive(Debug)]
pub struct SceneTag {
    _private: (),
}

/// Refers to a scene: things to spawn (D113), handed to the game's
/// spawners (`kiln_world::Spawners`).
pub type SceneHandle = Handle<SceneTag>;

/// A collision level in an [`Assets`] store. The type itself is only a
/// label for [`LevelHandle`].
#[derive(Debug)]
pub struct LevelTag {
    _private: (),
}

/// Refers to a collision level (`kiln_physics::Level`, D117): a glTF's
/// collision triangles, baked as `<file>.gltf#level`.
pub type LevelHandle = Handle<LevelTag>;

/// Refers to a sound in [`Assets::sounds`] (D126): give it to
/// `ctx.audio.play`. Silent until loaded, or if it failed.
pub type SoundHandle = Handle<Sound>;

/// A set of assets unloaded together: a level's, say. Assets asked for
/// join the store's current group ([`Assets::set_group`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Group(pub u16);

impl Group {
    /// The group assets join unless the game picks another.
    pub const DEFAULT: Group = Group(0);
}

/// Where an asset is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Asked for; drawing its placeholder.
    Loading,
    /// Arrived (on the GPU, for a texture).
    Ready,
    /// Failed to load: drawing its error placeholder, and listed in
    /// [`Assets::problems`].
    Failed,
}

/// One mesh of a model, placed in the model's space (the source's node
/// hierarchy, flattened by the baker).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    /// The mesh; it carries its own material.
    pub mesh: MeshHandle,
    /// Where it sits in the model.
    pub translation: Vec3,
    /// How it is turned in the model.
    pub rotation: Quat,
    /// How it is scaled in the model.
    pub scale: Vec3,
}

impl Part {
    /// The instance that draws this part of a model placed at `position`,
    /// turned by `rotation` and scaled by `scale`. (A part turned inside a
    /// model scaled unevenly comes out as if scaled along its own axes:
    /// instances carry no shear.)
    #[must_use]
    pub fn place(&self, position: Vec3, rotation: Quat, scale: Vec3) -> Instance {
        let t = self.translation;
        let scaled = Vec3::new(t.x * scale.x, t.y * scale.y, t.z * scale.z);
        let s = self.scale;
        Instance::new(position + rotation.mul_vec3(scaled))
            .with_rotation(rotation * self.rotation)
            .with_scale(Vec3::new(s.x * scale.x, s.y * scale.y, s.z * scale.z))
    }
}

/// An asset that failed to load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetError {
    /// The asset asked for.
    pub name: Name,
    /// What it was asked for as.
    pub kind: AssetKind,
    /// What went wrong.
    pub message: String,
}

/// Counts for the overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssetStats {
    /// Assets asked for and not arrived.
    pub loading: u32,
    /// Assets arrived.
    pub ready: u32,
    /// Assets that failed.
    pub failed: u32,
    /// Texture bytes copied to the GPU in the last [`Assets::update`].
    pub uploaded: u64,
    /// Texture bytes on the GPU.
    pub gpu_bytes: u64,
    /// Mesh and data bytes held in memory (meshes also have a GPU copy
    /// in each renderer).
    pub cpu_bytes: u64,
    /// Arrivals held for later frames by the upload budget.
    pub held: u32,
}

/// What a mesh renderer draws with: [`MeshRenderer::prepare`] takes these
/// three.
///
/// [`MeshRenderer::prepare`]: kiln_render::MeshRenderer::prepare
#[derive(Debug)]
pub struct Stores<'a> {
    /// Every mesh: loaded ones, and any the game added itself.
    pub meshes: &'a Meshes,
    /// Every material.
    pub materials: &'a Materials,
    /// Every texture, on the GPU.
    pub textures: &'a mut Textures,
}

/// One asset asked for.
#[derive(Clone, Copy, Debug)]
struct Entry {
    name: Name,
    kind: AssetKind,
    /// The handle's bits (each kind's own handle type).
    handle: u64,
    group: Group,
    state: State,
    /// Bytes it holds: on the GPU for a texture, in memory otherwise.
    bytes: u64,
}

#[derive(Debug, Clone)]
struct Model {
    parts: Vec<Part>,
    version: u64,
}

#[derive(Debug, Clone)]
struct Data {
    bytes: Vec<u8>,
    version: u64,
}

struct LevelEntry {
    level: kiln_physics::Level,
    version: u64,
}

#[derive(Debug, Clone)]
struct SceneEntry {
    scene: kiln_format::scene::Scene,
    version: u64,
}

/// The asset store: see the [crate docs](crate).
///
/// Owns the game's [`Meshes`] and [`Materials`] (plain memory, kept
/// through a lost GPU, D90) and the GPU's [`Textures`]. A game may add its
/// own meshes and materials to them ([`meshes_mut`](Assets::meshes_mut)).
pub struct Assets {
    meshes: Meshes,
    materials: Materials,
    textures: Option<Textures>,
    texture_ids: Pool<Name>,
    models: Pool<Model>,
    data: Pool<Data>,
    scenes: Pool<SceneEntry>,
    levels: Pool<LevelEntry>,
    /// Sounds: loaded ones and the game's own. The runtime sends their
    /// changes to the audio thread (`Game::sounds`).
    sounds: Sounds,
    /// Sorted by (name, kind).
    entries: Vec<Entry>,
    to_loader: Option<Sender<ToLoader>>,
    from_loader: Option<Receiver<FromLoader>>,
    thread: Option<JoinHandle<()>>,
    /// Arrivals waiting: over the frame's budget, or textures that came
    /// during [`wait`](Assets::wait).
    held: VecDeque<FromLoader>,
    group: Group,
    budget: u64,
    /// Texture bytes the loader is ahead by, and its limit (twice the
    /// budget).
    ahead: Arc<Ahead>,
    uploaded: u64,
    errors: Vec<AssetError>,
    bake_errors: Vec<String>,
    /// The baker's labels, sorted by name.
    labels: Vec<(Name, String)>,
    problems: String,
    problems_dirty: bool,
    error_material: MaterialHandle,
    error_mesh: MeshHandle,
    changes: u64,
    /// Why there is no loader, if there isn't.
    no_source: Option<String>,
}

impl std::fmt::Debug for Assets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Assets")
            .field("entries", &self.entries.len())
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Default for Assets {
    fn default() -> Assets {
        Assets::new()
    }
}

/// What a material looks like while it loads (D106).
fn loading_material() -> Material {
    Material::color(LinearRgba::rgb(0.5, 0.5, 0.5))
}

/// What a failed material looks like: magenta, glowing a little so it
/// shows in the dark (D106).
fn error_material() -> Material {
    Material {
        emissive: LinearRgba::rgb(0.4, 0.0, 0.4),
        ..Material::color(LinearRgba::rgb(1.0, 0.0, 1.0))
    }
}

impl Assets {
    /// A store with nowhere to load from: every load fails ("no asset
    /// folder"). For a game whose meshes are all its own.
    #[must_use]
    pub fn new() -> Assets {
        let mut assets = Assets::with_parts(None, None, None);
        assets.no_source = Some("no asset folder or pack was given".into());
        assets
    }

    /// A store loading from `path`: a folder of baked files (development;
    /// changed files are reloaded, D105) or a pack (D99). Starts the
    /// loader thread.
    ///
    /// # Errors
    /// The path can't be opened, or isn't a folder or a pack.
    pub fn open(path: &Path) -> Result<Assets, String> {
        let _scope = kiln_alloc::enter(Scope::Assets);
        let source = Source::open(path)?;
        let (to_loader, from_main) = std::sync::mpsc::channel();
        let (to_main, from_loader) = std::sync::mpsc::channel();
        let ahead = Arc::new(Ahead::default());
        let theirs = Arc::clone(&ahead);
        let thread = std::thread::Builder::new()
            .name("kiln assets".into())
            .spawn(move || {
                kiln_trace::set_thread_name("assets");
                loader::run(source, theirs, &from_main, to_main);
            })
            .map_err(|e| format!("can't start the loader thread: {e}"))?;
        let mut assets = Assets::with_parts(Some(to_loader), Some(from_loader), Some(thread));
        assets.ahead = ahead;
        assets.set_upload_budget(FRAME_UPLOAD_BUDGET);
        Ok(assets)
    }

    /// A store from `KILN_ASSETS` (a baked folder or a pack), else from
    /// `default` if given and present, else [`Assets::new`]'s empty store.
    ///
    /// # Errors
    /// The path named can't be opened.
    pub fn from_env(default: Option<&Path>) -> Result<Assets, String> {
        match std::env::var_os("KILN_ASSETS") {
            Some(p) => Assets::open(Path::new(&p)),
            None => match default {
                Some(d) if d.exists() => Assets::open(d),
                _ => Ok(Assets::new()),
            },
        }
    }

    fn with_parts(
        to_loader: Option<Sender<ToLoader>>,
        from_loader: Option<Receiver<FromLoader>>,
        thread: Option<JoinHandle<()>>,
    ) -> Assets {
        let mut materials = Materials::new();
        let mut meshes = Meshes::new();
        let error_material = materials.add(error_material());
        let error_mesh = meshes.add_with_material(MeshData::cube(), Some(error_material));
        Assets {
            meshes,
            materials,
            textures: None,
            texture_ids: Pool::new(),
            models: Pool::new(),
            data: Pool::new(),
            scenes: Pool::new(),
            levels: Pool::new(),
            sounds: Sounds::new(),
            entries: Vec::new(),
            to_loader,
            from_loader,
            thread,
            held: VecDeque::with_capacity(16),
            group: Group::DEFAULT,
            budget: FRAME_UPLOAD_BUDGET,
            ahead: Arc::new(Ahead::default()),
            uploaded: 0,
            errors: Vec::new(),
            bake_errors: Vec::new(),
            labels: Vec::new(),
            problems: String::new(),
            problems_dirty: false,
            error_material,
            error_mesh,
            changes: 0,
            no_source: None,
        }
    }

    /// Makes the GPU side: the texture array, and a texture maker for the
    /// loader thread. Call it from the game's `setup_gpu`. After a lost
    /// GPU every texture is read from disk again (D106); meshes and
    /// materials are kept (renderers send them whole).
    pub fn setup_gpu(&mut self, gpu: &Gpu) {
        let _scope = kiln_alloc::enter(Scope::Assets);
        let again = self.textures.is_some();
        let mut textures = Textures::new(gpu);
        // The new maker first: the loader handles messages in order.
        self.send(ToLoader::Gpu(gpu.texture_loader()));
        for i in 0..self.entries.len() {
            let e = self.entries[i];
            if e.kind != AssetKind::Texture {
                continue;
            }
            let h = TextureHandle::from_bits(e.handle).expect("a stored handle");
            if again && self.no_source.is_none() {
                self.entries[i].state = State::Loading;
                self.send(ToLoader::Load {
                    name: e.name,
                    kind: e.kind,
                });
            }
            if self.entries[i].state == State::Failed {
                textures.set_failed(h);
            } else {
                textures.set_loading(h);
            }
        }
        if again {
            // Textures from the old GPU are dropped as they come.
            self.held.retain(|m| {
                !matches!(
                    m,
                    FromLoader::Arrived {
                        kind: AssetKind::Texture,
                        ..
                    }
                )
            });
        }
        self.textures = Some(textures);
    }

    /// Sets the group later requests join (and the dependencies they
    /// bring), until set again.
    pub fn set_group(&mut self, group: Group) {
        self.group = group;
    }

    /// The group requests join now.
    #[must_use]
    pub fn group(&self) -> Group {
        self.group
    }

    /// Sets the per-frame texture upload budget in bytes
    /// ([`FRAME_UPLOAD_BUDGET`] to start). The loader thread prepares at
    /// most twice this ahead of the frames (D107).
    pub fn set_upload_budget(&mut self, bytes: u64) {
        self.budget = bytes.max(1);
        self.ahead
            .limit
            .store(self.budget.saturating_mul(2), Ordering::Relaxed);
    }

    /// Asks for a texture. Draws grey until it arrives (D106).
    pub fn load_texture(&mut self, name: Name) -> TextureHandle {
        if let Some(i) = self.index(name, AssetKind::Texture) {
            return TextureHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h: TextureHandle = self.texture_ids.insert(name).cast();
        if let Some(t) = &mut self.textures {
            t.set_loading(h);
        }
        self.request(name, AssetKind::Texture, h.to_bits());
        h
    }

    /// Asks for a mesh. Draws nothing until it arrives; it brings its
    /// material.
    pub fn load_mesh(&mut self, name: Name) -> MeshHandle {
        if let Some(i) = self.index(name, AssetKind::Mesh) {
            return MeshHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h = self.meshes.add(MeshData::new());
        self.request(name, AssetKind::Mesh, h.to_bits());
        h
    }

    /// Asks for a material. Grey until it arrives; it brings its
    /// textures.
    pub fn load_material(&mut self, name: Name) -> MaterialHandle {
        if let Some(i) = self.index(name, AssetKind::Material) {
            return MaterialHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h = self.materials.add(loading_material());
        self.request(name, AssetKind::Material, h.to_bits());
        h
    }

    /// Asks for a model (a baked glTF scene). No parts until it arrives;
    /// it brings its meshes.
    pub fn load_model(&mut self, name: Name) -> ModelHandle {
        if let Some(i) = self.index(name, AssetKind::Model) {
            return ModelHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h: ModelHandle = self
            .models
            .insert(Model {
                parts: Vec::new(),
                version: 0,
            })
            .cast();
        self.request(name, AssetKind::Model, h.to_bits());
        h
    }

    /// Asks for a data file. If the simulation reads it, [`wait`]
    /// before the first tick that does (D106).
    ///
    /// [`wait`]: Assets::wait
    pub fn load_data(&mut self, name: Name) -> DataHandle {
        if let Some(i) = self.index(name, AssetKind::Data) {
            return DataHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h: DataHandle = self
            .data
            .insert(Data {
                bytes: Vec::new(),
                version: 0,
            })
            .cast();
        self.request(name, AssetKind::Data, h.to_bits());
        h
    }

    /// Asks for a scene: things to spawn (D113). The models its records
    /// name are asked for when it arrives. Scenes are simulation data:
    /// [`wait`] before the first tick that spawns from one (D106).
    ///
    /// [`wait`]: Assets::wait
    pub fn load_scene(&mut self, name: Name) -> SceneHandle {
        if let Some(i) = self.index(name, AssetKind::Scene) {
            return SceneHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h: SceneHandle = self
            .scenes
            .insert(SceneEntry {
                scene: kiln_format::scene::Scene::default(),
                version: 0,
            })
            .cast();
        self.request(name, AssetKind::Scene, h.to_bits());
        h
    }

    /// Asks for a collision level (D117), baked from a glTF's collision
    /// triangles: name it `<file>.gltf#level`. Levels are simulation
    /// data: [`wait`] before the first tick that moves against one
    /// (D106); a changed file arrives as a new
    /// [`level_version`](Assets::level_version), to apply at a reset.
    ///
    /// [`wait`]: Assets::wait
    pub fn load_level(&mut self, name: Name) -> LevelHandle {
        if let Some(i) = self.index(name, AssetKind::Level) {
            return LevelHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h: LevelHandle = self
            .levels
            .insert(LevelEntry {
                level: kiln_physics::Level::default(),
                version: 0,
            })
            .cast();
        self.request(name, AssetKind::Level, h.to_bits());
        h
    }

    /// Asks for a sound (D126): a `.wav`, `.flac`, `.ogg` or `.mp3` the
    /// baker made 48 kHz PCM or QOA. The handle plays at once: silently
    /// until the sound arrives (a few ms from a local disk). A changed
    /// file arrives again: the voices playing the old version stop, the
    /// next plays use the new one. Its [`SoundSettings`] (volume, instance
    /// limit, distances) are kept through reloads: set them with
    /// [`sounds_mut`](Assets::sounds_mut).
    ///
    /// [`SoundSettings`]: kiln_audio::SoundSettings
    pub fn load_sound(&mut self, name: Name) -> SoundHandle {
        if let Some(i) = self.index(name, AssetKind::Sound) {
            return SoundHandle::from_bits(self.entries[i].handle).expect("a stored handle");
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        let h = self.sounds.reserve();
        self.request(name, AssetKind::Sound, h.to_bits());
        h
    }

    fn index(&self, name: Name, kind: AssetKind) -> Option<usize> {
        self.entries
            .binary_search_by(|e| (e.name, e.kind).cmp(&(name, kind)))
            .ok()
    }

    fn send(&self, msg: ToLoader) {
        if let Some(tx) = &self.to_loader {
            // A loader that stopped: requests stay loading, `wait` returns.
            let _ = tx.send(msg);
        }
    }

    fn request(&mut self, name: Name, kind: AssetKind, handle: u64) {
        let at = self
            .entries
            .partition_point(|e| (e.name, e.kind) < (name, kind));
        self.entries.insert(
            at,
            Entry {
                name,
                kind,
                handle,
                group: self.group,
                state: State::Loading,
                bytes: 0,
            },
        );
        self.changes += 1;
        if let Some(why) = self.no_source.clone() {
            self.fail(name, kind, why, false);
        } else {
            self.send(ToLoader::Load { name, kind });
        }
    }

    /// Installs what the loader finished, into this frame: textures'
    /// copies go into the frame's upload encoder, at most the upload
    /// budget's worth a frame (D102); the rest wait. A changed file's new
    /// version replaces the old here, behind the same handle (D105).
    /// Call it each frame before drawing. Allocates nothing when nothing
    /// arrived.
    pub fn update(&mut self, frame: &mut FrameEncoder<'_>) {
        zone!("assets::update");
        self.uploaded = 0;
        loop {
            let msg = match self.held.pop_front() {
                Some(m) => m,
                None => match self.from_loader.as_ref().map(Receiver::try_recv) {
                    Some(Ok(m)) => m,
                    _ => break,
                },
            };
            let cost = match &msg {
                FromLoader::Arrived {
                    result: Ok(Payload::Texture(p, _)),
                    ..
                } => p.bytes(),
                _ => 0,
            };
            if self.uploaded > 0 && self.uploaded + cost > self.budget {
                let _scope = kiln_alloc::enter(Scope::Assets);
                self.held.push_front(msg);
                break;
            }
            let _scope = kiln_alloc::enter(Scope::Assets);
            if let Err(msg) = self.apply(msg, Some(frame)) {
                self.held.push_front(msg);
                break;
            }
        }
        self.refresh_problems();
    }

    /// Installs what arrived that needs no GPU: meshes, materials, models
    /// and data (textures wait for [`update`](Assets::update)). For a
    /// program with no GPU, such as a server; a game calls `update`.
    pub fn poll(&mut self) {
        let _scope = kiln_alloc::enter(Scope::Assets);
        while let Some(Ok(msg)) = self.from_loader.as_ref().map(Receiver::try_recv) {
            if let Err(msg) = self.apply(msg, None) {
                self.held.push_back(msg);
            }
        }
        self.refresh_problems();
    }

    /// Blocks until every mesh, material, model and data file asked for
    /// has arrived or failed (textures go on loading; they need frames).
    /// For simulation data, which must be whole before the first tick
    /// that reads it (D106).
    pub fn wait(&mut self) {
        zone!("assets::wait");
        let _scope = kiln_alloc::enter(Scope::Assets);
        while self
            .entries
            .iter()
            .any(|e| e.state == State::Loading && e.kind != AssetKind::Texture)
        {
            let Some(rx) = &self.from_loader else { break };
            let Ok(msg) = rx.recv() else { break };
            if let Err(msg) = self.apply(msg, None) {
                self.held.push_back(msg);
            }
        }
        self.refresh_problems();
    }

    /// Installs one message. Gives it back if it needs a frame and there
    /// is none.
    fn apply(
        &mut self,
        msg: FromLoader,
        frame: Option<&mut FrameEncoder<'_>>,
    ) -> Result<(), FromLoader> {
        let (name, kind, reload, result) = match msg {
            FromLoader::Arrived {
                name,
                kind,
                reload,
                result,
            } => (name, kind, reload, result),
            FromLoader::Labels(labels) => {
                self.labels = labels;
                self.problems_dirty = true;
                return Ok(());
            }
            FromLoader::BakeErrors(lines) => {
                if self.bake_errors != lines {
                    self.bake_errors = lines;
                    self.problems_dirty = true;
                }
                return Ok(());
            }
        };
        // Unloaded since: dropped.
        let Some(i) = self.index(name, kind) else {
            return Ok(());
        };
        let entry = self.entries[i];
        let payload = match result {
            Ok(p) => p,
            Err(message) => {
                self.fail(name, kind, message, reload);
                return Ok(());
            }
        };
        let bytes = match payload {
            Payload::Texture(pending, ticket) => {
                let Some(frame) = frame else {
                    return Err(FromLoader::Arrived {
                        name,
                        kind,
                        reload,
                        result: Ok(Payload::Texture(pending, ticket)),
                    });
                };
                // Installed (or dropped) here: the loader may go ahead again.
                drop(ticket);
                let h = TextureHandle::from_bits(entry.handle).expect("a stored handle");
                let Some(textures) = &mut self.textures else {
                    return Ok(());
                };
                // Made for a GPU since lost: the new request is coming.
                let Some(bytes) = textures.upload(frame, h, pending) else {
                    return Ok(());
                };
                self.uploaded += bytes;
                bytes
            }
            Payload::Mesh { data, material } => {
                let h = MeshHandle::from_bits(entry.handle).expect("a stored handle");
                let bytes = (data.vertices.len() * size_of::<kiln_render::Vertex>()
                    + data.indices.len() * 4) as u64;
                self.meshes.replace(h, data);
                let m = (!material.is_none())
                    .then(|| self.in_group(entry.group, |a| a.load_material(material)));
                self.meshes.set_material(h, m);
                bytes
            }
            Payload::Material(info) => {
                let h = MaterialHandle::from_bits(entry.handle).expect("a stored handle");
                let m = self.in_group(entry.group, |a| a.material_from(&info));
                self.materials.set(h, m);
                0
            }
            Payload::Model(raw) => {
                let h = ModelHandle::from_bits(entry.handle).expect("a stored handle");
                let parts: Vec<Part> = self.in_group(entry.group, |a| {
                    raw.iter()
                        .map(|p| Part {
                            mesh: a.load_mesh(p.mesh()),
                            translation: p.translation(),
                            rotation: p.rotation(),
                            scale: p.scale(),
                        })
                        .collect()
                });
                let bytes = (parts.len() * size_of::<Part>()) as u64;
                if let Some(m) = self.models.get_mut(h.cast()) {
                    m.parts = parts;
                    m.version += 1;
                }
                bytes
            }
            Payload::Data(new) => {
                let h = DataHandle::from_bits(entry.handle).expect("a stored handle");
                let bytes = new.len() as u64;
                if let Some(d) = self.data.get_mut(h.cast()) {
                    d.bytes = new;
                    d.version += 1;
                }
                bytes
            }
            Payload::Scene(new) => {
                let h = SceneHandle::from_bits(entry.handle).expect("a stored handle");
                // Its models start loading now (D106).
                let v = new.view();
                let bytes = (size_of_val(v.nodes) + size_of_val(v.params)) as u64;
                for n in v.nodes {
                    if !n.model().is_none() {
                        self.load_model(n.model());
                    }
                }
                if let Some(s) = self.scenes.get_mut(h.cast()) {
                    s.scene = new;
                    s.version += 1;
                }
                bytes
            }
            Payload::Level(new) => {
                let h = LevelHandle::from_bits(entry.handle).expect("a stored handle");
                let bytes = new.memory() as u64;
                if let Some(l) = self.levels.get_mut(h.cast()) {
                    l.level = new;
                    l.version += 1;
                }
                bytes
            }
            Payload::Sound(new) => {
                let h = SoundHandle::from_bits(entry.handle).expect("a stored handle");
                let bytes = new.bytes() as u64;
                if self.sounds.contains(h) {
                    self.sounds.set_data(h, *new);
                }
                bytes
            }
        };
        // Dependencies asked for above may have moved it.
        let i = self.index(name, kind).expect("still there");
        self.entries[i].state = State::Ready;
        self.entries[i].bytes = bytes;
        self.changes += 1;
        let before = self.errors.len();
        self.errors.retain(|e| (e.name, e.kind) != (name, kind));
        self.problems_dirty |= self.errors.len() != before;
        Ok(())
    }

    /// Runs `f` with requests joining `group`.
    fn in_group<T>(&mut self, group: Group, f: impl FnOnce(&mut Assets) -> T) -> T {
        let current = std::mem::replace(&mut self.group, group);
        let out = f(self);
        self.group = current;
        out
    }

    fn material_from(&mut self, info: &MaterialInfo) -> Material {
        let mut texture = |bits: u64| {
            let name = Name::from_bits(bits);
            (!name.is_none()).then(|| self.load_texture(name))
        };
        let [b, e] = [
            info.base_color,
            [info.emissive[0], info.emissive[1], info.emissive[2], 1.0],
        ];
        Material {
            base_color: LinearRgba::new(b[0], b[1], b[2], b[3]),
            emissive: LinearRgba::new(e[0], e[1], e[2], e[3]),
            metallic: info.metallic,
            roughness: info.roughness,
            normal_scale: info.normal_scale,
            occlusion_strength: info.occlusion_strength,
            alpha: info.alpha(),
            alpha_cutoff: info.alpha_cutoff,
            double_sided: info.flags & MaterialInfo::DOUBLE_SIDED != 0,
            sampler: SamplerKey(info.sampler),
            base_color_texture: texture(info.base_color_texture),
            metallic_roughness_texture: texture(info.metallic_roughness_texture),
            normal_texture: texture(info.normal_texture),
            occlusion_texture: texture(info.occlusion_texture),
            emissive_texture: texture(info.emissive_texture),
        }
    }

    /// Marks an asset failed: its error placeholder draws and the error is
    /// listed. A reload that fails keeps the version already drawing.
    fn fail(&mut self, name: Name, kind: AssetKind, message: String, reload: bool) {
        let Some(i) = self.index(name, kind) else {
            return;
        };
        let entry = self.entries[i];
        self.errors.retain(|e| (e.name, e.kind) != (name, kind));
        self.errors.push(AssetError {
            name,
            kind,
            message,
        });
        self.problems_dirty = true;
        self.changes += 1;
        if reload && entry.state == State::Ready {
            return;
        }
        self.entries[i].state = State::Failed;
        match kind {
            AssetKind::Texture => {
                if let Some(t) = &mut self.textures {
                    t.set_failed(TextureHandle::from_bits(entry.handle).expect("a stored handle"));
                }
            }
            AssetKind::Mesh => {
                let h = MeshHandle::from_bits(entry.handle).expect("a stored handle");
                self.meshes.replace(h, MeshData::cube());
                self.meshes.set_material(h, Some(self.error_material));
            }
            AssetKind::Material => {
                let h = MaterialHandle::from_bits(entry.handle).expect("a stored handle");
                self.materials.set(h, error_material());
            }
            AssetKind::Model => {
                let h = ModelHandle::from_bits(entry.handle).expect("a stored handle");
                let cube = self.error_mesh;
                if let Some(m) = self.models.get_mut(h.cast()) {
                    m.parts = vec![Part {
                        mesh: cube,
                        translation: Vec3::ZERO,
                        rotation: Quat::IDENTITY,
                        scale: Vec3::ONE,
                    }];
                    m.version += 1;
                }
            }
            // A sound that failed stays silent; plays of it are counted
            // (`AudioStats::silent_plays`).
            AssetKind::Data | AssetKind::Scene | AssetKind::Level | AssetKind::Sound => {}
        }
    }

    /// Unloads every asset called `name` (of any kind). Its handles go
    /// stale: textures draw grey, meshes nothing, materials as the
    /// default. `false` if none was loaded.
    pub fn unload(&mut self, name: Name) -> bool {
        let at = self.entries.partition_point(|e| e.name < name);
        let mut any = false;
        while self.entries.get(at).is_some_and(|e| e.name == name) {
            self.remove_entry(at);
            any = true;
        }
        any
    }

    /// Unloads every asset in `group`.
    pub fn unload_group(&mut self, group: Group) {
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].group == group {
                self.remove_entry(i);
            } else {
                i += 1;
            }
        }
    }

    fn remove_entry(&mut self, i: usize) {
        let e = self.entries.remove(i);
        match e.kind {
            AssetKind::Texture => {
                let h = TextureHandle::from_bits(e.handle).expect("a stored handle");
                if let Some(t) = &mut self.textures {
                    t.remove(h);
                }
                self.texture_ids.remove(h.cast());
            }
            AssetKind::Mesh => {
                self.meshes
                    .remove(MeshHandle::from_bits(e.handle).expect("a stored handle"));
            }
            AssetKind::Material => {
                self.materials
                    .remove(MaterialHandle::from_bits(e.handle).expect("a stored handle"));
            }
            AssetKind::Model => {
                self.models.remove(
                    ModelHandle::from_bits(e.handle)
                        .expect("a stored handle")
                        .cast(),
                );
            }
            AssetKind::Data => {
                self.data.remove(
                    DataHandle::from_bits(e.handle)
                        .expect("a stored handle")
                        .cast(),
                );
            }
            AssetKind::Scene => {
                self.scenes.remove(
                    SceneHandle::from_bits(e.handle)
                        .expect("a stored handle")
                        .cast(),
                );
            }
            AssetKind::Sound => {
                self.sounds
                    .remove(SoundHandle::from_bits(e.handle).expect("a stored handle"));
            }
            AssetKind::Level => {
                self.levels.remove(
                    LevelHandle::from_bits(e.handle)
                        .expect("a stored handle")
                        .cast(),
                );
            }
        }
        // Other kinds of the same name may still be loaded: the loader
        // forgets the name only when none is.
        if self.entries.iter().all(|x| x.name != e.name) {
            self.send(ToLoader::Forget(e.name));
        }
        let before = self.errors.len();
        self.errors.retain(|x| (x.name, x.kind) != (e.name, e.kind));
        self.problems_dirty |= self.errors.len() != before;
        self.changes += 1;
    }

    /// Where the asset `name`, asked for as `kind`, is; `None` if it
    /// wasn't asked for (or was unloaded).
    #[must_use]
    pub fn state(&self, name: Name, kind: AssetKind) -> Option<State> {
        self.index(name, kind).map(|i| self.entries[i].state)
    }

    /// A model's parts: none while it loads or for a stale handle, one
    /// magenta cube if it failed. The slice changes when the model's file
    /// does: watch [`model_version`](Assets::model_version) to place its
    /// instances again.
    #[must_use]
    pub fn parts(&self, model: ModelHandle) -> &[Part] {
        self.models
            .get(model.cast())
            .map_or(&[], |m| m.parts.as_slice())
    }

    /// Counts up each time the model's parts change (it arrived, failed,
    /// or its file changed).
    #[must_use]
    pub fn model_version(&self, model: ModelHandle) -> u64 {
        self.models.get(model.cast()).map_or(0, |m| m.version)
    }

    /// A data file's bytes, once arrived. `None` while loading, if it
    /// failed, or for a stale handle.
    #[must_use]
    pub fn data(&self, data: DataHandle) -> Option<&[u8]> {
        let d = self.data.get(data.cast())?;
        (d.version > 0).then_some(d.bytes.as_slice())
    }

    /// Counts up each time the data file arrives again (its file changed).
    #[must_use]
    pub fn data_version(&self, data: DataHandle) -> u64 {
        self.data.get(data.cast()).map_or(0, |d| d.version)
    }

    /// A scene's records, once arrived: give them to the game's spawners.
    /// `None` while loading, if it failed, or for a stale handle.
    #[must_use]
    pub fn scene(&self, scene: SceneHandle) -> Option<kiln_format::scene::SceneView<'_>> {
        let s = self.scenes.get(scene.cast())?;
        (s.version > 0).then(|| s.scene.view())
    }

    /// Counts up each time the scene arrives again (its file changed). A
    /// game applies a new version to the simulation at a reset, so
    /// replays stay exact (D106).
    #[must_use]
    pub fn scene_version(&self, scene: SceneHandle) -> u64 {
        self.scenes.get(scene.cast()).map_or(0, |s| s.version)
    }

    /// A collision level, once arrived. `None` while loading, if it
    /// failed, or for a stale handle.
    #[must_use]
    pub fn level(&self, level: LevelHandle) -> Option<&kiln_physics::Level> {
        let l = self.levels.get(level.cast())?;
        (l.version > 0).then_some(&l.level)
    }

    /// Counts up each time the level arrives again (its file changed). A
    /// game applies a new version at a reset, so replays stay exact
    /// (D106).
    #[must_use]
    pub fn level_version(&self, level: LevelHandle) -> u64 {
        self.levels.get(level.cast()).map_or(0, |l| l.version)
    }

    /// Counts up whenever any asset arrives, fails or leaves.
    #[must_use]
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// The meshes: loaded ones and the game's own.
    #[must_use]
    pub fn meshes(&self) -> &Meshes {
        &self.meshes
    }

    /// The meshes, to add the game's own (generated) ones.
    pub fn meshes_mut(&mut self) -> &mut Meshes {
        &mut self.meshes
    }

    /// The sounds: loaded ones and the game's own. Whether one has
    /// arrived: `sounds().is_ready(handle)`.
    #[must_use]
    pub fn sounds(&self) -> &Sounds {
        &self.sounds
    }

    /// The sounds, to set their settings or add the game's own
    /// (generated) ones. The runtime sends what changed here to the
    /// audio thread each frame: return it from `Game::sounds`.
    pub fn sounds_mut(&mut self) -> &mut Sounds {
        &mut self.sounds
    }

    /// The materials: loaded ones and the game's own.
    #[must_use]
    pub fn materials(&self) -> &Materials {
        &self.materials
    }

    /// The materials, to add the game's own.
    pub fn materials_mut(&mut self) -> &mut Materials {
        &mut self.materials
    }

    /// The textures, once [`setup_gpu`](Assets::setup_gpu) has run.
    #[must_use]
    pub fn textures(&self) -> Option<&Textures> {
        self.textures.as_ref()
    }

    /// The three stores a mesh renderer draws with; `None` before
    /// [`setup_gpu`](Assets::setup_gpu).
    pub fn stores(&mut self) -> Option<Stores<'_>> {
        Some(Stores {
            meshes: &self.meshes,
            materials: &self.materials,
            textures: self.textures.as_mut()?,
        })
    }

    /// Assets that failed to load, newest last.
    #[must_use]
    pub fn errors(&self) -> &[AssetError] {
        &self.errors
    }

    /// The baker's own errors (sources it couldn't bake), from its
    /// `errors.txt`.
    #[must_use]
    pub fn bake_errors(&self) -> &[String] {
        &self.bake_errors
    }

    /// Every problem as lines of text, for the overlay's problems list
    /// (`ctx.set_problems`): the baker's errors, then each asset that
    /// failed, by its source name where the baker listed one. Empty when
    /// all is well. Rebuilt only when something changed.
    #[must_use]
    pub fn problems(&self) -> &str {
        &self.problems
    }

    /// The source path the baker gave `name` (`models/ship.gltf#mesh/0/0`),
    /// if it listed it.
    #[must_use]
    pub fn label(&self, name: Name) -> Option<&str> {
        let i = self.labels.binary_search_by_key(&name, |l| l.0).ok()?;
        Some(&self.labels[i].1)
    }

    fn refresh_problems(&mut self) {
        if !self.problems_dirty {
            return;
        }
        let _scope = kiln_alloc::enter(Scope::Assets);
        self.problems_dirty = false;
        let mut text = std::mem::take(&mut self.problems);
        text.clear();
        for line in &self.bake_errors {
            let _ = writeln!(text, "bake: {line}");
        }
        for e in &self.errors {
            match self.label(e.name) {
                Some(label) => {
                    let _ = writeln!(text, "{label}: {}", e.message);
                }
                None => {
                    let _ = writeln!(
                        text,
                        "{} {:016x}: {}",
                        e.kind.label(),
                        e.name.to_bits(),
                        e.message
                    );
                }
            }
        }
        text.truncate(text.trim_end().len());
        self.problems = text;
    }

    /// Counts for the overlay. Walks every asset: call it a few times a
    /// second, not per draw.
    #[must_use]
    pub fn stats(&self) -> AssetStats {
        let mut s = AssetStats {
            uploaded: self.uploaded,
            held: u32::try_from(self.held.len()).unwrap_or(u32::MAX),
            ..AssetStats::default()
        };
        for e in &self.entries {
            match e.state {
                State::Loading => s.loading += 1,
                State::Ready => s.ready += 1,
                State::Failed => s.failed += 1,
            }
            if e.kind == AssetKind::Texture {
                s.gpu_bytes += e.bytes;
            } else {
                s.cpu_bytes += e.bytes;
            }
        }
        s
    }
}

impl Drop for Assets {
    fn drop(&mut self) {
        // Closing the channel stops the loader after its current file.
        self.to_loader = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests;
