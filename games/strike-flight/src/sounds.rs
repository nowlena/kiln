//! The game's sound effects (D136): fixed sfxr settings, made once at
//! start-up into the game's `Sounds` store, and played from the ticks'
//! [`Event`]s. Sound never changes the simulation (D130).
//!
//! The settings are the samples the user picked by ear (2026-12-10):
//! blip 2 for the menus, laser 3 for the gun, explosion 1 with more bass,
//! hit 1 cleaned up, powerup 3 pitched lower.

use crate::level::Kind;
use crate::sim::{Event, HALF_W};
use crate::synth::{self, Params, Wave};
use kiln::Handle;
use kiln::audio::{Audio, Play, Sound, SoundData, SoundSettings, Sounds};
use kiln::math::Rng;

/// The effects' handles.
#[derive(Clone, Copy, Debug)]
pub struct Sfx {
    /// Menu moves and choices.
    pub blip: Handle<Sound>,
    /// The player's gun.
    pub laser: Handle<Sound>,
    /// Anything destroyed (pitched down for big things).
    pub explosion: Handle<Sound>,
    /// A shot that hit without destroying.
    pub hit: Handle<Sound>,
    /// A weapon pickup taken.
    pub powerup: Handle<Sound>,
}

/// The menu blip.
fn blip() -> Params {
    Params {
        wave: Wave::Saw,
        sustain: 0.116,
        decay: 0.129,
        base_freq: 0.405,
        hpf_freq: 0.1,
        ..Params::default()
    }
}

/// The gun.
fn laser() -> Params {
    Params {
        wave: Wave::Square,
        sustain: 0.1096,
        punch: 0.0034,
        decay: 0.2193,
        base_freq: 0.4579,
        freq_limit: 0.0077,
        slide: -0.4384,
        duty: 0.5373,
        duty_sweep: -0.1934,
        hpf_freq: 0.2243,
        ..Params::default()
    }
}

/// Explosions: noise with a falling pitch, low-passed for bass.
fn explosion() -> Params {
    Params {
        wave: Wave::Noise,
        sustain: 0.161,
        punch: 0.26,
        decay: 0.55,
        base_freq: 0.35,
        slide: -0.3229,
        arp_mod: -0.1344,
        arp_speed: 0.7586,
        repeat_speed: 0.5405,
        lpf_freq: 0.45,
        ..Params::default()
    }
}

/// A hit: a short falling sine.
fn hit() -> Params {
    Params {
        wave: Wave::Sine,
        sustain: 0.0285,
        decay: 0.2803,
        base_freq: 0.324,
        slide: -0.3841,
        duty: 0.396,
        ..Params::default()
    }
}

/// A powerup: a rising saw with a jump up.
fn powerup() -> Params {
    Params {
        wave: Wave::Saw,
        sustain: 0.1893,
        decay: 0.3432,
        base_freq: 0.40,
        slide: 0.2207,
        arp_mod: 0.4,
        arp_speed: 0.62,
        ..Params::default()
    }
}

/// Makes every effect into `sounds` (a few milliseconds).
pub fn make(sounds: &mut Sounds) -> Sfx {
    let mut rng = Rng::new(9);
    let mut buf = Vec::new();
    let mut add = |p: Params, settings: SoundSettings| {
        synth::render(&p, &mut rng, &mut buf);
        let h = sounds.add(SoundData::from_f32(1, &buf));
        sounds.set_settings(h, settings);
        h
    };
    Sfx {
        blip: add(
            blip(),
            SoundSettings {
                volume: 0.5,
                max_instances: 2,
                ..SoundSettings::default()
            },
        ),
        laser: add(
            laser(),
            SoundSettings {
                volume: 0.22,
                max_instances: 3,
                priority: 32,
                ..SoundSettings::default()
            },
        ),
        explosion: add(
            explosion(),
            SoundSettings {
                volume: 0.75,
                max_instances: 6,
                priority: 160,
                ..SoundSettings::default()
            },
        ),
        hit: add(
            hit(),
            SoundSettings {
                volume: 0.3,
                max_instances: 3,
                priority: 48,
                ..SoundSettings::default()
            },
        ),
        powerup: add(
            powerup(),
            SoundSettings {
                volume: 0.8,
                max_instances: 2,
                priority: 200,
                ..SoundSettings::default()
            },
        ),
    }
}

/// Panned by where it happened across the play area.
fn at(x: f32) -> Play {
    Play::default().pan((x / HALF_W).clamp(-1.0, 1.0) * 0.6)
}

impl Sfx {
    /// Plays the tick's events (from `update`: each starts on its tick's
    /// time, D128).
    pub fn play(&self, audio: &mut Audio, events: &[Event], player_x: f32) {
        let mut hits = 0;
        for e in events {
            match *e {
                Event::Fire => {
                    audio.play(self.laser, at(player_x * 0.5));
                }
                Event::Hit(p) => {
                    // One a tick is plenty.
                    hits += 1;
                    if hits == 1 {
                        audio.play(self.hit, at(p.x).volume(0.8));
                    }
                }
                Event::Destroyed(kind, p) => {
                    let (pitch, volume) = match kind {
                        Kind::Dart => (1.15, 0.7),
                        Kind::Gunship | Kind::Turret => (0.9, 0.9),
                        Kind::Bomber | Kind::Boss => (0.65, 1.0),
                    };
                    audio.play(self.explosion, at(p.x).pitch(pitch).volume(volume));
                }
                Event::PlayerDied(p) => {
                    audio.play(self.explosion, at(p.x).pitch(0.55));
                }
                Event::Powerup(_) => {
                    audio.play(self.powerup, at(player_x));
                }
                Event::Bomb => {
                    audio.play(self.explosion, Play::default().pitch(0.45));
                }
                Event::BossDown => {
                    audio.play(self.explosion, Play::default().pitch(0.4));
                }
                Event::Extend => {
                    audio.play(self.powerup, Play::default().pitch(1.5));
                }
            }
        }
    }

    /// A menu blip (from `render`: at once, on the UI bus).
    pub fn menu(&self, audio: &mut Audio) {
        audio.play(self.blip, Play::ui());
    }
}
