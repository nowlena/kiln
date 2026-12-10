//! The sandbox's simulation on Phase 12's stores (D109–D113):
//! - [`Crowd`]: 100,000 monsters in a `Store`, with poison, slow and drain
//!   as effect lists (D110). A monster that dies is removed and a new one
//!   spawned: the store's swap-remove, and an instance snap (D112).
//! - [`Arena`]: towers and props spawned from a scene file
//!   (`levels/arena.scene`, D113) into a `Hierarchy` (D111). Towers put
//!   their effect on monsters in their radius; G carries one.
//! - [`save_game`] / [`load_game`]: the camera, the character, the towers
//!   and the crowd in a save file (numbered fields, D113).

use kiln::Handle;
use kiln::assets::SceneView;
use kiln::debug;
use kiln::jobs::JobName;
use kiln::math::{Color, Rng, Vec3, hash64, sin_cos};
use kiln::render::{Camera, Effects as InstanceEffects, Instance};
use kiln::world::save::{SaveError, SaveFile, SaveWriter};
use kiln::world::{
    Effect, Effects, Hierarchy, NodeHandle, Spawn, Spawners, Stacking, Store, Transform,
};
use kiln::{Jobs, Name, StateHasher, name};
use std::fmt::Write as _;

/// Monsters in the crowd.
pub const MONSTERS: usize = 100_000;
/// Monsters per chunk: light work runs best in chunks of 1,024–4,096
/// (D66). Fixed, so the chunks (and the totals) are the same on every
/// machine (D69).
pub const MONSTER_CHUNK: usize = 2048;
/// The crowd wanders inside a square this far from the middle, in metres:
/// 0.6 monsters a square metre, loose enough to part round the walking
/// character (Phase 13).
pub const CROWD_HALF: f32 = 200.0;
/// Monsters marked with debug crosses: the first ones of chunk 0.
const MARKED: usize = 32;
/// The most effects of one kind at once (about 70,000 poisons were live
/// when the crowd was packed 11× tighter): reserved, so adding never
/// allocates.
const MAX_EFFECTS: usize = 262_144;
/// The most deaths handled in one tick; more wait for the next.
const MAX_DEATHS: usize = 4096;
/// How long each kind lasts, in ticks.
const POISON_TICKS: u32 = 240;
const SLOW_TICKS: u32 = 120;
const DRAIN_TICKS: u32 = 120;
/// The most towers that fire in one tick (the rest wait a tick).
const MAX_SHOTS: usize = 16;

static EFFECTS: JobName = JobName::new("crowd (walk + effects)");
static DIGEST: JobName = JobName::new("crowd (hash + health)");

/// An effect's kind, as towers and the scene name it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Nothing landed.
    #[default]
    None,
    /// Health lost each second, stacking.
    Poison,
    /// The fraction of speed taken away; the strongest wins.
    Slow,
    /// Health drained each second, stacking.
    Drain,
}

/// An effect landing on a monster this tick, worked out in the jobs and
/// added to the lists in order afterwards.
#[derive(Clone, Copy, Debug, Default)]
pub struct Strike {
    kind: Kind,
    value: f32,
}

/// One monster: where it is, where it is going, its health. Its effects
/// are in the crowd's lists, naming it (D110).
#[derive(Clone, Copy, Debug)]
pub struct Monster {
    /// Position on the ground.
    pub x: f32,
    /// Position on the ground.
    pub z: f32,
    vx: f32,
    vz: f32,
    /// Health: it dies at 0.
    pub hp: f32,
    /// What landed on it in the last tick (not hashed: it is rewritten
    /// before it is read).
    strike: Strike,
}

impl Monster {
    /// A fresh monster at a random place, walking a random way.
    fn spawn(rng: &mut Rng) -> Monster {
        let (s, c) = sin_cos(rng.range_f32(0.0, std::f32::consts::TAU));
        let speed = rng.range_f32(0.5, 3.0);
        Monster {
            x: rng.range_f32(-CROWD_HALF, CROWD_HALF),
            z: rng.range_f32(-CROWD_HALF, CROWD_HALF),
            vx: c * speed,
            vz: s * speed,
            hp: 100.0,
            strike: Strike::default(),
        }
    }

