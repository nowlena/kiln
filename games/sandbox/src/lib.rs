//! The sandbox game, as a library so that `tests/zero_alloc.rs` runs
//! exactly what `main.rs` runs.
//!
//! A [`Game`] that the engine runs. You fly through a field of **100,000
//! lit cubes** (Phase 10: meshes, culled on the GPU and drawn with one
//! indirect draw, D74), round a 10×10 grid of spinning wireframe cubes:
//! - WASD to move, Q/E (or Ctrl/Space) down/up, Shift to go faster;
//! - C shows the crowd: 100,000 monsters as lit balls, every one re-sent
//!   to the GPU each frame (D84), tinted by their effects (D75);
//! - click to capture the mouse and look around; Escape frees it, and
//!   Escape again quits; the arrow keys turn too;
//! - T shows Phase 4's swarm of 2D triangles (`=`/`-`: twice as many, half);
//! - F1 hides the engine's debug overlay (Phase 7), F2 freezes its flame
//!   chart, F12 writes a Perfetto trace;
//! - F5 saves a replay of everything since the start, F6 plays it back
//!   (and checks every tick), F7 goes back 5 seconds and replays from
//!   there, F9 pauses, F10 steps one tick (Phase 8, Phase 12);
//! - G picks up the nearest tower (within 12 m) and carries it; G again
//!   puts it down. F3 saves the game, F4 loads it, R restarts the run
//!   (Phase 12);
//! - V walks the course west of the start (Phase 13, [`course`]): a
//!   capsule character with a third-person camera, Space to jump, Shift
//!   to run; stairs, ramps, ledges, thin walls and a low tunnel. The
//!   crowd pushes apart every tick and blocks the character (and steps
//!   out of its way); its debug shapes show what the character touches.
//! - B fires (held: ten shots a second, each on its own tick's time), M
//!   starts and stops the music; the towers hum where they stand, the
//!   walker's jumps and landings thump (Phase 14, [`sound`]).
//!
//! With `KILN_ASSETS=<baked folder>` (bake `games/sandbox/assets/` with
//! `kiln-bake`), textured crates and potted plants stand where
//! `data/showcase.txt` says (Phase 11); with `kiln-bake --watch`
//! running, saving any of those files changes them in the running game,
//! and a broken one shows in red at the bottom left. The arena's towers
//! and props come from `levels/arena.scene` (Phase 12, D113): a tower
//! poisons, slows or drains the monsters in its reach. An edited scene
//! takes effect at the next restart (R), so replays stay exact (D106).
//!
//! Each tick (60 a second, whatever the frame rate) moves the camera and,
//! on every core through the job pool (Phase 9, D66–D71):
//! - ticks a **crowd of 100,000 monsters** in a `Store` with the target
//!   game's effects (poison, slow, drain) as effect lists (D109, D110),
//!   then hashes them and totals their health by chunk, so the result is
//!   the same on any number of threads (D69); a monster that dies is
//!   replaced by a new one somewhere else;
//! - puts the crowd and the character in a grid (D116), pushes the
//!   monsters apart on the pool (D120) and moves the character with
//!   `kiln::physics::Mover` (D119);
//! - writes the crowd's instances (when shown): the GPU blends each one
//!   between its last two ticks (D112);
//! - does Phase 3's fake work: sums 100,000 numbers, sorts them in chunks,
//!   transforms 20,000 points and counts the visible ones.
//!
//! It also debug-draws (D53) a box, a label and the distance round each
//! cube near the camera, an arrow over the nearest one, and, from inside
//! a job, crosses on 32 monsters and a label saying which thread ran their
//! chunk. Each frame draws the world between the last two ticks
//! (interpolation, D45) and a small help panel; the engine's overlay draws
//! the frame graph, the numbers and the flame chart, with a row per job
//! worker.
//!
//! The simulation (the camera, the clock, the swarm's settings, the crowd,
//! the arena, the character) starts over in [`Game::reset`] and is hashed every tick in
//! [`Game::hash_state`], so a replay can check it (D57, D59); every 5 s
//! the runtime keeps a [`Snapshot`] of it (D113). The sum, the sorted
//! numbers and the points are fake work that changes nothing.
//!
//! Everything is allocated in [`Sandbox::new`] and
//! [`Game::setup_gpu`]; ticks and frames only reuse it, so once warmed up a
//! frame makes **zero** heap allocations of kiln's own. wgpu's and winit's
//! are counted apart (D22).

use kiln::Name;
use kiln::alloc::{Scope, ScopedStats};
use kiln::assets::{Assets, DataHandle, ModelHandle, SceneHandle};
use kiln::audio::Sounds;
use kiln::debug;
use kiln::input::{Action, ActionMap, Axis, Key, MouseButton};
use kiln::jobs::JobName;
use kiln::math::{Color, LinearRgba, Mat4, Quat, Rng, Vec2, Vec3, Vec4, sin_cos};
use kiln::render::{
    Camera, Canvas, CanvasRenderer, Gpu, Instance, InstanceHandle, InstanceRun, Instances,
    LineRenderer, Lines3d, MeshData, MeshRenderer, Meshes, Triangle, TriangleRenderer,
};
use kiln::trace::{counter, zone};
use kiln::world::{NodeHandle, Spawners, Transform};
use kiln::{Config, Formats, Game, Jobs, RenderCtx, Snapshot, StateHasher, UpdateCtx};
use std::fmt::Write as _;
use std::hint::black_box;
use std::path::PathBuf;

pub mod course;
pub mod sound;
mod world;
use course::{Course, Player};
use world::{Arena, ArenaScratch, Crowd, CrowdScratch, Saved};
pub use world::{MONSTERS, Monster};

/// Triangles in the swarm at the start.
pub const START_TRIANGLES: usize = 4_096;
/// The most `=` can ask for.
pub const MAX_TRIANGLES: usize = 262_144;
/// Cubes nearer than this (in metres) get a debug box and label.
const LABEL_DISTANCE: f32 = 10.0;
/// Cubes along each side of the grid.
pub const GRID: usize = 10;
/// Metres between cube centres.
const SPACING: f32 = 4.0;
/// The most 3D line segments a frame draws: the cubes, the floor, the axes.
const MAX_LINES: usize = GRID * GRID * 12 + 64;

// The jobs' names in the trace (one zone per job on every thread).
static SUM: JobName = JobName::new("physics (sum)");
static SORT: JobName = JobName::new("ai (sort chunks)");
static TRANSFORM: JobName = JobName::new("transform points");
static VISIBLE: JobName = JobName::new("count visible");

/// Cubes in the field (D74's scene: 100,000 in a 400 × 40 × 400 m box).
pub const FIELD: usize = 100_000;
/// Half the field's width and depth, and its height, in metres.
const FIELD_HALF: f32 = 200.0;
const FIELD_HEIGHT: f32 = 40.0;
/// Half the side of the square kept clear in the middle, for the grid and
/// the crowd.
const CLEARING: f32 = 66.0;

/// What the mesh renderer draws: plain memory, so it outlives a lost GPU
/// (D83, D90). Made at the first frame's GPU setup, once the field's size
/// is settled. Its meshes (cube, ball, plane) are in the asset store's
/// `Meshes`, beside any loaded ones, with the default material: each
/// instance's tint is its colour.
struct Scene {
    instances: Instances,
    /// The walking character (a stretched ball), written each tick.
    player: InstanceHandle,
    /// The crowd's instances: one run, rewritten whole (D84).
    crowd: InstanceRun,
    /// Whether the crowd's instances are hidden on the GPU right now.
    crowd_hidden: bool,
}

