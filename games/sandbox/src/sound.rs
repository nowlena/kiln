//! The sandbox's sound (Phase 14, D124–D130).
//!
//! The effects are made here at startup, so they play with no baked
//! assets: a laser (B, held: one shot every 6 ticks, ten a second, each
//! on its own tick's time, D128), a chirp when the walker jumps, a thump
//! when it lands, and a low hum placed on each tower (carry one with G
//! and hear it move), and a pop where a monster near the camera dies.
//! The music is a baked asset (`sounds/music.wav`,
//! 12 s, baked to QOA): M starts and stops it.
//!
//! Sound never changes the simulation: the ticks only read the state to
//! decide what to play, so replays and their hashes are untouched.

use crate::world::Arena;
use kiln::Handle;
use kiln::assets::Assets;
use kiln::audio::{Audio, Bus, Play, Sound, SoundData, SoundSettings, Sounds, Voice};
use kiln::math::{Rng, Vec3, sin_cos};
use std::f32::consts::TAU;

/// The effects' handles, in the game's sound store.
#[derive(Clone, Copy, Debug)]
pub struct Sfx {
    /// B: a falling "pew".
    pub fire: Handle<Sound>,
    /// The walker leaves the ground.
    pub jump: Handle<Sound>,
    /// The walker lands.
    pub land: Handle<Sound>,
    /// Each tower's loop.
    pub hum: Handle<Sound>,
    /// A monster dies.
    pub pop: Handle<Sound>,
}

const RATE: f32 = 48_000.0;

/// Seconds → frames at 48 kHz.
fn frames(seconds: f32) -> usize {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "short sounds"
    )]
    let n = (seconds * RATE) as usize;
    n
}

/// A sine sweep from `from` to `to` Hz over `seconds`, fading as
/// `(1 - t)^shape`.
fn sweep(from: f32, to: f32, seconds: f32, shape: i32, level: f32) -> Vec<f32> {
    let n = frames(seconds);
    let mut phase = 0.0f32;
    (0..n)
        .map(|i| {
            #[allow(clippy::cast_precision_loss, reason = "short sounds")]
            let t = i as f32 / n as f32;
            let hz = from + (to - from) * t;
            phase += TAU * hz / RATE;
            if phase > TAU {
                phase -= TAU;
            }
            let mut env = 1.0;
            for _ in 0..shape {
                env *= 1.0 - t;
            }
            // 2 ms in, so it doesn't click.
            #[allow(clippy::cast_precision_loss, reason = "short sounds")]
            let attack = (i as f32 / 96.0).min(1.0);
            sin_cos(phase).0 * env * attack * level
        })
        .collect()
}

/// Makes the effects and adds them to `sounds` (with their settings).
pub fn effects(sounds: &mut Sounds) -> Sfx {
    let fire = sounds.add(SoundData::from_f32(1, &sweep(1_800.0, 260.0, 0.14, 2, 0.5)));
    let jump = sounds.add(SoundData::from_f32(1, &sweep(280.0, 720.0, 0.16, 1, 0.4)));
    // A low thump with a little grit.
    let mut rng = Rng::new(7);
    let mut land = sweep(110.0, 45.0, 0.12, 3, 0.8);
    for (i, s) in land.iter_mut().enumerate() {
        #[allow(clippy::cast_precision_loss, reason = "short sounds")]
        let fade = 1.0 - (i as f32 / 1_500.0).min(1.0);
        *s += rng.range_f32(-0.15, 0.15) * fade;
    }
    let land = sounds.add(SoundData::from_f32(1, &land));
    // One second that loops without a seam: 120 and 240 Hz (whole
    // periods), swelling twice a second.
    let n = frames(1.0);
    let hum: Vec<f32> = (0..n)
        .map(|i| {
            #[allow(clippy::cast_precision_loss, reason = "a second of samples")]
            let t = i as f32 / RATE;
            let swell = 0.75 + 0.25 * sin_cos(TAU * 2.0 * t).0;
            (sin_cos(TAU * 120.0 * t).0 * 0.6 + sin_cos(TAU * 240.0 * t).0 * 0.25) * swell * 0.5
        })
        .collect();
    let hum = sounds.add(SoundData::from_f32(1, &hum));
    let mut pop = sweep(700.0, 160.0, 0.08, 2, 0.45);
    for s in &mut pop {
        *s += rng.range_f32(-0.1, 0.1) * s.abs().min(0.3) * 3.0;
    }
    let pop = sounds.add(SoundData::from_f32(1, &pop));
    sounds.set_settings(
        pop,
        SoundSettings {
            max_instances: 6,
            priority: 64,
            max_distance: 30.0,
            ..SoundSettings::default()
        },
    );
    sounds.set_settings(
        fire,
        SoundSettings {
            max_instances: 4,
            ..SoundSettings::default()
        },
    );
    sounds.set_settings(
        hum,
        SoundSettings {
            volume: 0.6,
            min_distance: 2.0,
            max_distance: 60.0,
            ..SoundSettings::default()
        },
    );
    Sfx {
        fire,
        jump,
        land,
        hum,
        pop,
    }
}