    /// Everything that changes, for the state hash and save games.
    fn fields(&self) -> [f32; 5] {
        [self.x, self.z, self.vx, self.vz, self.hp]
    }

    fn from_fields(f: [f32; 5]) -> Monster {
        Monster {
            x: f[0],
            z: f[1],
            vx: f[2],
            vz: f[3],
            hp: f[4],
            strike: Strike::default(),
        }
    }
}

/// A tower firing this tick: where, how far, what.
#[derive(Clone, Copy, Debug, Default)]
struct Shot {
    x: f32,
    z: f32,
    radius_sq: f32,
    kind: Kind,
    value: f32,
}

/// What a monster's effects add up to this tick, by its place in the
/// store (D110's accumulators). Scratch: rebuilt each tick.
#[derive(Debug, Default)]
pub struct CrowdScratch {
    poison: Vec<f32>,
    slow: Vec<f32>,
    drain: Vec<f32>,
    dead: Vec<Handle<Monster>>,
    /// Store places whose monster changed (died, or moved by a
    /// swap-remove) since the instances were last written: they snap.
    pub moved: Vec<u32>,
    /// Where the last tick's dead were, for their sound (Phase 14). Read
    /// only by the sound: not simulation state.
    pub died_at: Vec<Vec3>,
}

impl CrowdScratch {
    /// Reserved for the whole crowd.
    #[must_use]
    pub fn new() -> CrowdScratch {
        CrowdScratch {
            poison: Vec::with_capacity(MONSTERS),
            slow: Vec::with_capacity(MONSTERS),
            drain: Vec::with_capacity(MONSTERS),
            dead: Vec::with_capacity(MAX_DEATHS),
            moved: Vec::with_capacity(2 * MAX_DEATHS),
            died_at: Vec::with_capacity(MAX_DEATHS),
        }
    }
}

/// The crowd: its monsters and their effects. Plain data, cloned whole
/// into a snapshot (D113).
#[derive(Clone, Debug)]
pub struct Crowd {
    /// The monsters.
    pub monsters: Store<Monster>,
    poison: Effects<Monster, f32>,
    slow: Effects<Monster, f32>,
    drain: Effects<Monster, f32>,
    /// Each chunk's hash and total health, by chunk number.
    chunk_results: Vec<(u64, f32)>,
    /// The crowd's health, added up chunk by chunk in order (D69).
    pub hp: f32,
    /// Monsters that died since the reset.
    pub deaths: u64,
}

impl Crowd {
    /// Room for the whole crowd and its effects.
    #[must_use]
    pub fn new() -> Crowd {
        let effects = |s| Effects::with_capacity(s, MAX_EFFECTS, MONSTERS);
        Crowd {
            monsters: Store::with_capacity(MONSTERS),
            poison: effects(Stacking::Separate),
            slow: effects(Stacking::OnePerTarget),
            drain: effects(Stacking::Separate),
            chunk_results: vec![(0, 0.0); MONSTERS.div_ceil(MONSTER_CHUNK)],
            hp: 0.0,
            deaths: 0,
        }
    }

    /// The crowd as it starts after a reset with `seed`. No allocation.
    pub fn reset(&mut self, seed: u64) {
        let mut rng = Rng::stream(seed, 1);
        // `reset`, not `clear`: the same handles as at every reset, so
        // replays hash the same effect lists (D57).
        self.monsters.reset();
        for _ in 0..MONSTERS {
            self.monsters.add(Monster::spawn(&mut rng));
        }
        self.poison.clear();
        self.slow.clear();
        self.drain.clear();
        self.chunk_results.fill((0, 0.0));
        self.hp = 0.0;
        self.deaths = 0;
    }

    /// Effects live now: poisons, slows, drains.
    #[must_use]
    pub fn effect_counts(&self) -> (usize, usize, usize) {
        (self.poison.len(), self.slow.len(), self.drain.len())
    }

