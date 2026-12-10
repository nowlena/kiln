//! What the screen shows: the simulation written into instances, and the
//! ground. Nothing here changes the simulation.
//!
//! Each model part is one mesh, and each kind of thing has one instance
//! run per part, as long as its slots ([`Slots`](crate::sim::Slots)):
//! slot `i` is instance `i` of every run. Flyers are written **on the
//! tick** and the GPU draws them between ticks (D112); a slot that holds
//! something new is snapped so it doesn't slide in from the last thing
//! there. Dead slots keep their place with scale 0.
//!
//! The ground is only seen: it is built in chunks from the seed as the
//! camera reaches them (D133), in `render`, and never read back.

use crate::level::Kind;
use crate::models::{self, Model};
use crate::sim::{CAM_BACK, CAM_HEIGHT, FLY, HALF_H, HALF_W, ShardColor, Sim, play_to_ground};
use kiln::math::{Color, Mat4, Quat, Rng, Vec2, Vec3, sin_cos};
use kiln::render::{Instance, InstanceRun, Instances, MeshData, MeshHandle, Meshes};

/// The way sunlight travels (also where shadows fall).
pub const SUN: Vec3 = Vec3::new(-0.5, -1.0, -0.45);
/// Where a flyer's shadow lands, from its place on the flight plane.
const SHADOW_OFFSET: Vec3 = Vec3::new(SUN.x * FLY, 0.0, SUN.z * FLY);
/// Shadows sit above the flat fields (whose tops reach 0.07 m).
const SHADOW_Y: f32 = 0.1;

/// The ground's chunks: this deep (world z) and this many kept.
const CHUNK: f32 = 16.0;
const CHUNKS: usize = 6;
/// Instances a chunk has for blocks (fields and buildings) and for the
/// river's pieces.
const CHUNK_BLOCKS: usize = 44;
const CHUNK_RIVER: usize = 9;

/// A model's parts as meshes in the store, with their colours.
#[derive(Clone, Debug)]
struct Parts(Vec<(MeshHandle, Color)>);

impl Parts {
    fn add(meshes: &mut Meshes, model: Model) -> Parts {
        Parts(
            model
                .parts
                .into_iter()
                .map(|(mesh, color)| (meshes.add(mesh), color))
                .collect(),
        )
    }
}

/// One run per part, `n` long.
#[derive(Clone, Debug)]
struct Group {
    runs: Vec<(InstanceRun, Color)>,
}

impl Group {
    fn new(instances: &mut Instances, parts: &Parts, n: usize) -> Group {
        Group {
            runs: parts
                .0
                .iter()
                .map(|&(mesh, color)| (add_hidden(instances, mesh, n), color))
                .collect(),
        }
    }

    /// Writes slot `i`: every part at `place`, with `values`, snapped
    /// when `snap`.
    fn set(&self, inst: &mut Instances, i: usize, place: Instance, values: [u8; 4], snap: bool) {
        for &(run, color) in &self.runs {
            inst.run_mut(run)[i] = place.with_tint(color).with_values(values);
            if snap {
                inst.snap_in_run(run, i);
            }
        }
    }

    /// Hides slot `i` where it is.
    fn hide(&self, inst: &mut Instances, i: usize) {
        for &(run, _) in &self.runs {
            let slot = &mut inst.run_mut(run)[i];
            if slot.scale() != Vec3::ZERO {
                *slot = slot.with_scale(Vec3::ZERO);
            }
        }
    }
}

/// A run of `n` hidden instances of `mesh`.
fn add_hidden(instances: &mut Instances, mesh: MeshHandle, n: usize) -> InstanceRun {
    let run = instances.add_run(mesh, n);
    instances
        .run_mut(run)
        .fill(Instance::default().with_scale(Vec3::ZERO));
    run
}

/// The rotation that turns a model's nose (−z) to face `face` (a unit
/// vector in play-area x/z), about the vertical: no `atan2` needed (D30).
#[must_use]
pub fn yaw_toward(face: Vec2) -> Quat {
    // Half-way between −z and the target, as a quaternion.
    let w = 1.0 - face.y;
    if w < 1e-5 {
        return Quat::from_rotation_y(std::f32::consts::PI);
    }
    Quat {
        x: 0.0,
        y: -face.x,
        z: 0.0,
        w,
    }
    .normalize()
}

