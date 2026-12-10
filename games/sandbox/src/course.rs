//! The walking course (Phase 13, D116–D120): boxes on the clearing's
//! floor, walked by a capsule character, among the crowd.
//!
//! - Stairs (eight 25 cm steps) up to a platform, and a 20° ramp down.
//! - Ramps of 40° (walkable: the limit is 50°) and 55° (too steep: you
//!   slide back), each up to a platform.
//! - Ledges of 15, 30 and 45 cm: the first two are steps, the last needs
//!   a jump.
//! - A zig-zag corridor of 5 cm walls, a tunnel with a 2 m roof, and
//!   pillars turned 45°.
//! - Walls round the clearing.
//!
//! The level is built from [`blocks`] at startup ([`Level::build`]). The
//! same triangles, in the same order, are in `assets/levels/course.gltf`
//! as one `collision: "only"` mesh, so `kiln-bake` makes them a level
//! (`levels/course.gltf#level`, D117) identical to the built one: with
//! `KILN_ASSETS`, the sandbox walks on the baked level, and replays match
//! either way. A test checks the file still matches this code; the ignored
//! test `write_the_course` rewrites it.
//!
//! Each tick, every monster (as a ball) and the character go
//! into a [`Grid`]; [`Grid::separate`] pushes the monsters apart and out of
//! the character's way, and the character's [`Mover`] is blocked by the
//! level and by the monsters. The monsters themselves walk on flat ground
//! and pass through the course's boxes: colliding 100,000 of them with
//! the level isn't what this demo is about.

use crate::world::Crowd;
use kiln::Jobs;
use kiln::assets::{Assets, LevelHandle};
use kiln::math::{Aabb, Color, Quat, Vec3, sin_cos};
use kiln::physics::{Body, Grid, Hit, Level, Mover, Obstacles, Sphere, Triangle};
use std::fmt::Write as _;

/// Where the character starts: on the floor east of the course.
pub const START: Vec3 = Vec3::new(-24.0, 0.92, 30.0);
/// Half the clearing's side: the walls stand here.
const EDGE: f32 = 66.0;
/// Walking and running speed, m/s.
pub const SPEED: (f32, f32) = (5.0, 9.0);
/// Take-off speed of a jump, m/s (about 1 m high).
const JUMP: f32 = 6.5;
/// Gravity, m/s².
const GRAVITY: f32 = 20.0;
/// A monster: a ball as drawn (`Crowd::instance`), 0.35 m round.
const MONSTER_RADIUS: f32 = 0.35;
const MONSTER_Y: f32 = 0.45;
/// How hard overlapping bodies push apart each tick (D120).
const STRENGTH: f32 = 0.5;
/// The third-person camera's distance behind the character.
const CAMERA_DISTANCE: f32 = 5.0;
/// Grid cell, m: a little over a monster's diameter (D116).
const CELL: f32 = 1.2;

/// One box of the course.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    /// Its middle.
    pub center: Vec3,
    /// Half its size along its own axes.
    pub half: Vec3,
    /// Its turn.
    pub rotation: Quat,
    /// How it is drawn.
    pub color: Color,
    /// Whether it is drawn (the floor is the ground plane's).
    pub drawn: bool,
}

impl Block {
    fn new(center: Vec3, half: Vec3, color: Color) -> Block {
        Block {
            center,
            half,
            rotation: Quat::IDENTITY,
            color,
            drawn: true,
        }
    }

    fn turned(mut self, rotation: Quat) -> Block {
        self.rotation = rotation;
        self
    }

    /// Its 12 triangles, facing out.
    fn triangles(&self, out: &mut Vec<Triangle>) {
        // `+ 0.0` turns −0 into +0, so the baked file (whose positions go
        // through a matrix) holds exactly these numbers.
        let corner = |x: f32, y: f32, z: f32| {
            let p = self.center
                + self.rotation.mul_vec3(Vec3::new(
                    x * self.half.x,
                    y * self.half.y,
                    z * self.half.z,
                ));
            Vec3::new(p.x + 0.0, p.y + 0.0, p.z + 0.0)
        };
        let v = [
            corner(-1., -1., -1.),
            corner(1., -1., -1.),
            corner(1., 1., -1.),
            corner(-1., 1., -1.),
            corner(-1., -1., 1.),
            corner(1., -1., 1.),
            corner(1., 1., 1.),
            corner(-1., 1., 1.),
        ];
        const FACES: [[usize; 3]; 12] = [
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [3, 7, 6],
            [3, 6, 2],
            [0, 4, 7],
            [0, 7, 3],
            [1, 2, 6],
            [1, 6, 5],
        ];
        for [a, b, c] in FACES {
            out.push(Triangle::new(v[a], v[b], v[c]));
        }
    }
}