    /// One tick (D110): the effect lists add up into each monster's
    /// accumulators (one pass each, dropping the expired); the monsters
    /// walk and take damage on every core, each working out what lands
    /// on it (`shots` from towers, or now and then at random); the new
    /// effects join the lists in store order; the dead are replaced; each
    /// chunk is hashed. The randomness hashes the seed, the tick and the
    /// store place, so it doesn't depend on threads (D69).
    fn tick(
        &mut self,
        jobs: &Jobs,
        dt: f32,
        seed: u64,
        tick: u64,
        shots: &[Shot],
        s: &mut CrowdScratch,
    ) {
        let n = self.monsters.len();
        for acc in [&mut s.poison, &mut s.slow, &mut s.drain] {
            acc.clear();
            acc.resize(n, 0.0);
        }
        self.poison.tick_sum(tick, &self.monsters, &mut s.poison);
        self.drain.tick_sum(tick, &self.monsters, &mut s.drain);
        self.slow.tick_max(tick, &self.monsters, &mut s.slow);

        let (poison, slow, drain) = (&s.poison, &s.slow, &s.drain);
        jobs.named(&EFFECTS).for_each_chunk(
            self.monsters.as_mut_slice(),
            MONSTER_CHUNK,
            |job, chunk| {
                for (i, m) in chunk.iter_mut().enumerate() {
                    let at = job.start + i;
                    m.hp -= (poison[at] + drain[at]) * dt;
                    let speed = 1.0 - slow[at];
                    m.x += m.vx * speed * dt;
                    m.z += m.vz * speed * dt;
                    if m.x.abs() > CROWD_HALF {
                        m.vx = -m.vx;
                    }
                    if m.z.abs() > CROWD_HALF {
                        m.vz = -m.vz;
                    }
                    m.strike = strike(m, shots, seed, tick, at);
                }
                if job.index == 0 {
                    mark_monsters(&chunk[..MARKED.min(chunk.len())]);
                }
            },
        );

        // In store order: the same lists on any thread count.
        s.dead.clear();
        for (at, m) in self.monsters.as_slice().iter().enumerate() {
            let h = self.monsters.handle_at(at);
            let v = m.strike.value;
            match m.strike.kind {
                Kind::None => {}
                Kind::Poison => self.poison.add(Effect::new(h, tick, POISON_TICKS, v)),
                Kind::Slow => {
                    self.slow
                        .add_or_merge(Effect::new(h, tick, SLOW_TICKS, v), |old, new| {
                            // The stronger stays; the later end counts.
                            let ends = old.ends.max(new.ends);
                            if new.value > old.value {
                                *old = new;
                            }
                            old.ends = ends;
                        })
                }
                Kind::Drain => self.drain.add(Effect::new(h, tick, DRAIN_TICKS, v)),
            }
            if m.hp <= 0.0 && s.dead.len() < MAX_DEATHS {
                s.dead.push(h);
            }
        }
        // The dead leave (the last monster moves into their place) and a
        // new one arrives at the end: both places snap (D112).
        s.died_at.clear();
        for (k, &h) in s.dead.iter().enumerate() {
            let at = self.monsters.index_of(h).expect("alive until now");
            let m = self.monsters.as_slice()[at];
            s.died_at.push(Vec3::new(m.x, 0.5, m.z));
            self.monsters.remove(h);
            let mut rng = Rng::new(hash64(seed ^ hash64(tick ^ ((k as u64) << 32))));
            self.monsters.add(Monster::spawn(&mut rng));
            for place in [at, self.monsters.len() - 1] {
                #[allow(clippy::cast_possible_truncation, reason = "a store place")]
                s.moved.push(place as u32);
                for acc in [&mut s.poison, &mut s.slow, &mut s.drain] {
                    acc[place] = 0.0;
                }
            }
        }
        self.deaths += s.dead.len() as u64;

        jobs.named(&DIGEST).map_chunks_into(
            self.monsters.as_slice(),
            MONSTER_CHUNK,
            &mut self.chunk_results,
            |_, chunk| {
                // Staged 100 monsters at a time: one `write_f32s` call
                // for many (D90, P1).
                let mut h = StateHasher::new();
                let mut hp = 0.0;
                let mut stage = [0.0f32; 5 * 100];
                for group in chunk.chunks(100) {
                    for (d, m) in stage.as_chunks_mut::<5>().0.iter_mut().zip(group) {
                        *d = m.fields();
                        hp += m.hp;
                    }
                    h.write_f32s(&stage[..5 * group.len()]);
                }
                (h.finish(), hp)
            },
        );
        self.hp = self.chunk_results.iter().map(|r| r.1).sum();
    }

