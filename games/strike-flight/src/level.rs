//! The level (D134): a text file of spawn records keyed by scroll
//! distance, one per line:
//!
//! ```text
//! # at(m)  kind     x     path   pattern   options
//! speed 3                                  # scroll speed, m/s
//! 20       dart     -8    dive   -         count=5 gap=0.4 dx=2
//! 64       gunship  6     hover  fan3      hold=-5 stay=4 drop=1
//! ```
//!
//! - `at`: metres of scroll when it appears (a group's members follow
//!   `gap` seconds apart).
//! - `kind`: `dart`, `gunship`, `turret` (on the ground), `bomber` (the
//!   mid-boss), `boss` (the run is won when it dies).
//! - `x`: across the play area, −18 to 18.
//! - `path`: `dive` (straight down), `sweep` (down, curving across;
//!   `side=-1` curves left), `hover` (down to `hold`, `stay` seconds,
//!   then away), `boss` (down to `hold`, then sways, never leaves),
//!   `ground` (turrets: fixed to the ground).
//! - `pattern`: a name from the patterns file, or `-`.
//! - options: `count`, `gap` (s), `dx` (m between members), `hp`,
//!   `drop=1` (a weapon pickup when destroyed), `speed` (m/s), `hold`
//!   (z), `stay` (s), `side`, `pattern2` and `pattern3` (a boss's
//!   patterns below half and a quarter of its hp).

use crate::pattern::{PatternId, Patterns};

/// What kind of enemy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The small swarm plane.
    Dart,
    /// The heavier plane with gun pods.
    Gunship,
    /// A gun on the ground.
    Turret,
    /// The mid-boss.
    Bomber,
    /// The boss.
    Boss,
}

impl Kind {
    /// Every kind, in slot order.
    pub const ALL: [Kind; 5] = [
        Kind::Dart,
        Kind::Gunship,
        Kind::Turret,
        Kind::Bomber,
        Kind::Boss,
    ];

    /// Hit points unless the level says otherwise.
    #[must_use]
    pub fn hp(self) -> u16 {
        match self {
            Kind::Dart => 3,
            Kind::Gunship => 40,
            Kind::Turret => 18,
            Kind::Bomber => 600,
            Kind::Boss => 2400,
        }
    }

    /// Points for destroying one.
    #[must_use]
    pub fn score(self) -> u32 {
        match self {
            Kind::Dart => 100,
            Kind::Gunship => 800,
            Kind::Turret => 400,
            Kind::Bomber => 10_000,
            Kind::Boss => 50_000,
        }
    }

    /// The radius the player's shots hit, in metres (about its body).
    #[must_use]
    pub fn radius(self) -> f32 {
        match self {
            Kind::Dart => 0.6,
            Kind::Gunship => 1.2,
            Kind::Turret => 0.9,
            Kind::Bomber => 2.4,
            Kind::Boss => 3.6,
        }
    }

    /// How many can be alive at once (each kind has its slots, and its
    /// instance runs that long).
    #[must_use]
    pub fn slots(self) -> usize {
        match self {
            Kind::Dart => 48,
            Kind::Gunship => 12,
            Kind::Turret => 16,
            Kind::Bomber => 2,
            Kind::Boss => 1,
        }
    }

    fn parse(w: &str) -> Option<Kind> {
        Some(match w {
            "dart" => Kind::Dart,
            "gunship" => Kind::Gunship,
            "turret" => Kind::Turret,
            "bomber" => Kind::Bomber,
            "boss" => Kind::Boss,
            _ => return None,
        })
    }
}

/// How an enemy moves (Rust code, chosen by name, D134).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// Straight down the screen.
    Dive,
    /// Down, curving across.
    Sweep,
    /// Down to a line, wait, then away.
    Hover,
    /// Down to a line, then sway; never leaves.
    Boss,
    /// Fixed to the ground: scrolls with it.
    Ground,
}

impl Path {
    fn parse(w: &str) -> Option<Path> {
        Some(match w {
            "dive" => Path::Dive,
            "sweep" => Path::Sweep,
            "hover" => Path::Hover,
            "boss" => Path::Boss,
            "ground" => Path::Ground,
            _ => return None,
        })
    }
}

/// One enemy to spawn. Groups are expanded at load: one record a member.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnRecord {
    /// Metres of scroll when it appears.
    pub at: f32,
    /// What it is.
    pub kind: Kind,
    /// Across the play area.
    pub x: f32,
    /// How it moves.
    pub path: Path,
    /// Its patterns: normally, below half hp, below a quarter.
    pub patterns: [PatternId; 3],
    /// Hit points.
    pub hp: u16,
    /// Drops a weapon pickup.
    pub drop: bool,
    /// Metres a tick along its path.
    pub speed: f32,
    /// Where `hover` and `boss` stop (play-area z).
    pub hold: f32,
    /// Ticks a `hover` stays.
    pub stay: u16,
    /// Which way a `sweep` curves (±1).
    pub side: f32,
}

