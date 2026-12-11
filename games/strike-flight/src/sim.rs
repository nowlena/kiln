//! The simulation: everything a run's outcome depends on, stepped once a
//! tick from the tick's controls. Nothing here draws, plays sound or
//! reads the clock; the same seed and controls give the same bits on
//! every OS and thread count (Phase 8).
//!
//! Flyers live in **play-area coordinates** (D133): `x` across, −18 to
//! 18; `z` down the screen, −10.125 to 10.125 (stored in a `Vec2`'s `y`).
//! Ground things live in world coordinates and are seen through the
//! camera's perspective: [`ground_to_play`] says where one appears on
//! the flight plane, which is where shots hit it and its bullets start.
//!
//! Everything is kept in fixed **slots** ([`Slots`]): a thing keeps its
//! slot for life, so the slot number is also its instance (drawn between
//! ticks by the GPU, D112), and spawning and dying never allocate.

use crate::level::{Kind, Path, Script, SpawnRecord};
use crate::pattern::{Emitter, PatternId};
use kiln::StateHasher;
use kiln::math::{Rng, Vec2, Vec3, sin_cos};

/// Half the play area's width, in metres (D132).
pub const HALF_W: f32 = 18.0;
/// Half the play area's height.
pub const HALF_H: f32 = 10.125;
/// The flight plane's height above the ground.
pub const FLY: f32 = 4.0;
/// The camera's height above the flight plane (D132).
pub const CAM_HEIGHT: f32 = 27.4;
/// How far the camera sits behind the play area's centre (toward +z).
pub const CAM_BACK: f32 = 12.2;
/// How much smaller the ground looks than the flight plane: things on
/// the ground are this much nearer the camera's line of sight.
pub const GROUND_SCALE: f32 = CAM_HEIGHT / (CAM_HEIGHT + FLY);

/// The player's hitbox radius (D135).
pub const PLAYER_HITBOX: f32 = 0.15;
/// An enemy bullet's core radius: what hits (D131, D135).
pub const BULLET_CORE: f32 = 0.13;
/// Ticks between the gun's volleys (D135: 15 a second).
const GUN_EVERY: u8 = 4;
/// The player's shots, metres a tick.
const SHOT_SPEED: f32 = 0.55;
/// Ticks an enemy must be inside the play area before it fires (D135).
const HOLD_FIRE: u16 = 60;
/// Ticks of invulnerability after a respawn (D135).
const RESPAWN_SAFE: u16 = 120;
/// Ticks between dying and coming back.
const RESPAWN_AFTER: u16 = 90;
/// Ticks a bomb lasts (and its invulnerability).
const BOMB_TICKS: u16 = 75;
/// Lives and bombs at the start.
const LIVES: u8 = 3;
const BOMBS: u8 = 3;
/// The highest weapon level.
pub const MAX_POWER: u8 = 3;
/// Ticks from the boss's death to the run's end.
const CLEAR_AFTER: u64 = 200;
/// Scores that give an extra life, once each.
pub const EXTENDS: [u64; 3] = [30_000, 80_000, 150_000];

/// Where a point on the ground (world `x`, world `z` in `y`) appears on
/// the flight plane, in play-area coordinates, at scroll `scroll`.
#[must_use]
pub fn ground_to_play(world: Vec2, scroll: f32) -> Vec2 {
    let gz = world.y + scroll;
    Vec2::new(
        world.x * GROUND_SCALE,
        CAM_BACK + (gz - CAM_BACK) * GROUND_SCALE,
    )
}

/// The ground point that appears at play-area point `p` at `scroll`.
#[must_use]
pub fn play_to_ground(p: Vec2, scroll: f32) -> Vec2 {
    let gz = CAM_BACK + (p.y - CAM_BACK) / GROUND_SCALE;
    Vec2::new(p.x / GROUND_SCALE, gz - scroll)
}

/// Fixed slots of `T`: a thing keeps its slot from spawn to death.
/// Spawning takes the most recently freed slot (deterministic), or none
/// when full (counted in `dropped`).
#[derive(Clone, Debug)]
pub struct Slots<T> {
    items: Vec<Option<T>>,
    free: Vec<u16>,
    /// Spawns refused because every slot was taken.
    pub dropped: u32,
}

impl<T: Copy> Slots<T> {
    /// `n` empty slots.
    #[must_use]
    pub fn new(n: usize) -> Slots<T> {
        assert!(n <= usize::from(u16::MAX));
        let mut s = Slots {
            items: vec![None; n],
            free: Vec::with_capacity(n),
            dropped: 0,
        };
        s.reset();
        s
    }

    /// Every slot empty again, the free list in its starting order.
    /// Allocates nothing.
    pub fn reset(&mut self) {
        self.items.fill(None);
        self.free.clear();
        #[allow(clippy::cast_possible_truncation, reason = "checked in new")]
        self.free.extend((0..self.items.len() as u16).rev());
        self.dropped = 0;
    }

    /// Puts `t` in a free slot and returns it, or `None` if full.
    pub fn spawn(&mut self, t: T) -> Option<usize> {
        if let Some(i) = self.free.pop() {
            self.items[usize::from(i)] = Some(t);
            Some(usize::from(i))
        } else {
            self.dropped += 1;
            None
        }
    }

