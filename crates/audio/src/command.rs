//! What crosses between the game and the audio thread (D125): commands
//! one way, reports the other, both plain `Copy` data in `rtrb` rings;
//! sound samples in their own ring of boxes, there and back.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// Where a voice's sound goes (D127). Each bus has a volume; they sum
/// into the master, then the limiter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Bus {
    /// Sound effects: shots, hits, steps. Paused by F9 and stopped by a
    /// reset or seek, like the ticks that started them.
    #[default]
    Effects = 0,
    /// Music: keeps playing through pauses, resets and seeks.
    Music = 1,
    /// The interface's clicks: never paused.
    Ui = 2,
    /// The game's own, for anything else the simulation starts (voices,
    /// ambience): paused and stopped like [`Bus::Effects`].
    Game = 3,
}

impl Bus {
    /// How many buses there are.
    pub const COUNT: usize = 4;
    /// Every bus.
    pub const ALL: [Bus; Bus::COUNT] = [Bus::Effects, Bus::Music, Bus::Ui, Bus::Game];

    /// Whether the simulation's pause (F9) pauses it, and a reset or seek
    /// stops its voices (D129): sound that came from ticks.
    #[must_use]
    pub const fn follows_ticks(self) -> bool {
        matches!(self, Bus::Effects | Bus::Game)
    }
}

/// A playing sound, as [`Audio::play`](crate::Audio::play) returns it:
/// stop it, move it, change its volume or pitch. Once the sound ends the
/// handle names nothing, and commands with it do nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Voice(pub(crate) u32);

impl Voice {
    /// No voice: what `play` returns when nothing could start (every
    /// voice handle in use, the command ring full).
    pub const NONE: Voice = Voice(0);

    pub(crate) fn new(index: u16, generation: u16) -> Voice {
        Voice(u32::from(generation) << 16 | u32::from(index))
    }

    pub(crate) fn index(self) -> usize {
        (self.0 & 0xffff) as usize
    }

    pub(crate) fn generation(self) -> u16 {
        #[allow(clippy::cast_possible_truncation, reason = "the high half")]
        let g = (self.0 >> 16) as u16;
        g
    }

    /// Whether this is [`Voice::NONE`].
    #[must_use]
    pub fn is_none(self) -> bool {
        self == Voice::NONE
    }
}

/// How to play a sound: [`Play::default()`] is once, at full volume, not
/// placed, on [`Bus::Effects`].
///
/// ```
/// use kiln_audio::{Bus, Play};
/// use kiln_math::Vec3;
///
/// let shot = Play::at(Vec3::new(4.0, 0.0, -2.0)).volume(0.8).pitch(1.1);
/// let music = Play::music().volume(0.5);
/// assert_eq!(music.bus, Bus::Music);
/// # let _ = shot;
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Play {
    /// Times the sound's own volume: 1 by default.
    pub volume: f32,
    /// Playback speed, which is also pitch: 1 plays the samples as they
    /// are (a copy, D127); anything else interpolates (cubic Hermite).
    /// Clamped to 1/8–4.
    pub pitch: f32,
    /// Left −1 to right 1, added to a placed sound's own pan.
    pub pan: f32,
    /// Where in the world it is: fades with distance from the listener
    /// and pans by direction (D129). `None`: not placed.
    pub position: Option<kiln_math::Vec3>,
    /// Starts again from the start when it ends, until stopped.
    pub looping: bool,
    /// The bus it goes through.
    pub bus: Bus,
}

impl Default for Play {
    fn default() -> Play {
        Play {
            volume: 1.0,
            pitch: 1.0,
            pan: 0.0,
            position: None,
            looping: false,
            bus: Bus::Effects,
        }
    }
}

impl Play {
    /// Placed at `position` in the world.
    #[must_use]
    pub fn at(position: kiln_math::Vec3) -> Play {
        Play {
            position: Some(position),
            ..Play::default()
        }
    }

    /// Music: looping, on [`Bus::Music`].
    #[must_use]
    pub fn music() -> Play {
        Play {
            looping: true,
            bus: Bus::Music,
            ..Play::default()
        }
    }