/// A ramp `rise` m high at `angle` radians, `half_width` wide, along X
/// from `x0` (its low end at the floor) towards `dir` (±1), in the lane
/// at `z`.
fn ramp(x0: f32, dir: f32, z: f32, angle: f32, rise: f32, color: Color) -> Block {
    let (s, c) = sin_cos(angle);
    let run = rise * c / s;
    let len = rise / s;
    // The top face's middle, then the box's middle 25 cm under it. Rising
    // towards +X means the top's normal leans towards −X: a turn of
    // +angle about Z (and −angle to rise towards −X).
    let top = Vec3::new(x0 + dir * run * 0.5, rise * 0.5, z);
    let normal = Vec3::new(-dir * s, c, 0.0);
    Block::new(
        top - normal * 0.25,
        Vec3::new(len * 0.5 + 0.3, 0.25, 1.5),
        color,
    )
    .turned(Quat::from_rotation_z(dir * angle))
}

/// The course's boxes, in a fixed order (the level's triangles follow
/// it).
#[must_use]
pub fn blocks() -> Vec<Block> {
    let deg = |d: f32| d * std::f32::consts::PI / 180.0;
    let mut b = Vec::new();
    // The floor (drawn by the ground plane) and the walls round it.
    b.push(Block {
        drawn: false,
        ..Block::new(
            Vec3::new(0.0, -0.5, 0.0),
            Vec3::new(EDGE + 0.5, 0.5, EDGE + 0.5),
            Color::rgb(60, 60, 60),
        )
    });
    let wall = Color::rgb(70, 74, 86);
    for s in [-1.0f32, 1.0] {
        b.push(Block::new(
            Vec3::new(0.0, 1.0, s * (EDGE + 0.25)),
            Vec3::new(EDGE + 0.5, 1.0, 0.25),
            wall,
        ));
        b.push(Block::new(
            Vec3::new(s * (EDGE + 0.25), 1.0, 0.0),
            Vec3::new(0.25, 1.0, EDGE + 0.5),
            wall,
        ));
    }
    // Lane z = 26: stairs up (west), a platform, a 20° ramp down.
    let orange = Color::rgb(235, 150, 60);
    for k in 0..8u8 {
        let top = 0.25 * f32::from(k + 1);
        b.push(Block::new(
            Vec3::new(-27.0 - 0.45 * f32::from(k) - 0.225, top * 0.5, 26.0),
            Vec3::new(0.225, top * 0.5, 1.5),
            orange,
        ));
    }
    b.push(Block::new(
        Vec3::new(-32.8, 1.0, 26.0),
        Vec3::new(2.2, 1.0, 1.5),
        Color::rgb(200, 200, 210),
    ));
    // Down towards −X from the platform's far edge (x = −35): its low end
    // is further west, so it rises towards +X.
    let (s20, c20) = sin_cos(deg(20.0));
    let run20 = 2.0 * c20 / s20;
    b.push(ramp(
        -35.0 - run20,
        1.0,
        26.0,
        deg(20.0),
        2.0,
        Color::rgb(90, 200, 110),
    ));
    // Lanes z = 33 and 39: 40° and 55° ramps up (west) to platforms.
    for (z, angle, color) in [
        (33.0, 40.0, Color::rgb(80, 150, 240)),
        (39.0, 55.0, Color::rgb(230, 70, 70)),
    ] {
        let (s, c) = sin_cos(deg(angle));
        let run = 2.5 * c / s;
        b.push(ramp(-27.0, -1.0, z, deg(angle), 2.5, color));
        b.push(Block::new(
            Vec3::new(-27.0 - run - 2.0, 1.25, z),
            Vec3::new(2.0, 1.25, 1.5),
            Color::rgb(200, 200, 210),
        ));
    }
    // Lane z = 45: ledges of 15, 30 and 45 cm.
    for (k, h) in [0.15f32, 0.3, 0.45].into_iter().enumerate() {
        #[allow(clippy::cast_precision_loss, reason = "0..3")]
        let x = -28.0 - 2.0 * k as f32;
        b.push(Block::new(
            Vec3::new(x, h * 0.5, 45.0),
            Vec3::new(0.6, h * 0.5, 1.5),
            Color::rgb(240, 220, 80),
        ));
    }
    // z = 50..56: a zig-zag corridor of 5 cm walls, 2.5 m high.
    let thin = Color::rgb(230, 230, 240);
    for z in [50.0f32, 56.0] {
        b.push(Block::new(
            Vec3::new(-36.0, 1.25, z),
            Vec3::new(10.0, 1.25, 0.025),
            thin,
        ));
    }
    for (x, z) in [
        (-30.0f32, 52.0f32),
        (-34.0, 54.0),
        (-38.0, 52.0),
        (-42.0, 54.0),
    ] {
        b.push(Block::new(
            Vec3::new(x, 1.25, z),
            Vec3::new(0.025, 1.25, 2.0),
            thin,
        ));
    }
    // z = 61..64: a tunnel with a roof 2 m up (the character is 1.8 m).
    let purple = Color::rgb(150, 100, 220);
    for z in [61.0f32, 64.0] {
        b.push(Block::new(
            Vec3::new(-31.0, 1.25, z),
            Vec3::new(5.0, 1.25, 0.1),
            purple,
        ));
    }
    b.push(Block::new(
        Vec3::new(-31.0, 2.15, 62.5),
        Vec3::new(5.0, 0.15, 1.6),
        purple,
    ));
    // Pillars, turned 45°.
    for (x, z) in [(-50.0f32, 28.0f32), (-50.0, 36.0), (-54.0, 32.0)] {
        b.push(
            Block::new(
                Vec3::new(x, 1.5, z),
                Vec3::new(0.5, 1.5, 0.5),
                Color::rgb(60, 200, 200),
            )
            .turned(Quat::from_rotation_y(deg(45.0))),
        );
    }
    b
}