    /// Everything the ticks change: each chunk's hash in order, the
    /// effect lists (their targets' handles included) and the counts.
    pub fn hash_into(&self, h: &mut StateHasher) {
        for &(digest, _) in &self.chunk_results {
            h.write_u64(digest);
        }
        h.write_f32(self.hp);
        h.write_usize(self.monsters.len());
        h.write_u64(self.deaths);
        self.poison.hash_into(h);
        self.slow.hash_into(h);
        self.drain.hash_into(h);
    }

    /// Monster `at`'s instance, tinted by its effects this tick (D75).
    #[must_use]
    pub fn instance(m: &Monster, poison: f32, slow: f32, drain: f32) -> Instance {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0..=255"
        )]
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        // Slowed: bluer. Poisoned: decayed. Being drained: glowing.
        let tint = Color::rgb(byte(0.9 - slow), byte(0.75 - 0.5 * slow), byte(0.55 + slow));
        Instance::new(Vec3::new(m.x, 0.45, m.z))
            .with_scale(Vec3::splat(0.5 + 0.004 * m.hp.max(0.0)))
            .with_tint(tint)
            .with_effects(InstanceEffects {
                decay: byte(poison * 0.08),
                glow: if drain > 0.0 { 90 } else { 0 },
                flash: 0,
            })
    }

    /// Writes every monster's instance into `out` (one per store place)
    /// on every core: once a tick, the GPU blends between ticks (D112).
    pub fn write_instances(&self, jobs: &Jobs, s: &CrowdScratch, out: &mut [Instance]) {
        static INSTANCES: JobName = JobName::new("crowd (instances)");
        let n = self.monsters.len();
        let all = self.monsters.as_slice();
        let (poison, slow, drain) = (&s.poison, &s.slow, &s.drain);
        jobs.named(&INSTANCES)
            .for_each_chunk(&mut out[..n], MONSTER_CHUNK, |job, chunk| {
                for (i, d) in chunk.iter_mut().enumerate() {
                    let at = job.start + i;
                    let (p, sl, dr) = (
                        poison.get(at).copied().unwrap_or(0.0),
                        slow.get(at).copied().unwrap_or(0.0),
                        drain.get(at).copied().unwrap_or(0.0),
                    );
                    *d = Crowd::instance(&all[at], p, sl, dr);
                }
            });
        out[n..].fill(Instance::default().with_scale(Vec3::ZERO));
    }
}

impl Default for Crowd {
    fn default() -> Crowd {
        Crowd::new()
    }
}

/// What lands on monster `at` this tick: the first tower whose radius it
/// is in, else now and then something at random (about 1 tick in 170).
fn strike(m: &Monster, shots: &[Shot], seed: u64, tick: u64, at: usize) -> Strike {
    for s in shots {
        let (dx, dz) = (m.x - s.x, m.z - s.z);
        if dx * dx + dz * dz < s.radius_sq {
            return Strike {
                kind: s.kind,
                value: s.value,
            };
        }
    }
    let r = hash64(seed ^ hash64(tick ^ ((at as u64) << 24)));
    #[allow(clippy::cast_precision_loss, reason = "24 bits: exact")]
    let amount = ((r >> 40) as f32) * (1.0 / 16_777_216.0);
    let (kind, value) = match r & 1023 {
        0..=2 => (Kind::Poison, 2.0 + 6.0 * amount),
        3..=4 => (Kind::Slow, 0.2 + 0.5 * amount),
        5 => (Kind::Drain, 5.0 + 10.0 * amount),
        _ => return Strike::default(),
    };
    Strike { kind, value }
}