    /// An interface sound, on [`Bus::Ui`].
    #[must_use]
    pub fn ui() -> Play {
        Play {
            bus: Bus::Ui,
            ..Play::default()
        }
    }

    /// With this volume.
    #[must_use]
    pub fn volume(self, volume: f32) -> Play {
        Play { volume, ..self }
    }

    /// With this pitch (speed).
    #[must_use]
    pub fn pitch(self, pitch: f32) -> Play {
        Play { pitch, ..self }
    }

    /// With this pan.
    #[must_use]
    pub fn pan(self, pan: f32) -> Play {
        Play { pan, ..self }
    }

    /// Looping or not.
    #[must_use]
    pub fn looping(self, looping: bool) -> Play {
        Play { looping, ..self }
    }

    /// On this bus.
    #[must_use]
    pub fn bus(self, bus: Bus) -> Play {
        Play { bus, ..self }
    }
}

/// A command for the audio thread. `at` is the trace-clock time of the
/// tick that sent it, or 0 for "as soon as possible" (D128).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Command {
    Play {
        at: u64,
        voice: Voice,
        sound: u32,
        sound_generation: u32,
        play: Play,
    },
    Stop {
        at: u64,
        voice: Voice,
    },
    Volume {
        voice: Voice,
        volume: f32,
    },
    Pitch {
        voice: Voice,
        pitch: f32,
    },
    Position {
        voice: Voice,
        position: kiln_math::Vec3,
    },
    Listener(Listener),
    BusVolume {
        bus: Bus,
        volume: f32,
    },
    Master {
        volume: f32,
    },
    /// F9: pause or resume the buses that follow the ticks.
    PauseTicks(bool),
    /// A reset or seek: stop every voice on those buses.
    StopTicks,
}

/// Where the sound is heard from (D129).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Listener {
    pub position: kiln_math::Vec3,
    /// The listener's right, a unit vector: sounds to this side pan
    /// right.
    pub right: kiln_math::Vec3,
}

impl Default for Listener {
    fn default() -> Listener {
        Listener {
            position: kiln_math::Vec3::ZERO,
            right: kiln_math::Vec3::X,
        }
    }
}

/// What the audio thread tells the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Report {
    /// A voice ended (played out, stopped, stolen, or never started): its
    /// handle can be reused. Never dropped: the ring has room for every
    /// voice.
    Ended(Voice),
    /// One run of the mix: trace ticks at its start and end, and its
    /// voices (D129's audio track). Dropped when the ring is nearly full.
    Block {
        start: u64,
        end: u64,
        mixed: u16,
        virtual_voices: u16,
    },
}

/// Numbers both sides read and write without locks.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The trace clock's ns per tick, as `f64` bits (the main thread
    /// measures it; the audio thread can't take the trace's lock).
    pub ns_per_tick: AtomicU64,
    /// The start delay in use, in samples (D128).
    pub delay: AtomicU32,
    /// Commands whose tick time had passed when they arrived, so they
    /// started at once (D128).
    pub late: AtomicU64,
    /// Plays of a sound with no samples (not loaded yet, or removed).
    pub silent_plays: AtomicU64,
    /// Voices stopped to make room for another copy of their sound.
    pub stolen: AtomicU64,
    /// Block reports dropped because the game wasn't reading them.
    pub dropped_reports: AtomicU64,
    /// 0 no device, 1 playing.
    pub device: AtomicU32,
    /// The device's rate and channel count, when playing.
    pub device_rate: AtomicU32,
    pub device_channels: AtomicU32,
    /// Callbacks run.
    pub callbacks: AtomicU64,
    /// Device errors seen (each closes the device and retries).
    pub device_errors: AtomicU64,
}

impl Shared {
    pub fn ns_per_tick(&self) -> f64 {
        f64::from_bits(self.ns_per_tick.load(Relaxed))
    }

    pub fn set_ns_per_tick(&self, v: f64) {
        self.ns_per_tick.store(v.to_bits(), Relaxed);
    }
}