/// Where a flyer at play-area `p` is drawn, at `scroll`.
fn world(p: Vec2, scroll: f32) -> Vec3 {
    Vec3::new(p.x, FLY, p.y - scroll)
}

/// The camera at `scroll` (D132): straight down from behind the play
/// area, its picture shifted so the play area fills it. `aspect` wider
/// than 16:9 shows more ground at the sides, narrower more above and
/// below; the play area always fits.
#[must_use]
pub fn camera(scroll: f32, aspect: f32) -> (Mat4, Mat4) {
    let eye = Vec3::new(0.0, FLY + CAM_HEIGHT, CAM_BACK - scroll);
    let view = Mat4::look_to_rh(eye, -Vec3::Y, -Vec3::Z);
    // The rectangle to frame, on the flight plane, around its centre.
    let (mut w, mut h) = (2.0 * HALF_W, 2.0 * HALF_H);
    if aspect > w / h {
        w = h * aspect;
    } else {
        h = w / aspect.max(0.1);
    }
    let near = 0.5;
    let s = near / CAM_HEIGHT;
    // The play area's centre is CAM_BACK up the screen from the eye.
    let proj = Mat4::frustum_infinite_reverse_rh(
        -w * 0.5 * s,
        w * 0.5 * s,
        (CAM_BACK - h * 0.5) * s,
        (CAM_BACK + h * 0.5) * s,
        near,
    );
    (view, proj)
}

/// One ground chunk's runs and which chunk it holds.
#[derive(Clone, Debug)]
struct Chunk {
    blocks: InstanceRun,
    river: InstanceRun,
    holds: Option<i64>,
}

/// Every mesh, run and chunk; the instance store the renderer draws.
pub struct View {
    /// What the renderer draws (survives a lost GPU).
    pub instances: Instances,
    player: Group,
    player_shadow: Group,
    hitbox: Group,
    enemies: [Group; 5],
    enemy_shadows: [Option<Group>; 5],
    bullets: Group,
    shots: Group,
    pickups: Group,
    shards: InstanceRun,
    bomb: InstanceRun,
    base: InstanceRun,
    chunks: Vec<Chunk>,
    ground_seed: u64,
    /// Snap everything at the next write (after a reset or a load).
    pub snap_all: bool,
}

/// The ground's colours, seen through the haze (D131).
fn field_colors() -> [Color; 5] {
    [
        models::haze(Color::rgb(78, 104, 72)),
        models::haze(Color::rgb(92, 112, 70)),
        models::haze(Color::rgb(112, 112, 74)),
        models::haze(Color::rgb(64, 90, 76)),
        models::haze(Color::rgb(122, 108, 80)),
    ]
}

/// The river's middle at world `z`.
fn river_x(z: f32) -> f32 {
    3.0 * sin_cos(z * 0.05).0 + 1.5 * sin_cos(z * 0.13).0
}

