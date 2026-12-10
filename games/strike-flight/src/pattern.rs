//! Bullet patterns (D134): small op lists, written in a text file and run
//! by an interpreter whose whole state per emitter is a `Copy`
//! [`Emitter`], so snapshots, hashing and replays need nothing new.
//!
//! The file holds patterns, each a name line and its ops, one per line:
//!
//! ```text
//! pattern spiral        # a name
//!   wait 30             # ticks
//!   repeat 40           # the ops up to `end`, 40 times (one level deep)
//!     fire 1 0 6        # n spread(°) speed(m/s), along the current angle
//!     turn 13           # degrees
//!     wait 4
//!   end
//!   restart             # back to the first op (or `stop`)
//! ```
//!
//! `fire n spread speed aim` aims the middle bullet at the player; a
//! spread of 360 is a ring. `angle d` sets the angle (0 is straight down
//! the screen; positive angles turn toward +x, the screen's right). At most
//! [`MAX_OPS_PER_TICK`] ops run per tick, so a pattern without a wait
//! can't hang the game.

use kiln::math::{Vec2, sin_cos};

/// Most ops one emitter runs in one tick.
pub const MAX_OPS_PER_TICK: u32 = 32;

/// One instruction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    /// Do nothing for this many ticks.
    Wait(u16),
    /// Fire `n` bullets over `spread` radians at `speed` metres a tick,
    /// centred on the player (`aim`) or the current angle.
    Fire {
        /// How many.
        n: u8,
        /// The fan's width in radians (2π: a ring).
        spread: f32,
        /// Metres per tick.
        speed: f32,
        /// Centred on the player rather than on the angle.
        aim: bool,
    },
    /// Turn the angle by this many radians.
    Turn(f32),
    /// Set the angle, in radians.
    Angle(f32),
    /// Start a loop of `n` runs of the ops up to the matching `End`.
    Repeat(u16),
    /// The end of a loop: back to the op after its `Repeat`, which is at
    /// this index.
    End(u16),
    /// Back to the first op.
    Restart,
    /// The pattern is over.
    Stop,
}

/// A parsed file of patterns: every op in one list, each pattern a range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Patterns {
    ops: Vec<Op>,
    /// Name and range into `ops`.
    names: Vec<(String, u16, u16)>,
}

/// Which pattern an emitter runs: an index into [`Patterns`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PatternId(pub u16);

impl PatternId {
    /// No pattern: the emitter never fires.
    pub const NONE: PatternId = PatternId(u16::MAX);
}

/// An emitter's state: where it is in its pattern. `Copy`, 12 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Emitter {
    /// The next op, counted from the pattern's first.
    pub pc: u16,
    /// Ticks left to wait.
    pub wait: u16,
    /// Runs left of the current loop.
    pub count: u16,
    /// The current angle in radians: 0 is +z (down the screen).
    pub angle: f32,
}

/// A bullet to spawn: where from, and its velocity in metres a tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spawn {
    /// Where (play-area coordinates).
    pub at: Vec2,
    /// Metres a tick.
    pub vel: Vec2,
}

/// `v` turned by `angle` radians.
fn rotate(v: Vec2, angle: f32) -> Vec2 {
    let (s, c) = sin_cos(angle);
    Vec2::new(v.x * c + v.y * s, -v.x * s + v.y * c)
}

/// The unit vector for `angle`: 0 is +z (down the screen), positive
/// angles turn toward +x.
fn heading(angle: f32) -> Vec2 {
    rotate(Vec2::new(0.0, 1.0), angle)
}