    /// Empties slot `i` (nothing if it was empty).
    pub fn kill(&mut self, i: usize) {
        if self.items[i].take().is_some() {
            #[allow(clippy::cast_possible_truncation, reason = "checked in new")]
            self.free.push(i as u16);
        }
    }

    /// Empties every slot (in slot order, so the free list is the same
    /// every time).
    pub fn kill_all(&mut self) {
        for i in (0..self.items.len()).rev() {
            self.kill(i);
        }
    }

    /// The slot count.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.items.len()
    }

    /// Every slot, `None` where empty.
    #[must_use]
    pub fn slots(&self) -> &[Option<T>] {
        &self.items
    }

    /// Live things and their slots, in slot order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &T)> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.as_ref().map(|t| (i, t)))
    }

    /// The thing in slot `i`, if any.
    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.items[i].as_mut()
    }

    /// How many are alive.
    #[must_use]
    pub fn alive(&self) -> usize {
        self.items.len() - self.free.len()
    }
}

/// The player's ship.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Player {
    /// Where (play-area coordinates).
    pub pos: Vec2,
    /// Flying (false while waiting to respawn, or after the last life).
    pub alive: bool,
    /// Ticks until it respawns.
    pub respawn: u16,
    /// Ticks of invulnerability left.
    pub safe: u16,
    /// Weapon level, 0 to [`MAX_POWER`].
    pub power: u8,
    /// Lives left, counting this one.
    pub lives: u8,
    /// Bombs left.
    pub bombs: u8,
    /// Ticks until the gun can fire.
    pub gun: u8,
    /// Roll in radians, for drawing: leans into sideways moves.
    pub bank: f32,
    /// The tick it last (re)appeared: drawn there, not slid from before.
    pub born: u64,
}

/// An enemy. Fliers' `pos` is play-area coordinates; a turret's is
/// recomputed from `ground` each tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Enemy {
    /// Its level record: kind, path, patterns, options.
    pub rec: SpawnRecord,
    /// Where (play-area coordinates).
    pub pos: Vec2,
    /// A turret's place on the ground (world x, z).
    pub ground: Vec2,
    /// Which way it faces (unit, play-area): drawing, and turrets' aim.
    pub face: Vec2,
    /// Hit points left.
    pub hp: u16,
    /// Ticks since it spawned.
    pub age: u32,
    /// Ticks spent inside the play area (it fires after 60, `HOLD_FIRE`).
    pub inside: u16,
    /// A path's own timer (`hover`: ticks held).
    pub timer: u16,
    /// Its pattern's state.
    pub emitter: Emitter,
    /// Which of its patterns runs (bosses change at half and a quarter).
    pub stage: u8,
    /// Ticks of hit flash left.
    pub flash: u8,
    /// The tick it spawned.
    pub born: u64,
}

/// An enemy bullet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bullet {
    /// Where.
    pub pos: Vec2,
    /// Metres a tick.
    pub vel: Vec2,
    /// The tick it was fired.
    pub born: u64,
}

/// One of the player's shots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// Where.
    pub pos: Vec2,
    /// Metres a tick.
    pub vel: Vec2,
    /// The tick it was fired.
    pub born: u64,
}

/// A weapon pickup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pickup {
    /// Where.
    pub pos: Vec2,
    /// The tick it appeared.
    pub born: u64,
}

/// What an explosion's shard looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShardColor {
    /// Enemy red.
    Red,
    /// Charcoal debris.
    Dark,
    /// White-hot (never yellow or orange: those are bullets, D131).
    Hot,
    /// The player's blue.
    Blue,
}

/// A piece of an explosion. Simulation too, so rewinds and replays show
/// the same explosions; nothing reads it back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shard {
    /// Where: play-area x, height above the flight plane, play-area z;
    /// for a ground shard, world x, height above the ground, world z.
    pub pos: Vec3,
    /// Metres a tick.
    pub vel: Vec3,
    /// Ticks lived, and the ticks it lives.
    pub age: u16,
    /// Ticks it lives.
    pub life: u16,
    /// Size multiplier.
    pub size: f32,
    /// Its look.
    pub color: ShardColor,
    /// On the ground (world coordinates) rather than the flight plane.
    pub on_ground: bool,
    /// The tick it appeared.
    pub born: u64,
}

/// Where the run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Playing.
    Playing,
    /// The last life was lost at this tick.
    GameOver(u64),
    /// The boss was destroyed; the run ended at this tick.
    Cleared(u64),
}

/// Something that happened this tick, for sound and the screen. Not
/// simulation state: rebuilt every tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// The gun fired.
    Fire,
    /// A shot hit an enemy that lived.
    Hit(Vec2),
    /// An enemy was destroyed.
    Destroyed(Kind, Vec2),
    /// The player was hit.
    PlayerDied(Vec2),
    /// A pickup was taken; the new weapon level.
    Powerup(u8),
    /// A bomb went off.
    Bomb,
    /// The boss is destroyed: the run is won.
    BossDown,
    /// An extra life, for the score.
    Extend,
}