/// Debug draw from inside a job (D53, D71): crosses on the first monsters
/// of chunk 0 and a label saying which thread ran it.
fn mark_monsters(ms: &[Monster]) {
    let orange = Color::rgb(255, 160, 40);
    for m in ms {
        debug::cross(Vec3::new(m.x, 0.5, m.z), 0.6, orange);
    }
    if let Some(m) = ms.first() {
        let who = if kiln::jobs::is_worker() {
            "chunk 0: a job worker"
        } else {
            "chunk 0: the main thread"
        };
        debug::text(Vec3::new(m.x, 2.0, m.z), orange, who);
    }
}

/// A tower from the scene: it puts its effect on the monsters within its
/// radius every `every` ticks.
#[derive(Clone, Copy, Debug)]
pub struct Tower {
    /// Its record's place in the scene: the id a save game uses.
    pub record: u32,
    /// Its node in the arena's hierarchy.
    pub node: NodeHandle,
    /// The model that draws it.
    pub model: Name,
    kind: Kind,
    radius: f32,
    power: f32,
    every: u32,
}

/// A prop from the scene: drawn only, but it may hang under a tower and
/// move with it.
#[derive(Clone, Copy, Debug)]
pub struct Prop {
    /// Its node in the arena's hierarchy.
    pub node: NodeHandle,
    /// The model that draws it.
    pub model: Name,
}

/// The things a scene spawned: a hierarchy of nodes, towers and props
/// naming theirs. Plain data, cloned into snapshots (D113).
#[derive(Clone, Debug, Default)]
pub struct Arena {
    /// Every node, parents before children (D111).
    pub tree: Hierarchy,
    /// The towers.
    pub towers: Store<Tower>,
    /// The props.
    pub props: Store<Prop>,
    /// The tower G picked up.
    carrying: Option<Handle<Tower>>,
    /// Counts up each time the arena is spawned again: what is drawn is
    /// placed again from scratch.
    pub epoch: u64,
    /// The scene's version it was spawned from.
    pub scene_version: u64,
}

/// The sandbox's spawners (D113): `tower` and `prop`.
#[must_use]
pub fn spawners() -> Spawners<Arena> {
    let mut s = Spawners::new();
    s.add(name!("tower"), spawn_tower)
        .add(name!("prop"), spawn_prop);
    s
}

fn spawn_tower(a: &mut Arena, s: &Spawn<'_>) -> Option<NodeHandle> {
    let kind = match s.name_param(name!("effect")) {
        Some(e) if e == name!("slow") => Kind::Slow,
        Some(e) if e == name!("drain") => Kind::Drain,
        _ => Kind::Poison,
    };
    let node = a.tree.add(s.parent, s.local);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a tick count from a file, clamped"
    )]
    let every = s.number_or(name!("every"), 30.0).clamp(1.0, 600.0) as u32;
    #[allow(clippy::cast_possible_truncation, reason = "a scene's record count")]
    a.towers.add(Tower {
        record: s.index as u32,
        node,
        model: s.model,
        kind,
        radius: s.number_or(name!("radius"), 8.0),
        power: s.number_or(name!("power"), 4.0),
        every,
    });
    Some(node)
}

fn spawn_prop(a: &mut Arena, s: &Spawn<'_>) -> Option<NodeHandle> {
    let node = a.tree.add(s.parent, s.local);
    a.props.add(Prop {
        node,
        model: s.model,
    });
    Some(node)
}