/// Every block's triangles, in order.
#[must_use]
pub fn triangles(blocks: &[Block]) -> Vec<Triangle> {
    let mut t = Vec::with_capacity(blocks.len() * 12);
    for b in blocks {
        b.triangles(&mut t);
    }
    t
}

/// The course as a glTF file and its buffer (`course.bin`): one node,
/// `collision: "only"`, whose mesh is `tris` as they are (no indices), so
/// the baked level equals [`Level::build`] of them.
#[must_use]
pub fn gltf(tris: &[Triangle]) -> (String, Vec<u8>) {
    let mut bin = Vec::with_capacity(tris.len() * 36);
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for t in tris {
        for p in t.corners() {
            lo = lo.min(p);
            hi = hi.max(p);
            for v in [p.x, p.y, p.z] {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let mut json = String::new();
    let _ = write!(
        json,
        r#"{{
  "asset": {{ "version": "2.0", "generator": "kiln sandbox: games/sandbox/src/course.rs" }},
  "scene": 0,
  "scenes": [{{ "nodes": [0] }}],
  "nodes": [{{ "name": "collision", "mesh": 0, "extras": {{ "collision": "only" }} }}],
  "meshes": [{{ "primitives": [{{ "attributes": {{ "POSITION": 0 }} }}] }}],
  "buffers": [{{ "uri": "course.bin", "byteLength": {len} }}],
  "bufferViews": [{{ "buffer": 0, "byteLength": {len} }}],
  "accessors": [{{
    "bufferView": 0, "componentType": 5126, "count": {count}, "type": "VEC3",
    "min": [{:?}, {:?}, {:?}], "max": [{:?}, {:?}, {:?}]
  }}]
}}
"#,
        lo.x,
        lo.y,
        lo.z,
        hi.x,
        hi.y,
        hi.z,
        len = bin.len(),
        count = tris.len() * 3,
    );
    (json, bin)
}

/// The walking character: simulation state (hashed, snapshotted, saved).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Player {
    /// The capsule's middle after the latest tick.
    pub position: Vec3,
    /// Vertical speed, m/s.
    pub vy: f32,
    /// Standing on walkable ground after the latest tick.
    pub grounded: bool,
}

impl Player {
    /// At the start, standing.
    #[must_use]
    pub fn start() -> Player {
        Player {
            position: START,
            vy: 0.0,
            grounded: true,
        }
    }
}

/// The course's collision and the physics scratch, reserved once.
pub struct Course {
    /// The boxes, for drawing.
    pub blocks: Vec<Block>,
    /// Built from [`blocks`] at startup.
    built: Level,
    /// `levels/course.gltf#level`, if there is an asset folder.
    baked: Option<LevelHandle>,
    /// The baked level's version copied into `level`, 0 for none.
    baked_version: u64,
    /// The level walked on: the built one, or the baked one as it was at
    /// the last reset (D106).
    level: Level,
    /// Monsters and the character, rebuilt each tick (the character is
    /// last).
    pub grid: Grid,
    pushes: Vec<Vec3>,
    /// What the character touched in the latest tick.
    pub hits: Vec<Hit>,
    /// The character's shape and rules.
    pub mover: Mover,
}