impl View {
    /// Adds every model to `meshes` and makes every run.
    #[must_use]
    pub fn new(meshes: &mut Meshes, sim: &Sim) -> View {
        let mut instances = Instances::with_capacity(8192);
        // New bullets and shards are snapped one slot at a time (each a
        // separate entry, kept 16 frames): room for a boss's busiest
        // moments, so they never allocate.
        instances.reserve_snaps(16_384);
        let one_part = |meshes: &mut Meshes, mesh: MeshData, color: Color| {
            Parts::add(
                meshes,
                Model {
                    parts: vec![(mesh, color)],
                },
            )
        };
        let player = Parts::add(meshes, models::player());
        let shadow_of = |parts: &Parts, part: usize| Parts(vec![(parts.0[part].0, models::SHADOW)]);
        let player_shadow = shadow_of(&player, 1);
        let mut dot = MeshData::sphere(10, 6);
        for v in &mut dot.vertices {
            *v = kiln::render::Vertex::new(v.position() * 0.32, v.normal(), Vec2::ZERO);
        }
        let hitbox = one_part(meshes, dot, Color::rgb(255, 255, 255));
        let kinds = [
            Parts::add(meshes, models::dart()),
            Parts::add(meshes, models::gunship()),
            Parts::add(meshes, models::turret()),
            Parts::add(meshes, models::bomber()),
            Parts::add(meshes, models::boss()),
        ];
        // The part that casts each flyer's shadow: its widest.
        let shadow_part = [Some(0), Some(1), None, Some(0), Some(0)];
        let bullet = Parts::add(meshes, models::bullet());
        let shot = Parts::add(meshes, models::shot());
        let pickup = Parts::add(meshes, models::pickup());
        let shard = meshes.add(models::shard());
        let ring = meshes.add(models::bullet().parts.swap_remove(1).0);
        let block = meshes.add(models::block());
        let plane = meshes.add(models::plane());

        let enemies =
            std::array::from_fn(|k| Group::new(&mut instances, &kinds[k], Kind::ALL[k].slots()));
        let enemy_shadows = std::array::from_fn(|k| {
            shadow_part[k].map(|p| {
                Group::new(
                    &mut instances,
                    &shadow_of(&kinds[k], p),
                    Kind::ALL[k].slots(),
                )
            })
        });
        let base = add_hidden(&mut instances, plane, 1);
        let chunks = (0..CHUNKS)
            .map(|_| Chunk {
                blocks: add_hidden(&mut instances, block, CHUNK_BLOCKS),
                river: add_hidden(&mut instances, plane, CHUNK_RIVER),
                holds: None,
            })
            .collect();
        View {
            player: Group::new(&mut instances, &player, 1),
            player_shadow: Group::new(&mut instances, &player_shadow, 1),
            hitbox: Group::new(&mut instances, &hitbox, 1),
            enemies,
            enemy_shadows,
            bullets: Group::new(&mut instances, &bullet, sim.bullets.capacity()),
            shots: Group::new(&mut instances, &shot, sim.shots.capacity()),
            pickups: Group::new(&mut instances, &pickup, sim.pickups.capacity()),
            shards: add_hidden(&mut instances, shard, sim.shards.capacity()),
            bomb: add_hidden(&mut instances, ring, 1),
            base,
            chunks,
            ground_seed: 0,
            snap_all: true,
            instances,
        }
    }