impl Patterns {
    /// Parses a patterns file.
    ///
    /// # Errors
    /// The first line that doesn't make sense, as `line N: what`.
    pub fn parse(text: &str) -> Result<Patterns, String> {
        let mut p = Patterns::default();
        let mut open: Option<u16> = None;
        let deg = std::f32::consts::PI / 180.0;
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let err = |what: &str| format!("line {}: {what}: `{line}`", n + 1);
            let words: Vec<&str> = line.split_whitespace().collect();
            let num = |i: usize| -> Result<f32, String> {
                words
                    .get(i)
                    .and_then(|w| w.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| err("expected a number"))
            };
            let int = |i: usize| -> Result<u16, String> {
                words
                    .get(i)
                    .and_then(|w| w.parse::<u16>().ok())
                    .ok_or_else(|| err("expected a whole number"))
            };
            #[allow(clippy::cast_possible_truncation, reason = "checked against u16::MAX")]
            let here = p.ops.len() as u16;
            if words[0] == "pattern" {
                if open.is_some() {
                    return Err(err("`repeat` without `end`"));
                }
                let name = words.get(1).ok_or_else(|| err("a pattern needs a name"))?;
                if p.names.iter().any(|(m, _, _)| m == name) {
                    return Err(err("a second pattern of this name"));
                }
                if let Some(last) = p.names.last_mut() {
                    last.2 = here;
                }
                p.names.push(((*name).to_string(), here, here));
                continue;
            }
            if p.names.is_empty() {
                return Err(err("an op before the first `pattern`"));
            }
            let start = p.names.last().map_or(0, |l| l.1);
            let op = match words[0] {
                "wait" => Op::Wait(int(1)?.max(1)),
                "fire" => {
                    let n = int(1)?;
                    if n == 0 || n > 64 {
                        return Err(err("fire 1 to 64 bullets"));
                    }
                    let speed = num(3)? / 60.0;
                    if speed <= 0.0 || speed > 0.3 {
                        return Err(err("speeds are 0 to 18 m/s"));
                    }
                    let aim = match words.get(4) {
                        None => false,
                        Some(&"aim") => true,
                        Some(_) => return Err(err("the last word may only be `aim`")),
                    };
                    #[allow(clippy::cast_possible_truncation, reason = "at most 64")]
                    Op::Fire {
                        n: n as u8,
                        spread: num(2)? * deg,
                        speed,
                        aim,
                    }
                }
                "turn" => Op::Turn(num(1)? * deg),
                "angle" => Op::Angle(num(1)? * deg),
                "repeat" => {
                    if open.is_some() {
                        return Err(err("loops go one level deep"));
                    }
                    open = Some(here - start);
                    Op::Repeat(int(1)?.max(1))
                }
                "end" => Op::End(open.take().ok_or_else(|| err("`end` without `repeat`"))?),
                "restart" => Op::Restart,
                "stop" => Op::Stop,
                w => return Err(err(&format!("unknown op `{w}`"))),
            };
            if p.ops.len() >= usize::from(u16::MAX - 1) {
                return Err(err("too many ops"));
            }
            p.ops.push(op);
        }
        if open.is_some() {
            return Err("the last pattern has a `repeat` without `end`".into());
        }
        #[allow(clippy::cast_possible_truncation, reason = "checked as ops were added")]
        if let Some(last) = p.names.last_mut() {
            last.2 = p.ops.len() as u16;
        }
        Ok(p)
    }

    /// The pattern called `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<PatternId> {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "fewer than 65,535 patterns"
        )]
        self.names
            .iter()
            .position(|(n, _, _)| n == name)
            .map(|i| PatternId(i as u16))
    }

    /// How many patterns there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// No patterns at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Runs one tick of pattern `id` for an emitter at `at`, the player
    /// at `target`; each bullet fired is handed to `fire`. A pattern that
    /// ran past its end, or `PatternId::NONE`, does nothing.
    pub fn step(
        &self,
        id: PatternId,
        e: &mut Emitter,
        at: Vec2,
        target: Vec2,
        mut fire: impl FnMut(Spawn),
    ) {
        let Some(&(_, first, end)) = self.names.get(usize::from(id.0)) else {
            return;
        };
        let ops = &self.ops[usize::from(first)..usize::from(end)];
        if e.wait > 0 {
            e.wait -= 1;
            return;
        }
        for _ in 0..MAX_OPS_PER_TICK {
            let Some(&op) = ops.get(usize::from(e.pc)) else {
                return;
            };
            e.pc += 1;
            match op {
                Op::Wait(n) => {
                    e.wait = n - 1;
                    return;
                }
                Op::Fire {
                    n,
                    spread,
                    speed,
                    aim,
                } => {
                    let mid = if aim {
                        let d = target - at;
                        let len = d.length();
                        if len > 1e-4 {
                            d * (1.0 / len)
                        } else {
                            heading(e.angle)
                        }
                    } else {
                        heading(e.angle)
                    };
                    let ring = spread >= std::f32::consts::TAU - 1e-3;
                    let gaps = if ring {
                        f32::from(n)
                    } else {
                        f32::from(n.max(2) - 1)
                    };
                    let step = if n == 1 { 0.0 } else { spread / gaps };
                    let first = if ring || n == 1 { 0.0 } else { -spread * 0.5 };
                    for k in 0..n {
                        let dir = rotate(mid, first + step * f32::from(k));
                        fire(Spawn {
                            at,
                            vel: dir * speed,
                        });
                    }
                }
                Op::Turn(a) => e.angle += a,
                Op::Angle(a) => e.angle = a,
                Op::Repeat(n) => e.count = n,
                Op::End(back) => {
                    e.count = e.count.saturating_sub(1);
                    if e.count > 0 {
                        e.pc = back + 1;
                    }
                }
                Op::Restart => e.pc = 0,
                Op::Stop => {
                    e.pc = u16::MAX;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, ticks: u32) -> Vec<(u32, Spawn)> {
        let p = Patterns::parse(text).unwrap();
        let mut e = Emitter::default();
        let mut out = Vec::new();
        for t in 0..ticks {
            p.step(PatternId(0), &mut e, Vec2::ZERO, Vec2::new(0.0, 5.0), |s| {
                out.push((t, s))
            });
        }
        out
    }

    #[test]
    fn waits_fire_and_loops() {
        let shots = run(
            "pattern p\n  wait 10\n  repeat 3\n    fire 1 0 6\n    wait 5\n  end\n  stop\n",
            100,
        );
        let ticks: Vec<u32> = shots.iter().map(|s| s.0).collect();
        assert_eq!(ticks, [10, 15, 20]);
        let v = shots[0].1.vel;
        assert!(
            (v.y - 0.1).abs() < 1e-6 && v.x.abs() < 1e-6,
            "6 m/s down: {v:?}"
        );
    }

    #[test]
    fn a_ring_is_evenly_spaced_and_a_fan_is_centred() {
        let ring = run("pattern p\n fire 8 360 6\n stop\n", 2);
        assert_eq!(ring.len(), 8);
        let sum = ring.iter().fold(Vec2::ZERO, |s, r| s + r.1.vel);
        assert!(sum.length() < 1e-5, "a ring sums to nothing: {sum:?}");
        let fan = run("pattern p\n fire 3 40 6 aim\n stop\n", 2);
        assert!(
            (fan[1].1.vel.x).abs() < 1e-6,
            "the middle aims straight at the player"
        );
        assert!((fan[0].1.vel.x + fan[2].1.vel.x).abs() < 1e-6, "symmetric");
    }

    /// A spiral turns 13° a shot: shot k's angle is 13k°.
    #[test]
    fn turn_advances_the_angle() {
        let s = run("pattern p\n fire 1 0 6\n turn 13\n wait 1\n restart\n", 10);
        assert_eq!(s.len(), 10);
        let (sn, c) = sin_cos(13.0 * 9.0 * std::f32::consts::PI / 180.0);
        let v = s[9].1.vel * 10.0;
        assert!((v.y - c).abs() < 1e-4 && (v.x - sn).abs() < 1e-4, "{v:?}");
    }

    /// A pattern without a wait runs at most 32 ops a tick, and never
    /// hangs.
    #[test]
    fn no_wait_is_capped() {
        let s = run("pattern p\n fire 1 0 6\n restart\n", 1);
        assert_eq!(s.len(), 16, "fire + restart, 32 ops");
    }

    #[test]
    fn bad_files_say_where() {
        for (text, what) in [
            ("fire 1 0 6", "line 1: an op before"),
            (
                "pattern a\n fire 1 0 6\npattern a",
                "line 3: a second pattern",
            ),
            (
                "pattern a\n repeat 2\n repeat 2",
                "line 3: loops go one level",
            ),
            ("pattern a\n end", "line 2: `end` without"),
            ("pattern a\n fire 0 0 6", "line 2: fire 1 to 64"),
            ("pattern a\n fire 1 0 60", "line 2: speeds"),
            ("pattern a\n jump 3", "line 2: unknown op"),
            ("pattern a\n repeat 2", "`repeat` without `end`"),
        ] {
            let e = Patterns::parse(text).unwrap_err();
            assert!(e.contains(what), "{e}");
        }
    }

    /// Random op lists never panic or run more than the cap (a property
    /// test over the interpreter).
    #[test]
    fn random_patterns_never_misbehave() {
        let mut r = kiln::math::Rng::new(3);
        let words = [
            "wait 3",
            "fire 5 60 6 aim",
            "fire 12 360 4",
            "turn 17",
            "angle -30",
            "restart",
            "stop",
        ];
        for _ in 0..500 {
            let mut text = String::from("pattern p\n");
            let n = 1 + r.below(10);
            let mut open = false;
            for _ in 0..n {
                if !open && r.below(6) == 0 {
                    text.push_str("repeat 3\n");
                    open = true;
                } else if open && r.below(4) == 0 {
                    text.push_str("end\n");
                    open = false;
                } else {
                    text.push_str(words[r.below(words.len() as u32) as usize]);
                    text.push('\n');
                }
            }
            if open {
                text.push_str("end\n");
            }
            let p = Patterns::parse(&text).unwrap();
            let mut e = Emitter::default();
            for _ in 0..200 {
                let mut shots = 0;
                p.step(PatternId(0), &mut e, Vec2::ZERO, Vec2::new(1.0, 3.0), |s| {
                    assert!(s.vel.length() <= 0.3 + 1e-6);
                    shots += 1;
                });
                assert!(shots <= 32 * 12, "{text}");
            }
        }
    }
}