impl Course {
    /// The course built, and room for `monsters` and the character.
    #[must_use]
    pub fn new(monsters: usize) -> Course {
        let blocks = blocks();
        let built = Level::build(&triangles(&blocks));
        Course {
            level: built.clone(),
            built,
            blocks,
            baked: None,
            baked_version: 0,
            grid: Grid::with_capacity(CELL, monsters + 1, monsters),
            pushes: Vec::with_capacity(monsters + 1),
            hits: Vec::with_capacity(64),
            mover: Mover::default(),
        }
    }

    /// Asks for the baked level (`levels/course.gltf#level`).
    pub fn load(&mut self, assets: &mut Assets) {
        self.baked = Some(assets.load_level(kiln::name!("levels/course.gltf#level")));
    }

    /// At a reset: the baked level, if it arrived (copied only when its
    /// version changed), else the built one.
    pub fn reset(&mut self, assets: &Assets) {
        let baked = self
            .baked
            .and_then(|h| assets.level(h).map(|l| (l, assets.level_version(h))));
        match baked {
            Some((l, v)) if v != self.baked_version => {
                self.level = l.clone();
                self.baked_version = v;
            }
            Some(_) => {}
            None if self.baked_version != 0 => {
                self.level = self.built.clone();
                self.baked_version = 0;
            }
            None => {}
        }
    }

    /// The level walked on.
    #[must_use]
    pub fn level(&self) -> &Level {
        &self.level
    }

    /// Whether that is the baked one.
    #[must_use]
    pub fn is_baked(&self) -> bool {
        self.baked_version != 0
    }

    /// One tick: the crowd pushed apart (and out of the character's way),
    /// then, if `walking`, the character moved by `wish` (m/s along the
    /// ground) and a jump.
    pub fn tick(
        &mut self,
        jobs: &Jobs,
        crowd: &mut Crowd,
        player: &mut Player,
        (walking, wish, jump): (bool, Vec3, bool),
        dt: f32,
    ) {
        let monsters = crowd.monsters.as_mut_slice();
        let n = monsters.len();
        let me = self.mover;
        let at = player.position;
        self.grid.build_with(n + 1, |i| match monsters.get(i) {
            Some(m) => Body::sphere(Vec3::new(m.x, MONSTER_Y, m.z), MONSTER_RADIUS),
            None => Body::upright(at, me.half_height, me.radius),
        });
        self.grid.separate(Some(jobs), STRENGTH, &mut self.pushes);
        for (m, p) in monsters.iter_mut().zip(&self.pushes) {
            m.x += p.x;
            m.z += p.z;
        }
        self.hits.clear();
        if !walking {
            return;
        }
        let jumped = jump && player.grounded;
        player.vy = if jumped {
            JUMP
        } else if player.grounded {
            0.0
        } else {
            player.vy - GRAVITY * dt
        };
        let motion = wish * dt + Vec3::new(0.0, player.vy * dt, 0.0);
        #[allow(clippy::cast_possible_truncation, reason = "at most 100,001 bodies")]
        let world = Obstacles::with_bodies(&self.level, &self.grid, n as u32);
        let out = self.mover.move_by(
            world,
            player.position,
            motion,
            player.grounded && !jumped,
            &mut self.hits,
        );
        // A head bump ends the jump.
        if player.vy > 0.0 && self.hits.iter().any(|h| h.normal.y < -0.5) {
            player.vy = 0.0;
        }
        player.position = out.position;
        player.grounded = out.grounded && player.vy <= 0.0;
        // Fallen out of the world (it can't, but a game should check).
        if player.position.y < -20.0 {
            *player = Player::start();
        }
    }

    /// The third-person camera's eye: behind `target` along `forward`,
    /// pulled in where the level is in the way.
    #[must_use]
    pub fn eye(&self, target: Vec3, forward: Vec3) -> Vec3 {
        let back = -forward * CAMERA_DISTANCE;
        let t = self
            .level
            .sweep_sphere(Sphere::new(target, 0.2), back)
            .map_or(1.0, |h| h.t);
        target + back * t
    }

    /// Debug shapes round the character (D53): its capsule, what it
    /// touched, the bodies and the level's triangles near it.
    pub fn debug_shapes(&self, player: &Player) {
        use kiln::physics::draw::{self, colors};
        let p = player.position;
        draw::capsule(&self.mover.capsule(p), colors::CHARACTER);
        draw::hits(Some(&self.level), &self.hits, colors::HIT);
        draw::grid(&self.grid, p, 6.0, colors::BODY);
        let near = Aabb::new(p - Vec3::splat(2.5), p + Vec3::splat(2.5));
        draw::level(&self.level, near, 96, colors::LEVEL);
    }
}