impl Arena {
    /// Spawns everything in `scene` (or nothing), replacing what was
    /// there. Unknown kinds are listed in `problems`. Allocates: at a
    /// reset only.
    pub fn spawn(
        &mut self,
        spawners: &mut Spawners<Arena>,
        scene: Option<(SceneView<'_>, u64)>,
        problems: &mut String,
    ) {
        self.tree.reset();
        self.towers.reset();
        self.props.reset();
        self.carrying = None;
        self.epoch += 1;
        problems.clear();
        if let Some((scene, version)) = scene {
            spawners.spawn(self, &scene, 0..=u32::MAX, problems);
            self.scene_version = version;
        }
        self.tree.update();
    }

    /// One tick: G picks up the nearest tower within 12 m or puts it
    /// down; a carried tower follows the camera; the towers due fire.
    /// Returns them in `shots`.
    fn tick(&mut self, grab: bool, camera: &Camera, tick: u64, shots: &mut Vec<Shot>) {
        let eye = camera.position;
        let (s, c) = sin_cos(camera.yaw);
        let ahead = Vec3::new(-s, 0.0, -c);
        if grab {
            self.carrying = match self.carrying {
                Some(_) => None,
                None => {
                    let mut best = (144.0, None);
                    for (h, t) in self.towers.iter() {
                        let p = self.tree.world(t.node).map_or(Vec3::ZERO, |w| w.position);
                        let d = Vec3::new(p.x - eye.x, 0.0, p.z - eye.z).length_squared();
                        if d < best.0 {
                            best = (d, Some(h));
                        }
                    }
                    best.1
                }
            };
        }
        if let Some(t) = self.carrying.and_then(|h| self.towers.get(h)) {
            let to = eye + ahead * 6.0;
            // A tower under another node keeps its offset: carry the root.
            let mut node = t.node;
            while let Some(p) = self.tree.parent(node) {
                node = p;
            }
            if let Some(mut local) = self.tree.local(node) {
                local.position = Vec3::new(to.x, local.position.y, to.z);
                self.tree.set_local(node, local);
            }
        }
        self.tree.update();
        shots.clear();
        for (_, t) in self.towers.iter() {
            if !tick.is_multiple_of(u64::from(t.every)) || shots.len() == MAX_SHOTS {
                continue;
            }
            let p = self.tree.world(t.node).map_or(Vec3::ZERO, |w| w.position);
            shots.push(Shot {
                x: p.x,
                z: p.z,
                radius_sq: t.radius * t.radius,
                kind: t.kind,
                value: t.power,
            });
        }
    }

    /// Each tower's reach, and a label, as debug shapes.
    fn debug_shapes(&self, label: &mut String) {
        for (h, t) in self.towers.iter() {
            let Some(w) = self.tree.world(t.node) else {
                continue;
            };
            let color = match t.kind {
                Kind::Slow => Color::rgba(90, 160, 255, 120),
                Kind::Drain => Color::rgba(255, 90, 220, 120),
                _ => Color::rgba(120, 255, 90, 120),
            };
            debug::sphere(w.position, t.radius, color);
            label.clear();
            let what = match t.kind {
                Kind::Slow => "slow",
                Kind::Drain => "drain",
                _ => "poison",
            };
            let carried = if self.carrying == Some(h) {
                " (carried: G drops)"
            } else {
                ""
            };
            let _ = write!(label, "tower {}: {what}{carried}", t.record);
            debug::text(w.position + Vec3::Y * 3.0, color, label);
        }
    }

    /// The arena's state for the hash: every node's world transform and
    /// which tower is carried.
    pub fn hash_into(&self, h: &mut StateHasher) {
        for (_, w) in self.tree.iter() {
            h.write_vec3(w.position);
            h.write_f32s(&[w.rotation.x, w.rotation.y, w.rotation.z, w.rotation.w]);
            h.write_vec3(w.scale);
        }
        h.write_u64(self.carrying.map_or(0, Handle::to_bits));
        // Not the epoch: it counts spawns for drawing, across resets.
    }
}

/// The ticks' scratch for the arena.
#[derive(Debug)]
pub struct ArenaScratch {
    shots: Vec<Shot>,
    label: String,
}

impl Default for ArenaScratch {
    fn default() -> ArenaScratch {
        ArenaScratch {
            shots: Vec::with_capacity(MAX_SHOTS),
            label: String::with_capacity(64),
        }
    }
}

/// One tick of the arena and the crowd.
#[allow(
    clippy::too_many_arguments,
    reason = "the tick's parts, borrowed apart"
)]
pub fn tick(
    arena: &mut Arena,
    crowd: &mut Crowd,
    jobs: &Jobs,
    camera: &Camera,
    grab: bool,
    (dt, seed, tick): (f32, u64, u64),
    a: &mut ArenaScratch,
    c: &mut CrowdScratch,
) {
    arena.tick(grab, camera, tick, &mut a.shots);
    arena.debug_shapes(&mut a.label);
    crowd.tick(jobs, dt, seed, tick, &a.shots, c);
}