impl Scene {
    /// The ground, `field` cubes scattered round the clearing, and room
    /// for the crowd.
    fn new(field: usize, meshes: &mut Meshes, blocks: &[course::Block], player: Vec3) -> Scene {
        let cube = meshes.add(MeshData::cube());
        let ball = meshes.add(MeshData::sphere(10, 6));
        let plane = meshes.add(MeshData::plane(1));
        let mut instances = Instances::with_capacity(field + MONSTERS + blocks.len() + 2);
        instances.add(
            plane,
            Instance::new(Vec3::new(0.0, -0.05, 0.0))
                .with_scale(Vec3::new(2.0 * FIELD_HALF, 1.0, 2.0 * FIELD_HALF))
                .with_tint(Color::rgb(58, 62, 72)),
        );
        // Not simulation state: always the same field.
        let mut rng = Rng::new(0xF1E1D);
        for _ in 0..field {
            let (x, z) = loop {
                let x = rng.range_f32(-FIELD_HALF, FIELD_HALF);
                let z = rng.range_f32(-FIELD_HALF, FIELD_HALF);
                if x.abs() > CLEARING || z.abs() > CLEARING {
                    break (x, z);
                }
            };
            let y = rng.range_f32(0.5, FIELD_HEIGHT);
            let axis = Vec3::new(
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
            ) + Vec3::new(0.0, 0.01, 0.0);
            let rotation =
                Quat::from_axis_angle(axis.normalize(), rng.range_f32(0.0, std::f32::consts::TAU));
            // Bright colours: one channel high, one random, one low.
            let mut c = [235, 40 + rng.below(200), 40];
            c.swap(0, rng.below(3) as usize);
            c.swap(1, rng.below(3) as usize);
            #[allow(clippy::cast_possible_truncation, reason = "below 256")]
            let tint = Color::rgb(c[0] as u8, c[1] as u8, c[2] as u8);
            instances.add(
                cube,
                Instance::new(Vec3::new(x, y, z))
                    .with_rotation(rotation)
                    .with_scale(Vec3::splat(rng.range_f32(0.4, 1.6)))
                    .with_tint(tint),
            );
        }
        // The walking course (Phase 13): the cube is 1 m on a side.
        for b in blocks.iter().filter(|b| b.drawn) {
            instances.add(
                cube,
                Instance::new(b.center)
                    .with_rotation(b.rotation)
                    .with_scale(b.half * 2.0)
                    .with_tint(b.color),
            );
        }
        let player = instances.add(ball, player_instance(player));
        // Hidden until C is pressed.
        let crowd = instances.add_run(ball, MONSTERS);
        Scene {
            instances,
            player,
            crowd,
            crowd_hidden: true,
        }
    }
}

/// The sandbox's actions (D47).
pub mod actions {
    use super::{Action, Axis};
    /// Go faster while held.
    pub const FAST: Action = Action(0);
    /// Show or hide the triangle swarm.
    pub const TRIANGLES: Action = Action(1);
    /// Twice as many triangles.
    pub const MORE: Action = Action(2);
    /// Half as many triangles.
    pub const FEWER: Action = Action(3);
    /// Free the mouse, or quit if it is free.
    pub const BACK: Action = Action(4);
    /// Capture the mouse.
    pub const LOOK: Action = Action(5);
    /// Strafe: -1 left, +1 right.
    pub const MOVE_X: Axis = Axis(0);
    /// Down / up.
    pub const MOVE_Y: Axis = Axis(1);
    /// Backward / forward.
    pub const MOVE_Z: Axis = Axis(2);
    /// Turn with the arrow keys: -1 right, +1 left.
    pub const TURN: Axis = Axis(3);
    /// Look down / up with the arrow keys.
    pub const PITCH: Axis = Axis(4);
    /// Pick up the nearest tower, or put it down.
    pub const GRAB: Action = Action(6);
    /// Start the run again (with the scene as it is now).
    pub const RESTART: Action = Action(7);
    /// Write the save game.
    pub const SAVE: Action = Action(8);
    /// Read the save game back.
    pub const LOAD: Action = Action(9);
    /// Walk the course (a third-person character), or fly again.
    pub const WALK: Action = Action(10);
    /// Fire (held: ten shots a second). Only a sound.
    pub const FIRE: Action = Action(11);
}
use actions::*;

/// The sandbox's key bindings.
#[must_use]
pub fn bindings() -> ActionMap {
    let mut m = ActionMap::new();
    m.bind(FAST, Key::ShiftLeft)
        .bind(FAST, Key::ShiftRight)
        .bind(TRIANGLES, Key::T)
        .bind(MORE, Key::Equal)
        .bind(MORE, Key::NumpadAdd)
        .bind(FEWER, Key::Minus)
        .bind(FEWER, Key::NumpadSubtract)
        .bind(BACK, Key::Escape)
        .bind(LOOK, MouseButton::Left)
        .bind(GRAB, Key::G)
        .bind(RESTART, Key::R)
        .bind(SAVE, Key::F3)
        .bind(LOAD, Key::F4)
        .bind(WALK, Key::V)
        .bind(FIRE, Key::B)
        .bind_axis(MOVE_X, Key::A, Key::D)
        .bind_axis(MOVE_Y, Key::Q, Key::E)
        .bind_axis(MOVE_Y, Key::ControlLeft, Key::Space)
        .bind_axis(MOVE_Z, Key::S, Key::W)
        .bind_axis(TURN, Key::Right, Key::Left)
        .bind_axis(PITCH, Key::Down, Key::Up);
    m
}

/// The sandbox's [`Config`]: its title and bindings, the debug overlay
/// shown from the start; Escape is the game's own (it frees the mouse
/// first).
#[must_use]
pub fn config() -> Config {
    let mut c = Config {
        actions: bindings(),
        overlay: true,
        name: "sandbox".into(),
        build_id: env!("CARGO_PKG_VERSION").into(),
        ..Config::default()
    };
    c.window.title = "kiln sandbox: WASD fly, click to look, Esc to free the mouse or quit".into();
    c.window.quit_on_escape = false;
    c
}

/// Metres a second, normal and with Shift.
const SPEED: (f32, f32) = (6.0, 24.0);
/// Radians of turn per pixel of mouse motion.
const MOUSE_TURN: f32 = 0.0025;
/// Radians a second of turn from the arrow keys.
const KEY_TURN: f32 = 2.0;

/// How one triangle moves: fixed at startup, so a frame only evaluates it.
#[derive(Clone, Copy)]
struct Orbit {
    center: [f32; 2],
    radius: f32,
    speed: f32,
    phase: f32,
    spin: f32,
    size: f32,
    color: [f32; 4],
}

/// The demo models (Phase 11): `data/showcase.txt` says which and where,
/// one per line, `model x y z yaw-degrees scale`. Drawn only: nothing in
/// the simulation reads it, so it needn't be loaded before a tick (D106).
/// Editing the file (or a model, or a texture) while `kiln-bake --watch`
/// runs moves or changes them in the running sandbox (D105).
struct Showcase {
    file: DataHandle,
    /// The file's version when last read.
    read: u64,
    /// Model, position, yaw (radians), scale.
    places: Vec<(ModelHandle, Vec3, f32, f32)>,
    /// Each place's model version when its instances were added.
    placed: Vec<u64>,
    instances: Vec<InstanceHandle>,
}