    /// Writes the simulation's flyers as seen at `scroll`. Called after
    /// each tick (snapping what is new since it), and from `render` while
    /// ticks are paused on the title screen (`snap_all` set).
    #[allow(clippy::too_many_lines, reason = "one block per kind of thing")]
    pub fn write(&mut self, sim: &Sim, scroll: f32) {
        let all = std::mem::take(&mut self.snap_all);
        let fresh = |born: u64| all || born + 1 >= sim.tick;
        let inst = &mut self.instances;
        let tick = sim.tick;

        // The player blinks while safe.
        let p = &sim.player;
        let blink = p.safe > 0 && (tick / 4) % 2 == 1;
        if p.alive && !blink {
            let at = world(p.pos, scroll);
            let place = Instance::new(at).with_rotation(Quat::from_rotation_z(p.bank));
            let snap = fresh(p.born);
            self.player.set(inst, 0, place, [0; 4], snap);
            let shadow = Instance::new(Vec3::new(at.x, SHADOW_Y, at.z) + SHADOW_OFFSET)
                .with_scale(Vec3::new(1.0, 0.02, 1.0));
            self.player_shadow.set(inst, 0, shadow, [0; 4], snap);
            let dot = Instance::new(at + Vec3::new(0.0, 0.45, 0.0));
            self.hitbox.set(inst, 0, dot, [0, 140, 0, 0], snap);
        } else {
            self.player.hide(inst, 0);
            self.player_shadow.hide(inst, 0);
            self.hitbox.hide(inst, 0);
        }

        for (k, slots) in sim.enemies.iter().enumerate() {
            let group = &self.enemies[k];
            let shadow = &self.enemy_shadows[k];
            let boss = matches!(Kind::ALL[k], Kind::Bomber | Kind::Boss);
            for (i, e) in slots.slots().iter().enumerate() {
                let Some(e) = e else {
                    group.hide(inst, i);
                    if let Some(s) = shadow {
                        s.hide(inst, i);
                    }
                    continue;
                };
                let snap = fresh(e.born);
                let yaw = yaw_toward(e.face);
                // Bosses flash at most half-way to white (D131).
                let flash = match (e.flash > 0, boss) {
                    (false, _) => 0,
                    (true, true) => 110,
                    (true, false) => 200,
                };
                let at = if e.rec.kind == Kind::Turret {
                    Vec3::new(e.ground.x, 0.0, e.ground.y)
                } else {
                    world(e.pos, scroll)
                };
                group.set(
                    inst,
                    i,
                    Instance::new(at).with_rotation(yaw),
                    [0, 0, flash, 0],
                    snap,
                );
                if let Some(s) = shadow {
                    let place = Instance::new(Vec3::new(at.x, SHADOW_Y, at.z) + SHADOW_OFFSET)
                        .with_rotation(yaw)
                        .with_scale(Vec3::new(1.0, 0.02, 1.0));
                    s.set(inst, i, place, [0; 4], snap);
                }
            }
        }

        for (i, b) in sim.bullets.slots().iter().enumerate() {
            match b {
                Some(b) => {
                    let place = Instance::new(world(b.pos, scroll));
                    self.bullets
                        .set(inst, i, place, [0, 40, 0, 0], fresh(b.born));
                }
                None => self.bullets.hide(inst, i),
            }
        }
        for (i, s) in sim.shots.slots().iter().enumerate() {
            match s {
                Some(s) => {
                    let face = s.vel.normalize_or_zero();
                    let place = Instance::new(world(s.pos, scroll)).with_rotation(yaw_toward(face));
                    self.shots.set(inst, i, place, [0, 50, 0, 0], fresh(s.born));
                }
                None => self.shots.hide(inst, i),
            }
        }
        for (i, pk) in sim.pickups.slots().iter().enumerate() {
            match pk {
                Some(pk) => {
                    #[allow(clippy::cast_precision_loss, reason = "a short age")]
                    let age = (tick - pk.born) as f32;
                    let place = Instance::new(world(pk.pos, scroll))
                        .with_rotation(Quat::from_rotation_y(age * 0.06));
                    // A slow pulse of glow: worth catching.
                    let (s, _) = sin_cos(age * 0.15);
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "0 to 60"
                    )]
                    let glow = (30.0 + 30.0 * s) as u8;
                    self.pickups
                        .set(inst, i, place, [0, glow, 0, 0], fresh(pk.born));
                }
                None => self.pickups.hide(inst, i),
            }
        }

        let shards = inst.run_mut(self.shards);
        for (i, s) in sim.shards.slots().iter().enumerate() {
            let slot = &mut shards[i];
            let Some(s) = s else {
                if slot.scale() != Vec3::ZERO {
                    *slot = slot.with_scale(Vec3::ZERO);
                }
                continue;
            };
            let at = if s.on_ground {
                s.pos
            } else {
                Vec3::new(s.pos.x, FLY + s.pos.y, s.pos.z - scroll)
            };
            let left = 1.0 - f32::from(s.age) / f32::from(s.life.max(1));
            #[allow(clippy::cast_precision_loss, reason = "slot numbers")]
            let spin = f32::from(s.age) * 0.25 + i as f32;
            let (color, glow) = match s.color {
                ShardColor::Red => (models::RED, 30.0),
                ShardColor::Dark => (models::CHARCOAL, 0.0),
                ShardColor::Hot => (Color::rgb(255, 236, 236), 120.0),
                ShardColor::Blue => (models::PLAYER_BLUE, 60.0),
            };
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "0 to 120"
            )]
            let glow = (glow * left) as u8;
            *slot = Instance::new(at)
                .with_rotation(Quat::from_rotation_x(spin) * Quat::from_rotation_y(spin * 0.7))
                .with_scale(Vec3::splat(s.size * (0.4 + 0.8 * left)))
                .with_tint(color)
                .with_values([0, glow, 0, 0]);
        }
        if all {
            inst.snap_run(self.shards);
        } else {
            for (i, s) in sim.shards.slots().iter().enumerate() {
                if s.is_some_and(|s| s.born + 1 >= tick) {
                    inst.snap_in_run(self.shards, i);
                }
            }
        }

        // The bomb: a violet ring spreading from where it went off.
        let bomb = &mut inst.run_mut(self.bomb)[0];
        if sim.bomb.1 > 0 {
            let r = 1.0 + f32::from(sim.bomb.1) * 0.55;
            let fade = 1.0 - f32::from(sim.bomb.1) / 80.0;
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "0 to 200"
            )]
            let glow = (200.0 * fade.max(0.0)) as u8;
            *bomb = Instance::new(world(sim.bomb.0, scroll))
                .with_scale(Vec3::new(r * 3.6, 1.0, r * 3.6))
                .with_tint(models::SHOT_VIOLET)
                .with_values([0, glow, 0, 0]);
            if sim.bomb.1 <= 2 || all {
                inst.snap_in_run(self.bomb, 0);
            }
        } else if bomb.scale() != Vec3::ZERO {
            *bomb = bomb.with_scale(Vec3::ZERO);
        }
    }

    /// Keeps the ground under the camera at `scroll`: the base plane
    /// follows it, and chunks ahead are built from `seed` (in `render`:
    /// the ground is only seen).
    pub fn ground(&mut self, seed: u64, scroll: f32) {
        let inst = &mut self.instances;
        if seed != self.ground_seed {
            self.ground_seed = seed;
            for c in &mut self.chunks {
                c.holds = None;
            }
        }
        let below = Vec3::new(0.0, -0.02, CAM_BACK * 0.5 - scroll);
        inst.run_mut(self.base)[0] = Instance::new(below)
            .with_scale(Vec3::new(240.0, 1.0, 160.0))
            .with_tint(models::haze(Color::rgb(70, 92, 74)));
        inst.snap_in_run(self.base, 0);
        // What can be seen, with room for any window shape.
        let near = play_to_ground(Vec2::new(0.0, HALF_H + 14.0), scroll).y;
        let far = play_to_ground(Vec2::new(0.0, -HALF_H - 14.0), scroll).y;
        #[allow(clippy::cast_possible_truncation, reason = "chunk numbers are small")]
        let (first, last) = (
            (-near / CHUNK).floor() as i64,
            (-far / CHUNK).floor() as i64,
        );
        for c in first..=last {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "rem_euclid of a small count"
            )]
            let slot = c.rem_euclid(CHUNKS as i64) as usize;
            if self.chunks[slot].holds != Some(c) {
                self.chunks[slot].holds = Some(c);
                build_chunk(inst, &self.chunks[slot], seed, c);
            }
        }
    }
}