/// The tick's controls, from the actions (D47).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Controls {
    /// −1 to 1 on each axis (y down the screen).
    pub dir: Vec2,
    /// The gun is held.
    pub fire: bool,
    /// The bomb was pressed this tick.
    pub bomb: bool,
    /// Slow, precise movement.
    pub slow: bool,
}

/// The whole simulation.
#[derive(Clone, Debug)]
pub struct Sim {
    /// Ticks since the run started.
    pub tick: u64,
    /// The run's seed.
    pub seed: u64,
    rng: Rng,
    /// The player.
    pub player: Player,
    /// Enemies, one slot array per kind ([`Kind::ALL`] order).
    pub enemies: [Slots<Enemy>; 5],
    /// Enemy bullets.
    pub bullets: Slots<Bullet>,
    /// The player's shots.
    pub shots: Slots<Shot>,
    /// Weapon pickups.
    pub pickups: Slots<Pickup>,
    /// Explosion pieces.
    pub shards: Slots<Shard>,
    /// The next spawn record to run.
    pub next_spawn: usize,
    /// Points.
    pub score: u64,
    /// Where the run stands.
    pub phase: Phase,
    /// The bomb going off: where, and ticks since (0: none).
    pub bomb: (Vec2, u16),
    /// The tick the boss died.
    pub boss_down: Option<u64>,
    /// Enemies destroyed.
    pub kills: u32,
    /// Extra lives given so far ([`EXTENDS`]).
    pub extends: u8,
    /// This tick's events (not hashed: derived).
    pub events: Vec<Event>,
}

/// The unit vector straight down the screen.
const DOWN: Vec2 = Vec2::new(0.0, 1.0);

impl Default for Sim {
    fn default() -> Sim {
        Sim::new()
    }
}

impl Sim {
    /// A simulation with every slot made, ready for [`reset`](Sim::reset).
    #[must_use]
    pub fn new() -> Sim {
        let mut s = Sim {
            tick: 0,
            seed: 0,
            rng: Rng::new(0),
            player: Player {
                pos: Vec2::ZERO,
                alive: true,
                respawn: 0,
                safe: 0,
                power: 0,
                lives: LIVES,
                bombs: BOMBS,
                gun: 0,
                bank: 0.0,
                born: 0,
            },
            enemies: Kind::ALL.map(|k| Slots::new(k.slots())),
            bullets: Slots::new(1024),
            shots: Slots::new(256),
            pickups: Slots::new(8),
            shards: Slots::new(768),
            next_spawn: 0,
            score: 0,
            phase: Phase::Playing,
            bomb: (Vec2::ZERO, 0),
            boss_down: None,
            kills: 0,
            extends: 0,
            events: Vec::with_capacity(256),
        };
        s.reset(0);
        s
    }

    /// The start of a run with `seed`. Allocates nothing.
    pub fn reset(&mut self, seed: u64) {
        self.tick = 0;
        self.seed = seed;
        self.rng = Rng::stream(seed, 1);
        self.player = Player {
            pos: Vec2::new(0.0, 7.0),
            alive: true,
            respawn: 0,
            safe: RESPAWN_SAFE,
            power: 0,
            lives: LIVES,
            bombs: BOMBS,
            gun: 0,
            bank: 0.0,
            born: 0,
        };
        for e in &mut self.enemies {
            e.reset();
        }
        self.bullets.reset();
        self.shots.reset();
        self.pickups.reset();
        self.shards.reset();
        self.next_spawn = 0;
        self.score = 0;
        self.phase = Phase::Playing;
        self.bomb = (Vec2::ZERO, 0);
        self.boss_down = None;
        self.kills = 0;
        self.extends = 0;
        self.events.clear();
    }