impl Showcase {
    /// Re-reads the file and re-places the models when either changed.
    /// Allocates only then.
    fn update(&mut self, assets: &mut Assets, instances: &mut Instances) {
        let version = assets.data_version(self.file);
        if version != self.read {
            self.read = version;
            let _scope = kiln::alloc::enter(Scope::Assets);
            let text = assets
                .data(self.file)
                .map(|b| String::from_utf8_lossy(b).into_owned());
            self.places.clear();
            for line in text.iter().flat_map(|t| t.lines()) {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut words = line.split_whitespace();
                let Some(model) = words.next() else { continue };
                let n: Vec<f32> = words.filter_map(|w| w.parse().ok()).collect();
                if let [x, y, z, yaw, scale] = n[..] {
                    let model = assets.load_model(Name::new(model));
                    let yaw = yaw * std::f32::consts::PI / 180.0;
                    self.places.push((model, Vec3::new(x, y, z), yaw, scale));
                }
            }
            self.placed.clear();
        }
        let same = self.placed.len() == self.places.len()
            && self
                .places
                .iter()
                .zip(&self.placed)
                .all(|(p, &v)| assets.model_version(p.0) == v);
        if same {
            return;
        }
        let _scope = kiln::alloc::enter(Scope::Assets);
        for h in self.instances.drain(..) {
            instances.remove(h);
        }
        self.placed.clear();
        for &(model, at, yaw, scale) in &self.places {
            self.placed.push(assets.model_version(model));
            let turn = Quat::from_rotation_y(yaw);
            for part in assets.parts(model) {
                let i = part.place(at, turn, Vec3::splat(scale));
                self.instances.push(instances.add(part.mesh, i));
            }
        }
    }
}

/// The fake game: its data, the crowd, and what it draws.
pub struct Sandbox {
    /// The camera after the latest tick, and after the one before (D45).
    camera: Camera,
    prev_camera: Camera,
    /// Simulated seconds, after the latest tick and the one before.
    time: f32,
    prev_time: f32,
    data: Vec<u32>,
    sorted: Vec<u32>,
    points: Vec<Vec3>,
    clip: Vec<Vec4>,
    /// The seed of the last reset: the crowd's randomness comes from it.
    seed: u64,
    /// The monsters and their effects (D109, D110).
    crowd: Crowd,
    crowd_scratch: CrowdScratch,
    /// The walking course, the crowd's grid and the character's mover
    /// (Phase 13).
    course: Course,
    /// The character, and whether V put the camera behind it.
    player: Player,
    walking: bool,
    /// The towers and props from the scene (D111, D113).
    arena: Arena,
    arena_scratch: ArenaScratch,
    spawners: Spawners<Arena>,
    /// `levels/arena.scene`, if there is an asset folder.
    level: Option<SceneHandle>,
    /// Scene records no spawner knew, for the help panel.
    arena_problems: String,
    /// The arena's things as drawn.
    placed: Placements,
    /// The crowd's instances jump (no blending) at their next write: after
    /// a reset, a snapshot or a loaded game.
    snap_crowd: bool,
    /// Where F3 saves and F4 loads.
    save_path: PathBuf,
    /// What the last save or load did, for the help panel.
    note: String,
    /// Threads in the job pool, for the help panel.
    threads: usize,
    orbits: Vec<Orbit>,
    /// Rebuilt every frame from `orbits`; capacity reserved up front.
    triangles: Vec<Triangle>,
    /// How many to draw, and whether to.
    count: usize,
    show_triangles: bool,
    /// Whether the swarm is shown at tick 0 ([`Sandbox::show_triangles`]).
    start_with_triangles: bool,
    /// The cubes, floor and axes, rebuilt every frame.
    lines: Lines3d,
    /// The help panel, rebuilt every frame.
    canvas: Canvas,
    /// Panel text, written with `write!` (never `format!`: it allocates).
    text: String,
    /// One debug label at a time, written the same way.
    label: String,
    /// Ticks per second over the last whole second, and its counting.
    tick_rate: (f32, f32, u64),
    renderers: Option<Renderers>,
    /// Meshes, materials and textures: the sandbox's own shapes, and the
    /// demo models from `KILN_ASSETS` (none without it).
    assets: Assets,
    /// The demo models, if there is an asset folder.
    showcase: Option<Showcase>,
    /// The meshes' instances; `None` until the first GPU setup.
    scene: Option<Scene>,
    /// Cubes in the field ([`FIELD`], or fewer for a quick test).
    field: usize,
    /// Whether the crowd is drawn (C).
    show_crowd: bool,
    /// Allocations per frame over the run.
    pub allocs: AllocSummary,
    /// Destroy the GPU device after this frame (`KILN_LOSE_GPU_AT`), to
    /// test recovery (D46).
    pub lose_gpu_at: Option<u64>,
    /// GPU setups so far: 1, plus one per rebuild after a loss.
    pub gpu_setups: u32,
    /// What's playing (Phase 14): never simulation state.
    sound: sound::SoundState,
}

/// The GPU side, made in [`Game::setup_gpu`].
struct Renderers {
    meshes: MeshRenderer,
    triangles: TriangleRenderer,
    lines: LineRenderer,
    canvas: CanvasRenderer,
}

impl Sandbox {
    /// Allocates everything the ticks and frames will use.
    #[must_use]
    pub fn new() -> Sandbox {
        let mut rng = Rng::new(0x5EED);
        let data: Vec<u32> = (0..100_000).map(|_| rng.next_u32()).collect();
        let points: Vec<Vec3> = (0..20_000)
            .map(|_| {
                Vec3::new(
                    rng.range_f32(-10.0, 10.0),
                    rng.range_f32(-10.0, 10.0),
                    rng.range_f32(-10.0, 10.0),
                )
            })
            .collect();
        let orbits = (0..MAX_TRIANGLES).map(|_| random_orbit(&mut rng)).collect();

        let camera = start_camera();
        let mut assets = Assets::new();
        let sound = sound::SoundState::new(assets.sounds_mut());
        let mut sandbox = Sandbox {
            camera,
            prev_camera: camera,
            time: 0.0,
            prev_time: 0.0,
            sorted: data.clone(),
            clip: vec![Vec4::ZERO; points.len()],
            data,
            points,
            seed: 0,
            crowd: Crowd::new(),
            crowd_scratch: CrowdScratch::new(),
            course: Course::new(MONSTERS),
            player: Player::start(),
            walking: false,
            arena: Arena::default(),
            arena_scratch: ArenaScratch::default(),
            spawners: world::spawners(),
            level: None,
            arena_problems: String::with_capacity(256),
            placed: Placements::default(),
            snap_crowd: true,
            save_path: std::env::temp_dir().join("kiln-sandbox.save"),
            note: String::with_capacity(256),
            threads: 1,
            orbits,
            triangles: Vec::with_capacity(MAX_TRIANGLES),
            count: START_TRIANGLES,
            show_triangles: false,
            start_with_triangles: false,
            lines: Lines3d::with_capacity(MAX_LINES),
            canvas: Canvas::with_capacity(4096),
            text: String::with_capacity(1024),
            label: String::with_capacity(64),
            tick_rate: (0.0, 0.0, 0),
            renderers: None,
            assets,
            showcase: None,
            scene: None,
            field: FIELD,
            show_crowd: false,
            allocs: AllocSummary::default(),
            lose_gpu_at: None,
            gpu_setups: 0,
            sound,
        };
        sandbox.crowd.reset(0);
        sandbox
    }