/// What the sandbox is playing: none of it is simulation state.
#[derive(Debug)]
pub struct SoundState {
    /// The effects.
    pub sfx: Sfx,
    /// Each tower's hum, in store order, and the arena spawn they're for.
    hums: Vec<Voice>,
    hum_epoch: u64,
    /// The baked music loop (`KILN_ASSETS`), and whether M turned it on.
    music: Option<Handle<Sound>>,
    music_voice: Voice,
    music_on: bool,
}

/// What happened in a tick that makes a sound.
#[derive(Clone, Copy, Debug, Default)]
pub struct Events {
    /// B is held and this is a firing tick.
    pub fire: bool,
    /// The walker left the ground by jumping.
    pub jumped: bool,
    /// The walker landed.
    pub landed: bool,
    /// Where the walker is.
    pub at: Vec3,
    /// Where the listener (the camera) is.
    pub ear: Vec3,
}

/// Deaths farther than this make no sound.
const POP_REACH: f32 = 30.0;
/// The most pops one tick plays.
const POPS: usize = 3;

impl SoundState {
    /// The effects in `sounds`, and no music until
    /// [`load_music`](SoundState::load_music).
    pub fn new(sounds: &mut Sounds) -> SoundState {
        SoundState {
            sfx: effects(sounds),
            hums: Vec::with_capacity(64),
            hum_epoch: u64::MAX,
            music: None,
            music_voice: Voice::NONE,
            music_on: true,
        }
    }

    /// Asks for the music in a baked folder; it starts once it arrives.
    pub fn load_music(&mut self, assets: &mut Assets) {
        self.music = Some(assets.load_sound(kiln::name!("sounds/music.wav")));
    }

    /// A tick's sounds: on the tick's own time.
    pub fn tick(&mut self, audio: &mut Audio, arena: &Arena, died: &[Vec3], e: Events) {
        let mut pops = 0;
        for &at in died {
            if pops < POPS && (at - e.ear).length_squared() < POP_REACH * POP_REACH {
                audio.play(self.sfx.pop, Play::at(at));
                pops += 1;
            }
        }
        if e.fire {
            audio.play(self.sfx.fire, Play::default().volume(0.6));
        }
        if e.jumped {
            audio.play(self.sfx.jump, Play::at(e.at));
        }
        if e.landed {
            audio.play(self.sfx.land, Play::at(e.at));
        }
        // A hum on each tower. A respawned arena (R, a reset) starts them
        // again; a rewind or replay stopped them already (D129).
        if self.hum_epoch != arena.epoch || self.hums.len() != arena.towers.len() {
            for &v in &self.hums {
                audio.stop(v);
            }
            self.hums.clear();
            self.hum_epoch = arena.epoch;
        }
        for (i, (_, t)) in arena.towers.iter().enumerate() {
            let at = crate::world::world_of(arena, t.node).position + Vec3::new(0.0, 1.5, 0.0);
            match self.hums.get(i) {
                Some(&v) if audio.is_playing(v) => audio.set_position(v, at),
                _ => {
                    #[allow(clippy::cast_precision_loss, reason = "a few towers")]
                    let pitch = 1.0 + 0.06 * i as f32;
                    let v = audio.play(
                        self.sfx.hum,
                        Play::at(at).looping(true).pitch(pitch).bus(Bus::Game),
                    );
                    if i < self.hums.len() {
                        self.hums[i] = v;
                    } else if self.hums.len() < self.hums.capacity() {
                        self.hums.push(v);
                    }
                }
            }
        }
    }

    /// A frame's sounds: the music, M to toggle it.
    pub fn frame(&mut self, audio: &mut Audio, sounds: &Sounds, toggle: bool) {
        if toggle {
            self.music_on = !self.music_on;
        }
        let Some(music) = self.music.filter(|&m| sounds.is_ready(m)) else {
            return;
        };
        let playing = audio.is_playing(self.music_voice);
        if self.music_on && !playing {
            self.music_voice = audio.play(music, Play::music().looping(true).volume(0.5));
        } else if !self.music_on && playing {
            audio.stop(self.music_voice);
            self.music_voice = Voice::NONE;
        }
    }

    /// Whether the music is on (M), and whether it is loaded.
    #[must_use]
    pub fn music(&self, sounds: &Sounds) -> (bool, bool) {
        (
            self.music_on,
            self.music.is_some_and(|m| sounds.is_ready(m)),
        )
    }
}