    /// Metres scrolled at tick `tick` (D133: from the tick count, never
    /// added up).
    #[must_use]
    #[allow(
        clippy::cast_precision_loss,
        reason = "exact below 2^24 ticks (77 hours)"
    )]
    pub fn scroll_at(script: &Script, tick: u64) -> f32 {
        tick as f32 * script.speed
    }

    /// Metres scrolled now.
    #[must_use]
    pub fn scroll(&self, script: &Script) -> f32 {
        Sim::scroll_at(script, self.tick)
    }

    /// Enemy bullets in flight.
    #[must_use]
    pub fn bullet_count(&self) -> usize {
        self.bullets.alive()
    }

    /// One tick.
    pub fn step(&mut self, script: &Script, c: Controls) {
        self.events.clear();
        let scroll = self.scroll(script);
        if self.phase == Phase::Playing {
            self.spawn_due(script, scroll);
        }
        self.move_player(c);
        self.move_enemies(script, scroll);
        self.move_projectiles();
        self.hit_enemies();
        self.hit_player();
        self.take_pickups();
        self.age_shards();
        self.run_bomb();
        self.check_phase();
        self.tick += 1;
    }

    fn spawn_due(&mut self, script: &Script, scroll: f32) {
        while let Some(r) = script.spawns.get(self.next_spawn) {
            if r.at > scroll {
                break;
            }
            self.next_spawn += 1;
            let start = Vec2::new(r.x, -HALF_H - 1.0 - r.kind.radius());
            let ground = if r.path == Path::Ground {
                play_to_ground(start, scroll)
            } else {
                Vec2::ZERO
            };
            let e = Enemy {
                rec: *r,
                pos: start,
                ground,
                face: DOWN,
                hp: r.hp,
                age: 0,
                inside: 0,
                timer: 0,
                emitter: Emitter::default(),
                stage: 0,
                flash: 0,
                born: self.tick,
            };
            let k = Kind::ALL.iter().position(|&k| k == r.kind).unwrap_or(0);
            self.enemies[k].spawn(e);
        }
    }

    fn move_player(&mut self, c: Controls) {
        let p = &mut self.player;
        p.gun = p.gun.saturating_sub(1);
        p.safe = p.safe.saturating_sub(1);
        if !p.alive {
            if p.lives > 0 && self.phase == Phase::Playing {
                p.respawn = p.respawn.saturating_sub(1);
                if p.respawn == 0 {
                    p.alive = true;
                    p.pos = Vec2::new(0.0, 7.0);
                    p.safe = RESPAWN_SAFE;
                    p.bombs = BOMBS;
                    p.born = self.tick;
                }
            }
            return;
        }
        let mut dir = Vec2::new(c.dir.x.clamp(-1.0, 1.0), c.dir.y.clamp(-1.0, 1.0));
        let len2 = dir.length_squared();
        if len2 > 1.0 {
            dir *= 1.0 / len2.sqrt();
        }
        let speed = if c.slow { 6.0 / 60.0 } else { 13.0 / 60.0 };
        p.pos += dir * speed;
        p.pos.x = p.pos.x.clamp(-HALF_W + 1.2, HALF_W - 1.2);
        p.pos.y = p.pos.y.clamp(-HALF_H + 1.2, HALF_H - 1.2);
        p.bank += (-dir.x * 0.55 - p.bank) * 0.2;
        if c.fire && p.gun == 0 && self.phase == Phase::Playing {
            p.gun = GUN_EVERY;
            let at = p.pos;
            let power = p.power;
            // Pairs: offset across, angle out (radians).
            let pairs: [(f32, f32); 4] = [(0.28, 0.0), (0.75, 0.06), (1.1, 0.16), (1.3, 0.3)];
            for &(dx, angle) in &pairs[..=usize::from(power)] {
                for side in [-1.0f32, 1.0] {
                    let (s, co) = sin_cos(angle * side);
                    self.shots.spawn(Shot {
                        pos: at + Vec2::new(dx * side, -0.9),
                        vel: Vec2::new(s, -co) * SHOT_SPEED,
                        born: self.tick,
                    });
                }
            }
            self.events.push(Event::Fire);
        }
        let p = &mut self.player;
        if c.bomb && p.bombs > 0 && self.bomb.1 == 0 && self.phase == Phase::Playing {
            p.bombs -= 1;
            p.safe = p.safe.max(BOMB_TICKS + 15);
            self.bomb = (p.pos, 1);
            self.events.push(Event::Bomb);
            self.cancel_bullets();
        }
    }

    /// Clears every enemy bullet (a bomb, a death; D135), 10 points each
    /// for a bomb.
    fn cancel_bullets(&mut self) {
        self.bullets.kill_all();
    }

    #[allow(clippy::too_many_lines, reason = "one match arm per path")]
    fn move_enemies(&mut self, script: &Script, scroll: f32) {
        let target = self.player.pos;
        let firing = self.player.alive && self.phase == Phase::Playing;
        let Sim {
            enemies,
            bullets,
            tick,
            ..
        } = self;
        for slots in enemies.iter_mut() {
            for i in 0..slots.capacity() {
                let Some(e) = slots.get_mut(i) else { continue };
                e.age += 1;
                e.flash = e.flash.saturating_sub(1);
                let r = e.rec;
                #[allow(clippy::cast_precision_loss, reason = "ages are small")]
                let age = e.age as f32;
                let mut gone = false;
                match r.path {
                    Path::Dive => {
                        e.pos.y += r.speed;
                        e.face = DOWN;
                    }
                    Path::Sweep => {
                        let turn = r.side * (age * 0.011).min(1.35);
                        let (s, c) = sin_cos(turn);
                        let v = Vec2::new(s, c) * r.speed;
                        e.pos += v;
                        e.face = Vec2::new(s, c);
                    }
                    Path::Hover | Path::Boss => {
                        if e.pos.y < r.hold && e.timer == 0 {
                            // Come in, slowing near the line.
                            let left = r.hold - e.pos.y;
                            e.pos.y += r.speed.min(left * 0.06 + 0.01);
                            e.face = DOWN;
                        } else {
                            e.timer = e.timer.saturating_add(1);
                            let sway = matches!(r.kind, Kind::Bomber | Kind::Boss);
                            if sway {
                                let (s, _) = sin_cos(f32::from(e.timer) * 0.012);
                                let want = r.x * 0.3 + s * 7.0;
                                e.pos.x += (want - e.pos.x) * 0.02;
                            }
                            if r.path == Path::Hover && e.timer > r.stay {
                                e.pos.y -= r.speed * 0.8;
                                gone = e.pos.y < -HALF_H - 4.0;
                            }
                        }
                    }
                    Path::Ground => {
                        e.pos = ground_to_play(e.ground, scroll);
                        let d = target - e.pos;
                        let len = d.length();
                        if len > 1e-3 {
                            let want = d * (1.0 / len);
                            e.face = (e.face + (want - e.face) * 0.08).normalize_or_zero();
                        }
                    }
                }
                gone |= e.pos.y > HALF_H + 5.0 || e.pos.x.abs() > HALF_W + 6.0;
                if gone {
                    slots.kill(i);
                    continue;
                }
                let inside = e.pos.x.abs() < HALF_W && e.pos.y.abs() < HALF_H;
                if inside {
                    e.inside = e.inside.saturating_add(1);
                }
                // Bosses change pattern at half and a quarter of their hp.
                let stage = if e.hp * 4 < r.hp {
                    2
                } else if e.hp * 2 < r.hp {
                    1
                } else {
                    0
                };
                if stage != e.stage {
                    e.stage = stage;
                    e.emitter = Emitter::default();
                }
                let pattern = r.patterns[usize::from(e.stage)];
                if inside && firing && e.inside >= HOLD_FIRE && pattern != PatternId::NONE {
                    let born = *tick;
                    // Turrets fire from their barrels' ends.
                    let from = if r.kind == Kind::Turret {
                        e.pos + e.face * 1.0
                    } else {
                        e.pos
                    };
                    script
                        .patterns
                        .step(pattern, &mut e.emitter, from, target, |s| {
                            bullets.spawn(Bullet {
                                pos: s.at,
                                vel: s.vel,
                                born,
                            });
                        });
                }
            }
        }
    }

    fn move_projectiles(&mut self) {
        let out = |p: Vec2| p.x.abs() > HALF_W + 0.5 || p.y.abs() > HALF_H + 0.5;
        for i in 0..self.bullets.capacity() {
            if let Some(b) = self.bullets.get_mut(i) {
                b.pos += b.vel;
                if out(b.pos) {
                    self.bullets.kill(i);
                }
            }
        }
        for i in 0..self.shots.capacity() {
            if let Some(s) = self.shots.get_mut(i) {
                s.pos += s.vel;
                if out(s.pos) {
                    self.shots.kill(i);
                }
            }
        }
        for i in 0..self.pickups.capacity() {
            if let Some(p) = self.pickups.get_mut(i) {
                #[allow(clippy::cast_precision_loss, reason = "a short age")]
                let age = (self.tick - p.born) as f32;
                let (s, _) = sin_cos(age * 0.05);
                p.pos += Vec2::new(s * 0.03, 0.022);
                if p.pos.y > HALF_H + 1.0 {
                    self.pickups.kill(i);
                }
            }
        }
    }

    /// Shots against enemies: brute force, in slot order (D135).
    fn hit_enemies(&mut self) {
        for si in 0..self.shots.capacity() {
            let Some(shot) = self.shots.slots()[si] else {
                continue;
            };
            let mut hit = None;
            'kinds: for (k, slots) in self.enemies.iter().enumerate() {
                for (ei, e) in slots.iter() {
                    // Nothing is hit outside the play area (D132).
                    if e.pos.x.abs() > HALF_W || e.pos.y.abs() > HALF_H {
                        continue;
                    }
                    let r = e.rec.kind.radius() + 0.1;
                    if (shot.pos - e.pos).length_squared() < r * r {
                        hit = Some((k, ei));
                        break 'kinds;
                    }
                }
            }
            if let Some((k, ei)) = hit {
                self.shots.kill(si);
                self.damage(k, ei, 1, shot.pos);
            }
        }
    }

    /// Takes `n` hp off enemy `ei` of kind `k`; destroys it at 0.
    fn damage(&mut self, k: usize, ei: usize, n: u16, at: Vec2) {
        let Some(e) = self.enemies[k].get_mut(ei) else {
            return;
        };
        e.hp = e.hp.saturating_sub(n);
        e.flash = 3;
        if e.hp > 0 {
            // A few points a hit: hurting a boss shows on the score.
            self.score += 10;
            self.events.push(Event::Hit(at));
            return;
        }
        let e = *e;
        self.enemies[k].kill(ei);
        let kind = e.rec.kind;
        self.kills += 1;
        self.score += u64::from(kind.score());
        self.events.push(Event::Destroyed(kind, e.pos));
        let (pieces, ground) = match kind {
            Kind::Dart => (10, false),
            Kind::Gunship => (20, false),
            Kind::Turret => (14, true),
            Kind::Bomber => (48, false),
            Kind::Boss => (64, false),
        };
        if ground {
            let g = Vec3::new(e.ground.x, 0.6, e.ground.y);
            self.explode(g, pieces, 1.0, true, false);
        } else {
            self.explode(
                Vec3::new(e.pos.x, 0.0, e.pos.y),
                pieces,
                kind.radius(),
                false,
                false,
            );
        }
        if e.rec.drop {
            self.pickups.spawn(Pickup {
                pos: e.pos,
                born: self.tick,
            });
        }
        if kind == Kind::Boss {
            self.boss_down = Some(self.tick);
            self.bullets.kill_all();
            self.events.push(Event::BossDown);
        }
    }

    /// Spawns `n` shards at `at`, flying out up to `spread` metres a
    /// half-second.
    fn explode(&mut self, at: Vec3, n: u32, spread: f32, on_ground: bool, player: bool) {
        let r = &mut self.rng;
        for k in 0..n {
            let v = Vec3::new(
                r.range_f32(-1.0, 1.0),
                r.range_f32(-0.2, 1.0),
                r.range_f32(-1.0, 1.0),
            ) * (0.05 + 0.04 * spread.min(3.0));
            let color = match (player, k % 4) {
                (true, 0 | 1) => ShardColor::Blue,
                (true, _) | (false, 0) => ShardColor::Hot,
                (false, 1 | 2) => ShardColor::Red,
                (false, _) => ShardColor::Dark,
            };
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "20 to 55"
            )]
            let life = r.range_f32(20.0, 55.0) as u16;
            let size = r.range_f32(0.6, 1.4) * (0.8 + 0.2 * spread.min(3.0));
            self.shards.spawn(Shard {
                pos: at,
                vel: v,
                age: 0,
                life,
                size,
                color,
                on_ground,
                born: self.tick,
            });
        }
    }

    fn hit_player(&mut self) {
        let p = self.player;
        if !p.alive || p.safe > 0 || self.phase != Phase::Playing {
            return;
        }
        let reach = PLAYER_HITBOX + BULLET_CORE;
        let shot = self
            .bullets
            .iter()
            .any(|(_, b)| (b.pos - p.pos).length_squared() < reach * reach);
        let rammed = self.enemies.iter().any(|slots| {
            slots.iter().any(|(_, e)| {
                let r = e.rec.kind.radius() * 0.7 + PLAYER_HITBOX;
                e.rec.kind != Kind::Turret && (e.pos - p.pos).length_squared() < r * r
            })
        });
        if !(shot || rammed) {
            return;
        }
        let pl = &mut self.player;
        pl.alive = false;
        pl.lives -= 1;
        pl.respawn = RESPAWN_AFTER;
        pl.power = pl.power.saturating_sub(1);
        self.events.push(Event::PlayerDied(p.pos));
        self.cancel_bullets();
        self.explode(Vec3::new(p.pos.x, 0.0, p.pos.y), 28, 1.5, false, true);
        if self.player.lives == 0 {
            self.phase = Phase::GameOver(self.tick);
        }
    }

    fn take_pickups(&mut self) {
        if !self.player.alive {
            return;
        }
        let at = self.player.pos;
        for i in 0..self.pickups.capacity() {
            let Some(pk) = self.pickups.slots()[i] else {
                continue;
            };
            if (pk.pos - at).length_squared() < 1.1 * 1.1 {
                self.pickups.kill(i);
                let p = &mut self.player;
                if p.power < MAX_POWER {
                    p.power += 1;
                } else {
                    self.score += 5_000;
                }
                self.events.push(Event::Powerup(self.player.power));
            }
        }
    }

    fn age_shards(&mut self) {
        for i in 0..self.shards.capacity() {
            if let Some(s) = self.shards.get_mut(i) {
                s.age += 1;
                s.pos += s.vel;
                s.vel = s.vel * 0.94 + Vec3::new(0.0, -0.002, 0.0);
                if s.age >= s.life {
                    self.shards.kill(i);
                }
            }
        }
        // The boss goes down in a chain of blasts.
        if let Some(t) = self.boss_down
            && self.tick < t + 150
            && (self.tick - t).is_multiple_of(9)
        {
            let x = self.rng.range_f32(-5.0, 5.0);
            let z = self.rng.range_f32(-6.0, -1.0);
            self.explode(Vec3::new(x, 0.0, z), 16, 2.5, false, false);
            self.events
                .push(Event::Destroyed(Kind::Bomber, Vec2::new(x, z)));
        }
    }

    fn run_bomb(&mut self) {
        if self.bomb.1 == 0 {
            return;
        }
        self.bomb.1 += 1;
        if self.bomb.1 > BOMB_TICKS {
            self.bomb.1 = 0;
            return;
        }
        // 2 hp a tick to everything in the play area: darts, gunships and
        // turrets go; bosses lose a little.
        if self.bomb.1.is_multiple_of(2) {
            for k in 0..self.enemies.len() {
                for ei in 0..self.enemies[k].capacity() {
                    let Some(e) = self.enemies[k].slots()[ei] else {
                        continue;
                    };
                    if e.pos.x.abs() < HALF_W && e.pos.y.abs() < HALF_H {
                        self.damage(k, ei, 3, e.pos);
                    }
                }
            }
        }
        self.bullets.kill_all();
    }

    fn check_phase(&mut self) {
        if self.phase == Phase::Playing
            && let Some(&at) = EXTENDS.get(usize::from(self.extends))
            && self.score >= at
        {
            self.extends += 1;
            self.player.lives += 1;
            self.events.push(Event::Extend);
        }
        if self.phase == Phase::Playing
            && let Some(t) = self.boss_down
            && self.tick >= t + CLEAR_AFTER
        {
            // Bonus for what's left.
            let p = self.player;
            self.score += u64::from(p.lives) * 20_000 + u64::from(p.bombs) * 5_000;
            self.phase = Phase::Cleared(self.tick);
        }
    }

    /// Writes everything that decides the run into `h` (Phase 8): a
    /// replay compares this every tick.
    pub fn hash_into(&self, h: &mut StateHasher) {
        h.write_u64(self.tick);
        h.write_u64(self.rng.clone().next_u64());
        let p = &self.player;
        h.write_vec2(p.pos);
        h.write_bool(p.alive);
        h.write_u32(u32::from(p.respawn) | u32::from(p.safe) << 16);
        h.write_u32(u32::from_le_bytes([p.power, p.lives, p.bombs, p.gun]));
        h.write_f32(p.bank);
        for slots in &self.enemies {
            for (i, e) in slots.iter() {
                h.write_usize(i);
                h.write_vec2(e.pos);
                h.write_vec2(e.face);
                h.write_u32(u32::from(e.hp) | u32::from(e.timer) << 16);
                h.write_u32(e.age);
                h.write_u32(
                    u32::from(e.inside) | u32::from(e.stage) << 16 | u32::from(e.flash) << 24,
                );
                h.write_u32(u32::from(e.emitter.pc) | u32::from(e.emitter.wait) << 16);
                h.write_u32(u32::from(e.emitter.count));
                h.write_f32(e.emitter.angle);
            }
        }
        for (i, b) in self.bullets.iter() {
            h.write_usize(i);
            h.write_vec2(b.pos);
            h.write_vec2(b.vel);
        }
        for (i, s) in self.shots.iter() {
            h.write_usize(i);
            h.write_vec2(s.pos);
        }
        for (i, p) in self.pickups.iter() {
            h.write_usize(i);
            h.write_vec2(p.pos);
        }
        // Shards are only seen, but they come from the shared generator:
        // their count catches a difference early.
        h.write_usize(self.shards.alive());
        h.write_usize(self.next_spawn);
        h.write_u64(self.score);
        h.write_u64(match self.phase {
            Phase::Playing => 0,
            Phase::GameOver(t) => 1 | t << 2,
            Phase::Cleared(t) => 2 | t << 2,
        });
        h.write_u32(u32::from(self.bomb.1));
        h.write_vec2(self.bomb.0);
        h.write_u64(self.boss_down.unwrap_or(u64::MAX));
        h.write_u32(self.kills);
        h.write_u8(self.extends);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level::Script;

    fn hash(s: &Sim) -> u64 {
        let mut h = StateHasher::new();
        s.hash_into(&mut h);
        h.finish()
    }

    /// A bot that weaves and fires: controls from the tick number only.
    fn bot(t: u64) -> Controls {
        let (s, c) = sin_cos(t as f32 * 0.021);
        Controls {
            dir: Vec2::new(s, c * 0.4),
            fire: true,
            bomb: t % 1500 == 700,
            slow: t % 300 < 60,
        }
    }

    #[test]
    fn slots_reuse_the_latest_freed_and_reset_the_same() {
        let mut s: Slots<u32> = Slots::new(3);
        assert_eq!(
            (s.spawn(1), s.spawn(2), s.spawn(3), s.spawn(4)),
            (Some(0), Some(1), Some(2), None)
        );
        assert_eq!(s.dropped, 1);
        s.kill(1);
        s.kill(0);
        assert_eq!(s.spawn(5), Some(0));
        assert_eq!(s.alive(), 3 - 1);
        s.reset();
        assert_eq!(s.spawn(9), Some(0));
    }

    #[test]
    fn ground_and_play_coordinates_round_trip() {
        for (x, z, scroll) in [(0.0, 0.0, 0.0), (15.0, -9.0, 120.0), (-12.0, 8.0, 7.5)] {
            let g = play_to_ground(Vec2::new(x, z), scroll);
            let p = ground_to_play(g, scroll);
            assert!((p.x - x).abs() < 1e-3 && (p.y - z).abs() < 1e-3, "{p:?}");
        }
        // The ground moves slower than the flight plane.
        let g = Vec2::new(0.0, -20.0);
        let a = ground_to_play(g, 10.0);
        let b = ground_to_play(g, 11.0);
        assert!((b.y - a.y - GROUND_SCALE).abs() < 1e-4);
    }

    /// A whole run with the bot: the same seed gives the same hashes, a
    /// snapshot (a clone) continues identically, and the run uses the
    /// level (enemies destroyed, bullets fired, points scored).
    #[test]
    fn a_run_is_deterministic_and_resumes_from_a_copy() {
        let script = Script::builtin();
        let run = |s: &mut Sim, from: u64, to: u64| -> Vec<u64> {
            (from..to)
                .map(|t| {
                    s.step(&script, bot(t));
                    hash(s)
                })
                .collect()
        };
        let mut a = Sim::new();
        a.reset(7);
        let first = run(&mut a, 0, 3000);
        let copy = a.clone();
        let rest = run(&mut a, 3000, 6000);
        let mut b = Sim::new();
        b.reset(7);
        assert_eq!(run(&mut b, 0, 3000), first);
        let mut c = copy;
        assert_eq!(run(&mut c, 3000, 6000), rest);
        assert!(
            a.kills > 20 && a.score > 2000,
            "{} kills, {} points",
            a.kills,
            a.score
        );
        let mut d = Sim::new();
        d.reset(8);
        assert_ne!(
            run(&mut d, 0, 3000),
            first,
            "another seed, other explosions"
        );
    }

    /// Resetting a used simulation gives the fresh one's state.
    #[test]
    fn reset_is_complete() {
        let script = Script::builtin();
        let mut a = Sim::new();
        a.reset(3);
        for t in 0..2000 {
            a.step(&script, bot(t));
        }
        a.reset(3);
        let mut b = Sim::new();
        b.reset(3);
        assert_eq!(hash(&a), hash(&b));
    }

    /// Standing still under fire loses every life: game over, and then
    /// nothing more happens to the player.
    #[test]
    fn idle_players_lose() {
        let script = Script::builtin();
        let mut s = Sim::new();
        s.reset(1);
        let mut over = None;
        for _ in 0..60 * 240 {
            s.step(&script, Controls::default());
            if let Phase::GameOver(t) = s.phase {
                over = Some(t);
                break;
            }
        }
        assert!(over.is_some(), "never died: score {}", s.score);
        assert_eq!(s.player.lives, 0);
        assert!(!s.player.alive);
    }

    /// A bullet on the hitbox kills; one just outside the core's reach
    /// doesn't; nothing kills while safe.
    #[test]
    fn hits_use_the_core_and_the_hitbox() {
        let script = Script::parse("1000 boss 0 boss -", "pattern a\n wait 1\n").unwrap();
        let mut s = Sim::new();
        s.reset(1);
        s.player.safe = 0;
        let at = s.player.pos;
        s.bullets.spawn(Bullet {
            pos: at + Vec2::new(PLAYER_HITBOX + BULLET_CORE + 0.02, 0.0),
            vel: Vec2::ZERO,
            born: 0,
        });
        s.step(&script, Controls::default());
        assert!(s.player.alive, "just outside");
        s.bullets.spawn(Bullet {
            pos: at + Vec2::new(PLAYER_HITBOX + BULLET_CORE - 0.02, 0.0),
            vel: Vec2::ZERO,
            born: 0,
        });
        s.player.safe = 5;
        s.step(&script, Controls::default());
        assert!(s.player.alive, "safe");
        s.player.safe = 0;
        s.bullets.spawn(Bullet {
            pos: at + Vec2::new(0.1, 0.0),
            vel: Vec2::ZERO,
            born: 0,
        });
        s.step(&script, Controls::default());
        assert!(!s.player.alive);
        assert_eq!(s.bullet_count(), 0, "a death clears the bullets");
        assert_eq!(s.player.lives, LIVES - 1);
    }

    /// Each score in `EXTENDS` gives one extra life, once.
    #[test]
    fn scores_give_extra_lives() {
        let script = Script::parse("1000 boss 0 boss -", "pattern a\n wait 1\n").unwrap();
        let mut s = Sim::new();
        s.reset(1);
        s.score = EXTENDS[0] - 1;
        s.step(&script, Controls::default());
        assert_eq!(s.player.lives, LIVES);
        s.score = EXTENDS[0];
        s.step(&script, Controls::default());
        assert_eq!(s.player.lives, LIVES + 1);
        assert!(s.events.contains(&Event::Extend));
        s.step(&script, Controls::default());
        assert_eq!(s.player.lives, LIVES + 1, "once");
        s.score = 1_000_000;
        for _ in 0..5 {
            s.step(&script, Controls::default());
        }
        assert_eq!(s.player.lives, LIVES + EXTENDS.len() as u8);
    }

    /// The gun fires every 4 ticks, two shots a volley more per level.
    #[test]
    fn the_gun_follows_the_power() {
        let script = Script::parse("1000 boss 0 boss -", "pattern a\n wait 1\n").unwrap();
        for power in 0..=MAX_POWER {
            let mut s = Sim::new();
            s.reset(1);
            s.player.power = power;
            let fire = Controls {
                fire: true,
                ..Controls::default()
            };
            for _ in 0..8 {
                s.step(&script, fire);
            }
            assert_eq!(
                s.shots.alive(),
                2 * 2 * (usize::from(power) + 1),
                "power {power}"
            );
        }
    }

    /// Randomized controls never break the rules: the player stays in
    /// the play area, counts stay in range, nothing is NaN.
    #[test]
    fn random_controls_keep_the_rules() {
        let script = Script::builtin();
        let mut r = Rng::new(11);
        for seed in 0..4 {
            let mut s = Sim::new();
            s.reset(seed);
            for _ in 0..4000 {
                let c = Controls {
                    dir: Vec2::new(r.range_f32(-2.0, 2.0), r.range_f32(-2.0, 2.0)),
                    fire: r.chance(0.8),
                    bomb: r.chance(0.002),
                    slow: r.chance(0.2),
                };
                s.step(&script, c);
                let p = s.player;
                assert!(p.pos.x.abs() <= HALF_W && p.pos.y.abs() <= HALF_H);
                assert!(p.power <= MAX_POWER && p.bombs <= BOMBS);
                assert!(p.lives <= LIVES + EXTENDS.len() as u8);
                assert!(p.pos.x.is_finite() && p.bank.is_finite());
                for (_, b) in s.bullets.iter() {
                    assert!(b.pos.x.abs() <= HALF_W + 1.0 && b.pos.y.abs() <= HALF_H + 1.0);
                }
            }
        }
    }
}