    /// The crowd's total health after the latest tick, added up chunk by
    /// chunk in order: the same on any number of threads (D69).
    #[must_use]
    pub fn crowd_hp(&self) -> f32 {
        self.crowd.hp
    }

    /// The crowd, after the latest tick, in store order.
    #[must_use]
    pub fn crowd(&self) -> &[Monster] {
        self.crowd.monsters.as_slice()
    }

    /// Monsters that died (and were replaced) since the reset.
    #[must_use]
    pub fn deaths(&self) -> u64 {
        self.crowd.deaths
    }

    /// The towers from the scene: (record, position).
    pub fn towers(&self) -> impl Iterator<Item = (u32, Vec3)> + '_ {
        self.arena
            .towers
            .iter()
            .map(|(_, t)| (t.record, world::world_of(&self.arena, t.node).position))
    }

    /// Where F3 saves and F4 loads (the system's temp folder by default).
    pub fn set_save_path(&mut self, path: PathBuf) {
        self.save_path = path;
    }

    /// What the last save or load said.
    #[must_use]
    pub fn note(&self) -> &str {
        &self.note
    }

    /// How many triangles the swarm has.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.count
    }

    /// Shows or hides the triangle swarm (T), now and at every reset.
    pub fn show_triangles(&mut self, show: bool) {
        self.show_triangles = show;
        self.start_with_triangles = show;
    }

    /// Shows or hides the crowd's 100,000 instances (C).
    pub fn show_crowd(&mut self, show: bool) {
        self.show_crowd = show;
    }

    /// How many cubes the field has: [`FIELD`] unless changed before the
    /// first frame (a software GPU in a test draws fewer, faster).
    pub fn set_field(&mut self, cubes: usize) {
        assert!(self.scene.is_none(), "the field is already built");
        self.field = cubes;
    }

    /// Loads the demo models from a baked folder or pack (`KILN_ASSETS`,
    /// D105): `data/showcase.txt` places `models/crate.gltf` and
    /// `models/plant.gltf` (sources in `games/sandbox/assets/`). Call it
    /// before the first frame.
    ///
    /// # Errors
    /// The path can't be opened as baked assets.
    ///
    /// # Panics
    /// If the scene is already built.
    pub fn open_assets(&mut self, path: &std::path::Path) -> Result<(), String> {
        assert!(self.scene.is_none(), "the scene is already built");
        let mut assets = Assets::open(path)?;
        let file = assets.load_data(kiln::name!("data/showcase.txt"));
        // The arena is simulation: it must be here before tick 0 (D106).
        self.level = Some(assets.load_scene(kiln::name!("levels/arena.scene")));
        self.course.load(&mut assets);
        assets.wait();
        // The effects go in the new store; the music arrives when it does.
        self.sound = sound::SoundState::new(assets.sounds_mut());
        self.sound.load_music(&mut assets);
        self.assets = assets;
        self.showcase = Some(Showcase {
            file,
            read: 0,
            places: Vec::new(),
            placed: Vec::new(),
            instances: Vec::new(),
        });
        Ok(())
    }

    /// The asset store: loaded models and the sandbox's own meshes.
    #[must_use]
    pub fn assets(&self) -> &Assets {
        &self.assets
    }

    /// What the mesh renderer last reported drawing.
    #[must_use]
    pub fn mesh_stats(&self) -> kiln::render::MeshStats {
        self.renderers
            .as_ref()
            .map(|r| r.meshes.stats())
            .unwrap_or_default()
    }

    /// The camera after the latest tick.
    #[must_use]
    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// The walking character after the latest tick.
    #[must_use]
    pub fn player(&self) -> &Player {
        &self.player
    }

    /// Whether the camera follows the character (V).
    #[must_use]
    pub fn walking(&self) -> bool {
        self.walking
    }

    /// The course: its level, grid and mover.
    #[must_use]
    pub fn course(&self) -> &Course {
        &self.course
    }

    /// Turns the camera one tick from the mouse and the arrow keys.
    fn look(&mut self, ctx: &UpdateCtx<'_>) {
        let a = ctx.actions;
        let c = &mut self.camera;
        if ctx.window.mouse_captured {
            c.yaw -= ctx.input.motion.x * MOUSE_TURN;
            c.pitch -= ctx.input.motion.y * MOUSE_TURN;
        }
        c.yaw += a.axis(TURN) * KEY_TURN * ctx.dt;
        c.pitch += a.axis(PITCH) * KEY_TURN * ctx.dt;
        c.clamp_pitch();
    }

    /// Where the character wants to go (m/s along the ground, relative to
    /// the camera's heading) and whether it jumps.
    fn wish(&self, ctx: &UpdateCtx<'_>) -> (Vec3, bool) {
        let a = ctx.actions;
        let speed = if a.is_down(FAST) {
            course::SPEED.1
        } else {
            course::SPEED.0
        };
        let flat = a.axis_pair(MOVE_X, MOVE_Z);
        let (s, co) = sin_cos(self.camera.yaw);
        let ahead = Vec3::new(-s, 0.0, -co);
        let wish = (self.camera.right() * flat.x + ahead * flat.y) * speed;
        (wish, a.axis(MOVE_Y) > 0.5)
    }

    /// Moves the camera one tick from the actions and the mouse.
    fn fly(&mut self, ctx: &UpdateCtx<'_>) {
        self.look(ctx);
        let a = ctx.actions;
        let c = &mut self.camera;
        let speed = if a.is_down(FAST) { SPEED.1 } else { SPEED.0 };
        // Walk on the level (like most games), not along the look.
        let flat = a.axis_pair(MOVE_X, MOVE_Z);
        let (s, co) = sin_cos(c.yaw);
        let ahead = Vec3::new(-s, 0.0, -co);
        let step = c.right() * flat.x + ahead * flat.y + Vec3::Y * a.axis(MOVE_Y);
        c.position += step * (speed * ctx.dt);
    }

    /// The arena from the scene as loaded now, and the crowd, as at a
    /// reset with `seed`.
    fn restart(&mut self, seed: u64) {
        self.seed = seed;
        self.crowd.reset(seed);
        // The baked course as it is now (D106), and the character at the
        // start.
        self.course.reset(&self.assets);
        self.player = Player::start();
        self.snap_player();
        let scene = self.level.and_then(|h| {
            let v = self.assets.scene_version(h);
            self.assets.scene(h).map(|s| (s, v))
        });
        self.arena
            .spawn(&mut self.spawners, scene, &mut self.arena_problems);
        self.snap_crowd = true;
    }

    /// F3: writes the save game (not while replaying: the file is the
    /// player's) to [`set_save_path`](Sandbox::set_save_path)'s file.
    pub fn save(&mut self, tick: u64) {
        let saved = Saved {
            camera: self.camera,
            time: self.time,
            seed: self.seed,
            player: self.player,
            walking: self.walking,
        };
        let bytes = world::save_game(&saved, tick, &self.arena, &self.crowd);
        self.note.clear();
        let _ = match kiln::world::save::write_file(&self.save_path, &bytes) {
            Ok(()) => write!(
                self.note,
                "saved {} KB to {}",
                bytes.len() / 1024,
                self.save_path.display()
            ),
            Err(e) => write!(self.note, "can't save: {e}"),
        };
    }

    /// F4: reads the save game back. A replay reads the file again at the
    /// same tick, so it matches only while the file is unchanged.
    pub fn load(&mut self) {
        self.note.clear();
        let bytes = match std::fs::read(&self.save_path) {
            Ok(b) => b,
            Err(e) => {
                let _ = write!(self.note, "can't load {}: {e}", self.save_path.display());
                return;
            }
        };
        let mut saved = Saved {
            camera: self.camera,
            time: self.time,
            seed: self.seed,
            player: self.player,
            walking: self.walking,
        };
        match world::load_game(&bytes, &mut saved, &mut self.arena, &mut self.crowd) {
            Ok(()) => {
                self.camera = saved.camera;
                self.prev_camera = saved.camera;
                self.time = saved.time;
                self.prev_time = saved.time;
                self.seed = saved.seed;
                self.player = saved.player;
                self.walking = saved.walking;
                self.snap_crowd = true;
                self.snap_player();
                let _ = write!(self.note, "loaded {}", self.save_path.display());
            }
            Err(e) => {
                let _ = write!(self.note, "can't load: {e}");
            }
        }
    }

    /// The crowd's instances, written once a tick when it is shown: the
    /// GPU blends between the last two (D112). Places whose monster
    /// changed jump instead of sliding.
    fn write_crowd(&mut self, jobs: &Jobs) {
        let moved = &mut self.crowd_scratch.moved;
        let Some(scene) = self.scene.as_mut().filter(|_| self.show_crowd) else {
            moved.clear();
            return;
        };
        let run = scene.crowd;
        self.crowd
            .write_instances(jobs, &self.crowd_scratch, scene.instances.run_mut(run));
        scene.crowd_hidden = false;
        if std::mem::take(&mut self.snap_crowd) {
            scene.instances.snap_run(run);
        } else {
            for &at in &self.crowd_scratch.moved {
                scene.instances.snap_in_run(run, at as usize);
            }
        }
        self.crowd_scratch.moved.clear();
    }

    /// The character's instance, written each tick: the GPU blends it
    /// between ticks (D112).
    fn write_player(&mut self) {
        if let Some(scene) = &mut self.scene {
            scene
                .instances
                .set(scene.player, player_instance(self.player.position));
        }
    }

    /// The character's instance jumps at its next write (a restart, a
    /// loaded game or snapshot).
    fn snap_player(&mut self) {
        self.write_player();
        if let Some(scene) = &mut self.scene {
            scene.instances.snap(scene.player);
        }
    }

    /// Phase 3's fake work, now on every core: a sum, a sort in chunks,
    /// a transform of 20,000 points and a count of the visible ones.
    fn fake_work(&mut self, jobs: &Jobs, tick: u64) {
        let sum = jobs.named(&SUM).reduce(
            &self.data,
            4096,
            0u64,
            |_, c| c.iter().map(|&x| u64::from(x)).sum(),
            |a, b| a + b,
        );
        black_box(sum);
        self.sorted.copy_from_slice(&self.data);
        jobs.named(&SORT)
            .for_each_chunk(&mut self.sorted, 4096, |_, c| c.sort_unstable());
        #[allow(clippy::cast_precision_loss, reason = "a tick count")]
        let model = Mat4::from_rotation_y(tick as f32 * 0.02);
        let mvp = self.camera.view_proj(16.0 / 9.0) * model;
        jobs.named(&TRANSFORM)
            .map_into(&self.points, &mut self.clip, |p| {
                mvp.mul_vec4(p.extend(1.0))
            });
        let visible = jobs.named(&VISIBLE).reduce(
            &self.clip,
            4096,
            0usize,
            |_, c| c.iter().filter(|c| c.w > 0.1).count(),
            |a, b| a + b,
        );
        counter!("visible points", visible);
    }

    /// Debug draw (D53), once a tick: a box, a label and the distance
    /// round each cube near the camera, and an arrow over the nearest.
    /// Drawn until the next tick, so frames between ticks still show them.
    fn debug_shapes(&mut self) {
        zone!("sandbox::debug_shapes");
        let eye = self.camera.position;
        let mut nearest = (f32::MAX, Vec3::ZERO);
        for i in 0..GRID {
            for j in 0..GRID {
                let center = cube_center(i, j);
                let d = (center - eye).length();
                if d < nearest.0 {
                    nearest = (d, center);
                }
                if d > LABEL_DISTANCE {
                    continue;
                }
                let m = cube_transform(i, j, self.time) * Mat4::from_scale(Vec3::splat(1.2));
                debug::obb(&m, Color::rgba(255, 230, 90, 200));
                let label = &mut self.label;
                label.clear();
                let _ = write!(label, "({i},{j}) ");
                debug::write_fixed(label, d, 1);
                label.push_str(" m");
                debug::text(center + Vec3::Y * 2.2, Color::rgb(255, 240, 160), label);
            }
        }
        let (d, center) = nearest;
        if d < 3.0 * LABEL_DISTANCE {
            debug::arrow(center + Vec3::Y * 4.5, center + Vec3::Y * 2.6, Color::CYAN);
            debug::sphere(center, 2.4, Color::rgba(90, 255, 255, 140));
        }
        debug::axes(&Mat4::from_translation(Vec3::new(0.0, 0.02, 0.0)), 1.5);
    }

    /// The grid of cubes, the floor and the axes, at simulated time `t`.
    fn build_scene(&mut self, t: f32) {
        zone!("render::scene");
        let l = &mut self.lines;
        l.clear();
        #[allow(clippy::cast_precision_loss, reason = "a small grid")]
        let half = (GRID - 1) as f32 * SPACING / 2.0;
        for i in 0..GRID {
            for j in 0..GRID {
                let m = cube_transform(i, j, t);
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "0..=255"
                )]
                let color = Color::rgb(
                    (90 + i * 165 / GRID) as u8,
                    (120 + (i + j) * 60 / GRID) as u8,
                    (255 - j * 165 / GRID) as u8,
                );
                l.cube(&m, 2.0, color);
            }
        }
        let edge = half + SPACING;
        let floor = Color::rgba(120, 130, 150, 120);
        let mut k = -edge;
        while k <= edge + 0.01 {
            l.line(
                Vec3::new(k, 0.0, -edge),
                Vec3::new(k, 0.0, edge),
                1.0,
                floor,
            );
            l.line(
                Vec3::new(-edge, 0.0, k),
                Vec3::new(edge, 0.0, k),
                1.0,
                floor,
            );
            k += SPACING;
        }
        let axis = |l: &mut Lines3d, to: Vec3, c: Color| l.line(Vec3::ZERO, to * 3.0, 3.0, c);
        axis(l, Vec3::X, Color::rgb(230, 60, 60));
        axis(l, Vec3::Y, Color::rgb(60, 220, 90));
        axis(l, Vec3::Z, Color::rgb(70, 130, 255));
    }

    /// Fills `triangles` with this frame's swarm. Reuses the buffer.
    fn build_triangles(&mut self, t: f32) {
        zone!("render::build");
        self.triangles.clear();
        if !self.show_triangles {
            return;
        }
        self.triangles
            .extend(self.orbits[..self.count].iter().map(|o| {
                let (s, c) = sin_cos(o.phase + t * o.speed);
                Triangle {
                    center: [o.center[0] + o.radius * c, o.center[1] + o.radius * s],
                    size: o.size,
                    rotation: t * o.spin,
                    color: o.color,
                }
            }));
    }

    /// The help panel, top left: what the sandbox is doing and its keys.
    /// The engine's overlay (F1) shows the timings.
    fn build_overlay(&mut self, ctx: &RenderCtx<'_>) {
        zone!("render::overlay");
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small scale"
        )]
        let scale = (2.0 * ctx.window.scale_factor).round().max(1.0) as u32;
        #[allow(clippy::cast_precision_loss, reason = "a small scale")]
        let s = scale as f32;
        let cam = self.camera;
        let stats = self.mesh_stats();
        let t = &mut self.text;
        t.clear();
        let _ = writeln!(t, "kiln sandbox  (Phase 14: sound)");
        let _ = write!(t, "ticks  ");
        debug::write_fixed(t, self.tick_rate.0, 0);
        let _ = write!(t, "/s  alpha ");
        debug::write_fixed(t, ctx.alpha, 2);
        t.push('\n');
        let _ = writeln!(
            t,
            "camera ({:.1}, {:.1}, {:.1})  {} lines{}",
            cam.position.x,
            cam.position.y,
            cam.position.z,
            self.lines.len(),
            if self.show_triangles {
                "  + triangles"
            } else {
                ""
            }
        );
        if self.show_triangles {
            let _ = writeln!(t, "       {} triangles (=/-)", self.count);
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a health total"
        )]
        let hp = self.crowd.hp as u64;
        let (poison, slow, drain) = self.crowd.effect_counts();
        let _ = writeln!(
            t,
            "crowd  {} monsters on {} threads, health {hp}, {} died\n       \
             effects: {poison} poison, {slow} slow, {drain} drain",
            self.crowd.monsters.len(),
            self.threads,
            self.crowd.deaths
        );
        let _ = writeln!(
            t,
            "arena  {} towers, {} props{}",
            self.arena.towers.len(),
            self.arena.props.len(),
            match self.level {
                None => "  (no KILN_ASSETS: no scene)",
                Some(h) if self.assets.scene_version(h) != self.arena.scene_version => {
                    "  (arena.scene changed: R restarts with it)"
                }
                Some(_) => "",
            }
        );
        let p = self.player;
        let _ = writeln!(
            t,
            "walker {}  at ({:.1}, {:.1}, {:.1}){}  course: {} level",
            if self.walking {
                "walking"
            } else {
                "standing (V walks)"
            },
            p.position.x,
            p.position.y,
            p.position.z,
            if p.grounded {
                " on the ground"
            } else {
                " in the air"
            },
            if self.course.is_baked() {
                "baked"
            } else {
                "built"
            }
        );
        if !self.arena_problems.is_empty() {
            t.push_str(&self.arena_problems);
        }
        if !self.note.is_empty() {
            let _ = writeln!(t, "{}", self.note);
        }
        let _ = writeln!(
            t,
            "meshes {} instances, {} visible, {} triangles{}",
            stats.instances,
            stats.visible,
            stats.triangles,
            if self.show_crowd { "  + crowd" } else { "" }
        );
        let _ = write!(
            t,
            "WASD move  Q/E down/up  Shift fast  arrows turn  T triangles  C crowd\n\
             V walk the course / fly  (walking: Space jumps, Shift runs)\n\
             G carry a tower  R restart  F3 save game  F4 load it\n\
             B fire  M music{}\n\
             F1 overlay  F2 freeze flame chart  F12 write trace\n\
             F5 save replay  F6 replay it  F7 rewind 5 s  F9 pause  F10 step\n{}",
            match self.sound.music(self.assets.sounds()) {
                (_, false) => " (no KILN_ASSETS: no music)",
                (true, true) => " (on)",
                (false, true) => " (off)",
            },
            if ctx.window.mouse_captured {
                "mouse looks around   Esc: free the mouse"
            } else {
                "click: mouse-look   Esc: quit"
            }
        );

        let c = &mut self.canvas;
        c.clear();
        let pad = 6.0 * s;
        let size = Canvas::text_size(t, scale);
        let origin = Vec2::new(10.0 * s, 10.0 * s);
        let panel = size + Vec2::splat(2.0 * pad);
        c.rect(origin, panel, Color::rgba(8, 10, 16, 200));
        c.rect_outline(origin, panel, 1.0, Color::rgba(255, 255, 255, 60));
        c.text(
            origin + Vec2::splat(pad),
            scale,
            Color::rgb(235, 235, 235),
            t,
        );

        // A crosshair while looking around.
        let (w, h) = ctx.target.size();
        if ctx.window.mouse_captured {
            #[allow(clippy::cast_precision_loss, reason = "window sizes")]
            let mid = Vec2::new(w as f32, h as f32) * 0.5;
            let arm = 6.0 * s;
            let white = Color::rgba(255, 255, 255, 200);
            c.line(
                mid - Vec2::new(arm, 0.0),
                mid + Vec2::new(arm, 0.0),
                s,
                white,
            );
            c.line(
                mid - Vec2::new(0.0, arm),
                mid + Vec2::new(0.0, arm),
                s,
                white,
            );
        }
    }

    /// Records the frame's GPU work into the encoder the engine lends
    /// (D51); the engine adds its overlay and submits.
    fn draw(&mut self, ctx: &mut RenderCtx<'_>, view_proj: &Mat4, t: f32) {
        let Renderers {
            meshes,
            triangles,
            lines,
            canvas,
        } = self.renderers.as_mut().expect("setup_gpu wasn't called");
        let scene = self.scene.as_mut().expect("setup_gpu wasn't called");
        // The crowd is written by the ticks while shown (D112). When
        // hidden: hidden once, and then nothing is sent for it.
        if !self.show_crowd && !scene.crowd_hidden {
            let hidden = Instance::default().with_scale(Vec3::ZERO);
            scene.instances.run_mut(scene.crowd).fill(hidden);
            scene.crowd_hidden = true;
        }
        // Loaded assets arrive at a frame boundary, within the upload
        // budget (D102); the demo models follow their file.
        self.assets.update(ctx.encoder());
        if let Some(show) = &mut self.showcase {
            show.update(&mut self.assets, &mut scene.instances);
        }
        self.placed
            .update(&self.arena, &mut self.assets, &mut scene.instances);
        ctx.set_problems(self.assets.problems());
        let st = self.assets.stats();
        counter!("assets loading", st.loading);
        counter!("assets failed", st.failed);
        #[allow(clippy::cast_precision_loss, reason = "megabytes, roughly")]
        let mb = st.gpu_bytes as f64 / 1e6;
        counter!("texture MB", mb);
        let stores = self.assets.stores().expect("setup_gpu wasn't called");
        // Before the pass opens: what changed is sent, and the GPU culls
        // (D81).
        meshes.prepare(
            ctx.encoder(),
            stores.meshes,
            stores.materials,
            stores.textures,
            &mut scene.instances,
            view_proj,
        );
        {
            let mut pass = ctx.scene_pass(clear_color(t), "scene");
            meshes.draw(&mut pass);
            triangles.draw(&mut pass, &self.triangles);
            lines.draw(&mut pass, &self.lines, view_proj);
        }
        {
            let mut pass = ctx.pass(None, "hud");
            canvas.draw(&mut pass, &self.canvas);
        }
    }
}