// Save game fields (D113). Never change or reuse a number.
const SAVE_VERSION: u32 = 1;
const F_CAMERA_POSITION: u32 = 1;
const F_CAMERA_YAW: u32 = 2;
const F_CAMERA_PITCH: u32 = 3;
const F_TIME: u32 = 4;
const F_SEED: u32 = 5;
const F_TOWER: u32 = 6;
const F_TOWER_RECORD: u32 = 1;
const F_TOWER_POSITION: u32 = 2;
const F_MONSTERS: u32 = 7;
const F_TICK: u32 = 8;
const F_DEATHS: u32 = 9;
const F_PLAYER_POSITION: u32 = 10;
const F_PLAYER_VY: u32 = 11;
const F_PLAYER_GROUNDED: u32 = 12;
const F_WALKING: u32 = 13;

/// The save game's name check.
const GAME: Name = name!("sandbox");

/// What a save game holds beyond the arena and the crowd.
#[derive(Clone, Copy, Debug)]
pub struct Saved {
    /// The camera's place and turn.
    pub camera: Camera,
    /// Simulated seconds.
    pub time: f32,
    /// The run's seed.
    pub seed: u64,
    /// The walking character (Phase 13).
    pub player: crate::course::Player,
    /// Whether the camera follows it.
    pub walking: bool,
}

/// Writes a save game: the camera, the time and seed, the character,
/// each tower's place
/// (by its scene record, the id given at save time), and every monster
/// (their effects in flight are not kept: they would have worn off).
#[must_use]
pub fn save_game(saved: &Saved, tick: u64, arena: &Arena, crowd: &Crowd) -> Vec<u8> {
    let mut w = SaveWriter::new(GAME, SAVE_VERSION);
    let c = &saved.camera;
    w.vec3(F_CAMERA_POSITION, c.position)
        .f32(F_CAMERA_YAW, c.yaw)
        .f32(F_CAMERA_PITCH, c.pitch)
        .f32(F_TIME, saved.time)
        .u64(F_SEED, saved.seed)
        .u64(F_TICK, tick)
        .u64(F_DEATHS, crowd.deaths)
        .vec3(F_PLAYER_POSITION, saved.player.position)
        .f32(F_PLAYER_VY, saved.player.vy)
        .u32(F_PLAYER_GROUNDED, u32::from(saved.player.grounded))
        .u32(F_WALKING, u32::from(saved.walking));
    for (_, t) in arena.towers.iter() {
        // Saved as roots' places: a tower under another node moves with it.
        let p = arena.tree.local(t.node).map_or(Vec3::ZERO, |l| l.position);
        w.begin(F_TOWER)
            .u32(F_TOWER_RECORD, t.record)
            .vec3(F_TOWER_POSITION, p)
            .end();
    }
    let mut packed = Vec::with_capacity(5 * crowd.monsters.len());
    for m in crowd.monsters.as_slice() {
        packed.extend_from_slice(&m.fields());
    }
    w.f32s(F_MONSTERS, &packed);
    w.finish()
}