/// Fills a chunk's runs with chunk `c`'s fields, buildings and river.
fn build_chunk(inst: &mut Instances, chunk: &Chunk, seed: u64, c: i64) {
    #[allow(clippy::cast_sign_loss, reason = "a stream id")]
    let mut rng = Rng::stream(seed ^ 0x6772_6f75_6e64, c as u64);
    #[allow(clippy::cast_precision_loss, reason = "chunk numbers are small")]
    let z0 = -(c as f32) * CHUNK;
    let colors = field_colors();
    let blocks = inst.run_mut(chunk.blocks);
    let mut n = 0;
    let mut put = |i: Instance| {
        if n < CHUNK_BLOCKS {
            blocks[n] = i;
            n += 1;
        }
    };
    // Flat fields of different crops, lifted a hair apart so none fight
    // for the same depth.
    for k in 0..30u8 {
        let z = z0 - rng.range_f32(0.0, CHUNK);
        let x = rng.range_f32(-38.0, 38.0);
        let (w, d) = (rng.range_f32(1.5, 4.5), rng.range_f32(1.5, 4.0));
        if (x - river_x(z)).abs() < 3.0 + w {
            continue;
        }
        let lift = 0.004 + 0.002 * f32::from(k);
        let color = colors[rng.below(5) as usize];
        put(Instance::new(Vec3::new(x, lift * 0.5, z))
            .with_rotation(Quat::from_rotation_y(rng.range_f32(-0.15, 0.15)))
            .with_scale(Vec3::new(2.0 * w, lift, 2.0 * d))
            .with_tint(color));
    }
    // Small buildings in clusters.
    for _ in 0..3 {
        let (cx, cz) = (
            rng.range_f32(-34.0, 34.0),
            z0 - rng.range_f32(1.0, CHUNK - 1.0),
        );
        if (cx - river_x(cz)).abs() < 5.0 {
            continue;
        }
        for _ in 0..5 {
            let (x, z) = (cx + rng.range_f32(-2.5, 2.5), cz + rng.range_f32(-2.5, 2.5));
            let (w, d, h) = (
                rng.range_f32(0.5, 1.2),
                rng.range_f32(0.5, 1.2),
                rng.range_f32(0.15, 0.6),
            );
            let g = rng.range_f32(0.0, 1.0);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "0 to 255"
            )]
            let color = models::haze(Color::rgb(
                (120.0 + 40.0 * g) as u8,
                (118.0 + 36.0 * g) as u8,
                (108.0 + 30.0 * g) as u8,
            ));
            put(Instance::new(Vec3::new(x, h * 0.5, z))
                .with_rotation(Quat::from_rotation_y(rng.range_f32(-0.3, 0.3)))
                .with_scale(Vec3::new(w, h, d))
                .with_tint(color));
        }
    }
    let hidden = Instance::default().with_scale(Vec3::ZERO);
    blocks[n..].fill(hidden);
    inst.snap_run(chunk.blocks);

    // The river: flat pieces along its curve, overlapping a little.
    let water = models::haze(Color::rgb(56, 96, 134));
    let river = inst.run_mut(chunk.river);
    #[allow(clippy::cast_precision_loss, reason = "a few pieces")]
    let step = CHUNK / CHUNK_RIVER as f32;
    for (k, piece) in river.iter_mut().enumerate() {
        #[allow(clippy::cast_precision_loss, reason = "a few pieces")]
        let za = z0 - k as f32 * step;
        let zb = za - step;
        let (xa, xb) = (river_x(za), river_x(zb));
        let dir = Vec2::new(xb - xa, zb - za);
        let len = dir.length();
        // Turn the plane's z axis along the river.
        let yaw = yaw_toward(dir * (1.0 / len));
        *piece = Instance::new(Vec3::new((xa + xb) * 0.5, 0.025, (za + zb) * 0.5))
            .with_rotation(yaw)
            .with_scale(Vec3::new(4.6, 1.0, len + 0.6))
            .with_tint(water);
    }
    inst.snap_run(chunk.river);
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln::math::Vec4;

    #[test]
    fn yaw_turns_the_nose_to_face() {
        for face in [
            Vec2::new(0.0, -1.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(0.0, 1.0),
            Vec2::new(-0.6, 0.8),
        ] {
            let nose = yaw_toward(face) * -Vec3::Z;
            assert!(
                (nose.x - face.x).abs() < 1e-5 && (nose.z - face.y).abs() < 1e-5,
                "{face:?}: {nose:?}"
            );
        }
    }

    /// The camera frames exactly the play area at 16:9, and keeps it on
    /// screen at other shapes.
    #[test]
    fn the_camera_frames_the_play_area() {
        let corner = |aspect: f32, scroll: f32| {
            let (v, p) = camera(scroll, aspect);
            let c = (p * v).mul_vec4(Vec4::new(HALF_W, FLY, -HALF_H - scroll, 1.0));
            (c.x / c.w, c.y / c.w)
        };
        let (x, y) = corner(16.0 / 9.0, 0.0);
        assert!((x - 1.0).abs() < 1e-4 && (y - 1.0).abs() < 1e-4, "{x} {y}");
        let (x, y) = corner(16.0 / 9.0, 250.0);
        assert!(
            (x - 1.0).abs() < 1e-3 && (y - 1.0).abs() < 1e-3,
            "scrolled: {x} {y}"
        );
        let (x, y) = corner(21.0 / 9.0, 0.0);
        assert!(x < 0.8 && (y - 1.0).abs() < 1e-4, "wide: {x} {y}");
        let (x, y) = corner(4.0 / 3.0, 0.0);
        assert!((x - 1.0).abs() < 1e-4 && y < 0.9, "narrow: {x} {y}");
    }
}