/// South of the grid, a little up, looking at it.
fn start_camera() -> Camera {
    Camera::new(Vec3::new(0.0, 3.0, 28.0), 0.0, -0.08)
}

impl Game for Sandbox {
    fn setup_gpu(&mut self, gpu: &Gpu, formats: Formats) {
        self.gpu_setups += 1;
        // The meshes and instances are plain memory: after a lost GPU the
        // new renderer sends them whole, every handle unchanged (D83, D90).
        self.assets.setup_gpu(gpu);
        if self.scene.is_none() {
            self.scene = Some(Scene::new(
                self.field,
                self.assets.meshes_mut(),
                &self.course.blocks,
                self.player.position,
            ));
        }
        self.renderers = Some(Renderers {
            meshes: MeshRenderer::new(gpu, formats.scene),
            triangles: TriangleRenderer::new(gpu, formats.scene, MAX_TRIANGLES),
            lines: LineRenderer::new(gpu, formats.scene, MAX_LINES),
            canvas: CanvasRenderer::new(gpu, formats.screen, 4096),
        });
    }

    /// Back to the start; the crowd is spawned from `seed`.
    fn reset(&mut self, seed: u64) {
        self.restart(seed);
        self.walking = false;
        self.camera = start_camera();
        self.prev_camera = self.camera;
        self.time = 0.0;
        self.prev_time = 0.0;
        self.count = START_TRIANGLES;
        self.show_triangles = self.start_with_triangles;
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
        zone!("sandbox::update");
        self.prev_camera = self.camera;
        self.prev_time = self.time;
        let a = ctx.actions;
        if a.was_pressed(BACK) {
            if ctx.window.mouse_captured {
                ctx.capture_mouse(false);
            } else {
                ctx.quit();
            }
        }
        if a.was_pressed(LOOK) && !ctx.window.mouse_captured {
            ctx.capture_mouse(true);
        }
        if a.was_pressed(TRIANGLES) {
            self.show_triangles = !self.show_triangles;
        }
        if a.was_pressed(MORE) {
            self.count = (self.count * 2).min(MAX_TRIANGLES);
        }
        if a.was_pressed(FEWER) {
            self.count = (self.count / 2).max(1);
        }
        if a.was_pressed(RESTART) {
            self.restart(self.seed);
        }
        if a.was_pressed(SAVE) && !ctx.replaying {
            self.save(ctx.tick);
        }
        if a.was_pressed(LOAD) {
            self.load();
        }
        if a.was_pressed(WALK) {
            self.walking = !self.walking;
        }
        if self.walking {
            self.look(ctx);
        } else {
            self.fly(ctx);
        }
        self.time += ctx.dt;
        {
            zone!("sandbox::crowd");
            world::tick(
                &mut self.arena,
                &mut self.crowd,
                ctx.jobs,
                &self.camera,
                a.was_pressed(GRAB),
                (ctx.dt, self.seed, ctx.tick),
                &mut self.arena_scratch,
                &mut self.crowd_scratch,
            );
        }
        let grounded = self.player.grounded;
        {
            // Phase 13: the crowd parts, the character walks (D116–D120).
            zone!("sandbox::physics");
            let (wish, jump) = self.wish(ctx);
            self.course.tick(
                ctx.jobs,
                &mut self.crowd,
                &mut self.player,
                (self.walking, wish, jump),
                ctx.dt,
            );
        }
        // Phase 14: sounds from what the tick did, on its own time.
        let p = self.player;
        self.sound.tick(
            ctx.audio,
            &self.arena,
            &self.crowd_scratch.died_at,
            sound::Events {
                fire: a.is_down(FIRE) && (a.was_pressed(FIRE) || ctx.tick.is_multiple_of(6)),
                jumped: self.walking && grounded && !p.grounded && p.vy > 0.0,
                landed: self.walking && !grounded && p.grounded,
                at: p.position,
                ear: self.camera.position,
            },
        );
        if self.walking {
            // Third person: behind the character, along the look.
            let target = self.player.position + Vec3::new(0.0, 0.7, 0.0);
            self.camera.position = self.course.eye(target, self.camera.forward());
            self.course.debug_shapes(&self.player);
        }
        self.write_player();
        self.write_crowd(ctx.jobs);
        self.fake_work(ctx.jobs, ctx.tick);
        self.debug_shapes();
    }