/// Reads a save game into the arena (towers found by record), the crowd
/// (replaced whole; effects cleared) and `saved`. Fields it doesn't know
/// are skipped; missing ones keep what is there.
///
/// # Errors
/// If it isn't a good save of this game.
pub fn load_game(
    bytes: &[u8],
    saved: &mut Saved,
    arena: &mut Arena,
    crowd: &mut Crowd,
) -> Result<(), SaveError> {
    let file = SaveFile::read(bytes, GAME)?;
    // Check every field before changing anything.
    for f in file.fields() {
        f?;
    }
    let c = &mut saved.camera;
    for f in file.fields().flatten() {
        match f.number {
            F_CAMERA_POSITION => c.position = f.vec3().unwrap_or(c.position),
            F_CAMERA_YAW => c.yaw = f.f32().unwrap_or(c.yaw),
            F_CAMERA_PITCH => c.pitch = f.f32().unwrap_or(c.pitch),
            F_TIME => saved.time = f.f32().unwrap_or(saved.time),
            F_SEED => saved.seed = f.u64().unwrap_or(saved.seed),
            F_DEATHS => crowd.deaths = f.u64().unwrap_or(crowd.deaths),
            F_PLAYER_POSITION => {
                saved.player.position = f.vec3().unwrap_or(saved.player.position);
            }
            F_PLAYER_VY => saved.player.vy = f.f32().unwrap_or(saved.player.vy),
            F_PLAYER_GROUNDED => {
                saved.player.grounded = f.u32().map_or(saved.player.grounded, |v| v != 0);
            }
            F_WALKING => saved.walking = f.u32().map_or(saved.walking, |v| v != 0),
            F_TOWER => {
                let (mut record, mut at) = (None, None);
                for g in f.message().into_iter().flatten().flatten() {
                    match g.number {
                        F_TOWER_RECORD => record = g.u32(),
                        F_TOWER_POSITION => at = g.vec3(),
                        _ => {}
                    }
                }
                let tower = arena
                    .towers
                    .iter()
                    .find(|(_, t)| Some(t.record) == record)
                    .map(|(_, t)| t.node);
                if let (Some(node), Some(at)) = (tower, at)
                    && let Some(mut local) = arena.tree.local(node)
                {
                    local.position = at;
                    arena.tree.set_local(node, local);
                }
            }
            F_MONSTERS => {
                if let Some(values) = f.f32s() {
                    crowd.monsters.clear();
                    crowd.poison.clear();
                    crowd.slow.clear();
                    crowd.drain.clear();
                    let values: Vec<f32> = values.collect();
                    for m in values.as_chunks::<5>().0.iter().take(MONSTERS) {
                        crowd.monsters.add(Monster::from_fields(*m));
                    }
                }
            }
            _ => {}
        }
    }
    arena.carrying = None;
    arena.tree.update();
    Ok(())
}

/// The transform a tower or prop is drawn at.
#[must_use]
pub fn world_of(arena: &Arena, node: NodeHandle) -> Transform {
    arena.tree.world(node).unwrap_or(Transform::IDENTITY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln::jobs::JobsConfig;

    /// 25 s of crowd with two towers: monsters die and are replaced, the
    /// effect lists stay inside their room, and the result is the same
    /// bits on 1 and 4 threads (D69).
    #[test]
    fn the_crowd_churns_the_same_on_any_thread_count() {
        let shots = [
            Shot {
                x: 0.0,
                z: 0.0,
                radius_sq: 400.0,
                kind: Kind::Poison,
                value: 20.0,
            },
            Shot {
                x: 30.0,
                z: 0.0,
                radius_sq: 100.0,
                kind: Kind::Slow,
                value: 0.8,
            },
        ];
        let run = |workers| {
            let jobs = Jobs::new(&JobsConfig {
                workers: Some(workers),
                ..JobsConfig::default()
            });
            let mut crowd = Crowd::new();
            let mut s = CrowdScratch::new();
            crowd.reset(5);
            let mut churned = 0;
            for tick in 0..1_500 {
                let fire = if tick % 30 == 0 { &shots[..] } else { &[] };
                crowd.tick(&jobs, 1.0 / 60.0, 5, tick, fire, &mut s);
                churned += s.moved.len();
                s.moved.clear();
            }
            let mut h = StateHasher::new();
            crowd.hash_into(&mut h);
            (h.finish(), crowd.deaths, churned, crowd.effect_counts())
        };
        let one = run(0);
        assert!(one.1 > 100, "monsters died: {one:?}");
        assert_eq!(one.2 as u64, 2 * one.1, "two places snap per death");
        assert!(one.3.0 < MAX_EFFECTS && one.3.1 <= MONSTERS, "{one:?}");
        assert_eq!(run(3), one);
    }
}