/// A parsed level and its patterns: everything the simulation reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    /// The bullet patterns.
    pub patterns: Patterns,
    /// Spawns in order of `at`.
    pub spawns: Vec<SpawnRecord>,
    /// Scroll speed in metres a tick.
    pub speed: f32,
}

/// The level and patterns the game ships with (`assets/data/`).
pub const LEVEL: &str = include_str!("../assets/data/level.txt");
/// The patterns the game ships with.
pub const PATTERNS: &str = include_str!("../assets/data/patterns.txt");

impl Script {
    /// The built-in level.
    ///
    /// # Panics
    /// If the files in `assets/data/` don't parse (a test checks they do).
    #[must_use]
    pub fn builtin() -> Script {
        Script::parse(LEVEL, PATTERNS).unwrap_or_else(|e| panic!("assets/data/: {e}"))
    }

    /// Parses a level file against a patterns file.
    ///
    /// # Errors
    /// The first problem, as `patterns: line N: ..` or `level: line N: ..`.
    #[allow(clippy::too_many_lines, reason = "one parser, one match per field")]
    pub fn parse(level: &str, patterns: &str) -> Result<Script, String> {
        let patterns = Patterns::parse(patterns).map_err(|e| format!("patterns: {e}"))?;
        let mut s = Script {
            patterns,
            spawns: Vec::new(),
            speed: 3.0 / 60.0,
        };
        let mut boss = false;
        for (n, raw) in level.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let err = |what: &str| format!("level: line {}: {what}: `{line}`", n + 1);
            let words: Vec<&str> = line.split_whitespace().collect();
            let num = |w: &str| -> Result<f32, String> {
                w.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| err(&format!("`{w}` isn't a number")))
            };
            if words[0] == "speed" {
                let v = num(words.get(1).ok_or_else(|| err("speed needs a value"))?)?;
                if !(0.5..=20.0).contains(&v) {
                    return Err(err("scroll speeds are 0.5 to 20 m/s"));
                }
                s.speed = v / 60.0;
                continue;
            }
            if words.len() < 5 {
                return Err(err("expected `at kind x path pattern [options]`"));
            }
            let at = num(words[0])?;
            if at < 0.0 {
                return Err(err("`at` can't be negative"));
            }
            let kind = Kind::parse(words[1]).ok_or_else(|| err("unknown kind"))?;
            let x = num(words[2])?;
            if !(-18.0..=18.0).contains(&x) {
                return Err(err("x is −18 to 18"));
            }
            let path = Path::parse(words[3]).ok_or_else(|| err("unknown path"))?;
            if (kind == Kind::Turret) != (path == Path::Ground) {
                return Err(err("turrets, and only turrets, take the `ground` path"));
            }
            let pattern = |w: &str| -> Result<PatternId, String> {
                if w == "-" {
                    Ok(PatternId::NONE)
                } else {
                    s.patterns
                        .find(w)
                        .ok_or_else(|| err(&format!("no pattern `{w}`")))
                }
            };
            let first = pattern(words[4])?;
            let mut r = SpawnRecord {
                at,
                kind,
                x,
                path,
                patterns: [first; 3],
                hp: kind.hp(),
                drop: false,
                speed: match path {
                    Path::Dive | Path::Sweep => 6.0,
                    Path::Hover | Path::Boss => 4.0,
                    Path::Ground => 0.0,
                } / 60.0,
                hold: -5.0,
                stay: 240,
                side: 1.0,
            };
            let (mut count, mut gap, mut dx) = (1u32, 0.5f32, 0.0f32);
            for opt in &words[5..] {
                let (k, v) = opt
                    .split_once('=')
                    .ok_or_else(|| err(&format!("`{opt}`: options are key=value")))?;
                match k {
                    "pattern2" => r.patterns[1] = pattern(v)?,
                    "pattern3" => r.patterns[2] = pattern(v)?,
                    _ => {
                        let v = num(v)?;
                        match k {
                            "count" if (1.0..=32.0).contains(&v) => count = v as u32,
                            "gap" if (0.0..=10.0).contains(&v) => gap = v,
                            "dx" => dx = v,
                            "hp" if (1.0..=60_000.0).contains(&v) => r.hp = v as u16,
                            "drop" => r.drop = v != 0.0,
                            "speed" if (0.0..=18.0).contains(&v) => r.speed = v / 60.0,
                            "hold" if (-10.0..=10.0).contains(&v) => r.hold = v,
                            "stay" if (0.0..=60.0).contains(&v) => r.stay = (v * 60.0) as u16,
                            "side" => r.side = if v < 0.0 { -1.0 } else { 1.0 },
                            "count" | "gap" | "hp" | "speed" | "hold" | "stay" => {
                                return Err(err(&format!("`{opt}` is out of range")));
                            }
                            _ => return Err(err(&format!("unknown option `{k}`"))),
                        }
                    }
                }
            }
            if r.patterns[1] == first && r.patterns[2] != first {
                r.patterns[1] = r.patterns[2];
            }
            if r.patterns[2] == first {
                r.patterns[2] = r.patterns[1];
            }
            boss |= kind == Kind::Boss;
            #[allow(clippy::cast_precision_loss, reason = "at most 32 members")]
            for k in 0..count {
                let mut m = r;
                m.at = at + k as f32 * gap * s.speed * 60.0;
                m.x = (x + k as f32 * dx).clamp(-18.0, 18.0);
                s.spawns.push(m);
            }
        }
        if !boss {
            return Err("level: there must be a boss (the run is won when it dies)".into());
        }
        // Stable: records at the same distance keep the file's order.
        s.spawns.sort_by(|a, b| a.at.total_cmp(&b.at));
        Ok(s)
    }

    /// A hash of everything the simulation reads from the files, for the
    /// replay header: a replay of other data can't match.
    #[must_use]
    pub fn fingerprint(level: &str, patterns: &str) -> u64 {
        let mut h = kiln::replay::StateHasher::new();
        h.write_bytes(level.as_bytes());
        h.write_bytes(patterns.as_bytes());
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "pattern a\n fire 1 0 6\n wait 10\n restart\n";

    #[test]
    fn the_builtin_level_parses() {
        let s = Script::builtin();
        assert!(s.spawns.len() > 100, "{}", s.spawns.len());
        assert!(s.spawns.windows(2).all(|w| w[0].at <= w[1].at));
        assert_eq!(s.spawns.iter().filter(|r| r.kind == Kind::Boss).count(), 1);
        assert!(s.spawns.iter().any(|r| r.drop));
    }

    #[test]
    fn groups_expand_along_the_scroll() {
        let s = Script::parse(
            "speed 3\n10 dart -6 dive a count=3 gap=1 dx=2\n100 boss 0 boss a",
            P,
        )
        .unwrap();
        let darts: Vec<(f32, f32)> = s.spawns.iter().take(3).map(|r| (r.at, r.x)).collect();
        assert_eq!(darts, [(10.0, -6.0), (13.0, -4.0), (16.0, -2.0)]);
        assert_eq!(s.spawns[0].patterns, [PatternId(0); 3]);
    }

    #[test]
    fn boss_phases_fall_back() {
        let p = "pattern a\n wait 1\npattern b\n wait 1\n";
        let s = Script::parse("0 boss 0 boss a pattern3=b", p).unwrap();
        assert_eq!(
            s.spawns[0].patterns,
            [PatternId(0), PatternId(1), PatternId(1)]
        );
        let s = Script::parse("0 boss 0 boss a pattern2=b", p).unwrap();
        assert_eq!(
            s.spawns[0].patterns,
            [PatternId(0), PatternId(1), PatternId(1)]
        );
    }

    #[test]
    fn bad_levels_say_where() {
        for (text, what) in [
            ("10 dart 0 dive a", "there must be a boss"),
            ("10 tank 0 dive a\n0 boss 0 boss a", "line 1: unknown kind"),
            ("10 dart 30 dive a", "line 1: x is"),
            ("10 dart 0 ground a", "line 1: turrets, and only turrets"),
            ("10 turret 0 dive a", "line 1: turrets, and only turrets"),
            ("10 dart 0 dive nope", "line 1: no pattern `nope`"),
            (
                "10 dart 0 dive a count=99",
                "line 1: `count=99` is out of range",
            ),
            ("10 dart 0 dive a colour=3", "line 1: unknown option"),
            ("speed 99", "line 1: scroll speeds"),
            ("10 dart 0", "line 1: expected"),
        ] {
            let e = Script::parse(text, P).unwrap_err();
            assert!(e.contains(what), "{text}: {e}");
        }
        assert!(
            Script::parse("0 boss 0 boss a", "fire 1 0 6")
                .unwrap_err()
                .starts_with("patterns: line 1")
        );
    }
}