    /// The effects and the loaded sounds, for the runtime to send to the
    /// audio thread (D130).
    fn sounds(&mut self) -> Option<&mut Sounds> {
        Some(self.assets.sounds_mut())
    }

    /// Everything the ticks change.
    fn hash_state(&self, h: &mut StateHasher) {
        for c in [&self.camera, &self.prev_camera] {
            h.write_vec3(c.position);
            h.write_f32s(&[c.yaw, c.pitch, c.fov_y, c.near]);
        }
        h.write_f32s(&[self.time, self.prev_time]);
        h.write_usize(self.count);
        h.write_bool(self.show_triangles);
        h.write_u64(self.seed);
        h.write_vec3(self.player.position);
        h.write_f32(self.player.vy);
        h.write_bool(self.player.grounded);
        h.write_bool(self.walking);
        self.crowd.hash_into(h);
        self.arena.hash_into(h);
    }

    /// Everything the ticks change, copied (D113): ~6 MB, most of it the
    /// crowd.
    fn save_snapshot(&self, s: &mut Snapshot) -> bool {
        s.save(&(
            self.camera,
            self.prev_camera,
            self.time,
            self.prev_time,
            self.count,
            self.show_triangles,
            self.seed,
        ));
        s.save(&(self.player, self.walking));
        s.save(&self.crowd);
        s.save(&self.arena);
        true
    }

    fn load_snapshot(&mut self, s: &Snapshot) {
        let mut v = (
            self.camera,
            self.prev_camera,
            self.time,
            self.prev_time,
            self.count,
            self.show_triangles,
            self.seed,
        );
        s.load(&mut v);
        (
            self.camera,
            self.prev_camera,
            self.time,
            self.prev_time,
            self.count,
            self.show_triangles,
            self.seed,
        ) = v;
        let mut walk = (self.player, self.walking);
        s.load(&mut walk);
        (self.player, self.walking) = walk;
        s.load(&mut self.crowd);
        s.load(&mut self.arena);
        self.snap_crowd = true;
        self.snap_player();
    }

    fn render(&mut self, ctx: &mut RenderCtx<'_>) {
        zone!("sandbox::render");
        self.allocs.add(ctx.frame, &ctx.allocs);
        self.threads = ctx.jobs.threads();
        // Ticks per second, measured over each whole second of real time.
        self.tick_rate.1 += ctx.dt;
        if self.tick_rate.1 >= 1.0 {
            #[allow(clippy::cast_precision_loss, reason = "a tick count")]
            let ticks = (ctx.total_ticks.0 - self.tick_rate.2) as f32;
            self.tick_rate = (ticks / self.tick_rate.1, 0.0, ctx.total_ticks.0);
        }

        // View only, so read in `render`, not from the ticks' actions
        // (which replays record).
        self.sound.frame(
            ctx.audio,
            self.assets.sounds(),
            ctx.input.was_pressed(Key::M),
        );
        if ctx.input.was_pressed(Key::C) {
            self.show_crowd = !self.show_crowd;
            if self.show_crowd {
                // Shown between ticks: written now, from the last tick.
                self.snap_crowd = true;
                self.write_crowd(ctx.jobs);
            }
        }

        // D45: draw between the last two ticks.
        let camera = self.prev_camera.lerp(&self.camera, ctx.alpha);
        let t = self.prev_time + (self.time - self.prev_time) * ctx.alpha;
        let (w, h) = ctx.target.size();
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let aspect = w.max(1) as f32 / h.max(1) as f32;
        let (view, proj) = (camera.view(), camera.proj(aspect));
        let view_proj = proj * view;
        // The debug shapes are seen through the same camera (D53).
        ctx.set_camera(&view, &proj);

        self.build_triangles(t);
        counter!("triangles", self.triangles.len());
        self.build_scene(t);
        self.build_overlay(ctx);
        self.draw(ctx, &view_proj, t);

        // D46's test: lose the GPU after a frame is submitted, as a driver
        // reset would. The next frame notices and rebuilds it.
        if self.lose_gpu_at == Some(ctx.frame) {
            ctx.gpu.simulate_loss();
        }
    }
}

/// The character as drawn: a ball stretched to its capsule's size.
fn player_instance(at: Vec3) -> Instance {
    Instance::new(at)
        .with_scale(Vec3::new(0.7, 1.8, 0.7))
        .with_tint(Color::rgb(255, 200, 60))
}

/// The middle of cube (`i`, `j`) of the grid.
fn cube_center(i: usize, j: usize) -> Vec3 {
    #[allow(clippy::cast_precision_loss, reason = "a small grid")]
    let half = (GRID - 1) as f32 * SPACING / 2.0;
    #[allow(clippy::cast_precision_loss, reason = "a small grid")]
    let (x, z) = (i as f32 * SPACING - half, j as f32 * SPACING - half);
    Vec3::new(x, 1.0, z)
}

/// Cube (`i`, `j`)'s place and spin at simulated time `t`.
fn cube_transform(i: usize, j: usize, t: f32) -> Mat4 {
    #[allow(clippy::cast_precision_loss, reason = "a small grid")]
    let phase = (i * GRID + j) as f32 * 0.37;
    let spin =
        Mat4::from_rotation_y(t * 0.6 + phase) * Mat4::from_rotation_x(t * 0.35 + phase * 0.5);
    Mat4::from_translation(cube_center(i, j)) * spin
}

/// A dark colour that drifts slowly through the hues (linear RGB).
fn clear_color(t: f32) -> LinearRgba {
    let (s, c) = sin_cos(t * 0.4);
    LinearRgba::rgb(0.02 + 0.015 * s, 0.02 + 0.015 * c, 0.04 - 0.015 * s)
}

fn random_orbit(rng: &mut Rng) -> Orbit {
    // Bright, saturated colours: one channel high, one random, one low.
    let mut color = [1.0, rng.next_f32(), 0.05, 1.0];
    let a = rng.below(3) as usize;
    color.swap(0, a);
    let b = rng.below(3) as usize;
    color.swap(1, b);
    Orbit {
        center: [rng.range_f32(-1.6, 1.6), rng.range_f32(-0.9, 0.9)],
        radius: rng.range_f32(0.02, 0.3),
        speed: rng.range_f32(-2.0, 2.0),
        phase: rng.range_f32(0.0, std::f32::consts::TAU),
        spin: rng.range_f32(-4.0, 4.0),
        size: rng.range_f32(0.006, 0.03),
        color,
    }
}

impl Default for Sandbox {
    fn default() -> Sandbox {
        Sandbox::new()
    }
}

/// One arena thing as drawn: its model's parts as instances, placed at
/// its node's world transform.
struct Placed {
    node: NodeHandle,
    model: ModelHandle,
    /// The model's version and the transform when last placed.
    version: u64,
    at: Transform,
    instances: Vec<InstanceHandle>,
}

/// The arena's towers and props as drawn: placed again when the arena is
/// spawned again (its epoch), when a model changes, or when a thing moves.
#[derive(Default)]
struct Placements {
    epoch: u64,
    items: Vec<Placed>,
}

impl Placements {
    fn update(&mut self, arena: &Arena, assets: &mut Assets, instances: &mut Instances) {
        if self.epoch != arena.epoch {
            let _scope = kiln::alloc::enter(Scope::Assets);
            for p in self.items.drain(..) {
                for h in p.instances {
                    instances.remove(h);
                }
            }
            let things = arena.towers.iter().map(|(_, t)| (t.node, t.model));
            let props = arena.props.iter().map(|(_, p)| (p.node, p.model));
            for (node, model) in things.chain(props) {
                if model.is_none() {
                    continue;
                }
                self.items.push(Placed {
                    node,
                    model: assets.load_model(model),
                    version: u64::MAX,
                    at: Transform::IDENTITY,
                    instances: Vec::new(),
                });
            }
            self.epoch = arena.epoch;
        }
        for p in &mut self.items {
            let at = world::world_of(arena, p.node);
            let version = assets.model_version(p.model);
            if version != p.version {
                let _scope = kiln::alloc::enter(Scope::Assets);
                for h in p.instances.drain(..) {
                    instances.remove(h);
                }
                for part in assets.parts(p.model) {
                    let i = part.place(at.position, at.rotation, at.scale);
                    p.instances.push(instances.add(part.mesh, i));
                }
                (p.version, p.at) = (version, at);
            } else if at != p.at {
                for (&h, part) in p.instances.iter().zip(assets.parts(p.model)) {
                    instances.set(h, part.place(at.position, at.rotation, at.scale));
                }
                p.at = at;
            }
        }
    }
}

/// Per-frame allocation counts over a run, by scope, after warm-up.
#[derive(Clone, Copy, Debug, Default)]
pub struct AllocSummary {
    /// Frames counted (after warm-up).
    pub frames: u64,
    /// The most heap requests kiln's own code made in one frame (must be 0).
    pub kiln_worst: u64,
    /// The fewest and most wgpu made in one frame.
    pub renderer: (u64, u64),
    /// The fewest and most winit made in one frame.
    pub platform: (u64, u64),
}

impl AllocSummary {
    /// Frames ignored at the start, while things are set up (thread
    /// registration, trace buffers, the channels' first use, first GPU
    /// uploads).
    pub const WARM_UP: u64 = 3;

    /// Adds the counts of the frame before frame `index` (what a frame's
    /// `allocs` holds).
    pub fn add(&mut self, index: u64, d: &ScopedStats) {
        if index <= Self::WARM_UP {
            return;
        }
        let r = d.scope(Scope::Renderer).heap_requests();
        let p = d.scope(Scope::Platform).heap_requests();
        if self.frames == 0 {
            self.renderer = (r, r);
            self.platform = (p, p);
        }
        self.frames += 1;
        self.kiln_worst = self.kiln_worst.max(d.scope(Scope::Kiln).heap_requests());
        self.renderer = (self.renderer.0.min(r), self.renderer.1.max(r));
        self.platform = (self.platform.0.min(p), self.platform.1.max(p));
    }
}
