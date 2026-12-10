//! # kiln-audio (Phase 14: mixed, positional sound)
//!
//! Sound effects and music, mixed by kiln, placed in the world, on time
//! with the ticks (D124–D130).
//!
//! ```
//! use kiln_audio::{Audio, AudioConfig, Play, SoundData, Sounds};
//! use kiln_math::Vec3;
//!
//! // The runtime owns an `Audio` and lends it as `ctx.audio`; a test or
//! // tool makes one without a device and drives the mixer itself.
//! let (mut audio, mut mixer) = Audio::headless(&AudioConfig::default());
//! let mut sounds = Sounds::new();
//! let beep = sounds.add(SoundData::from_f32(1, &[0.5; 4_800]));
//! audio.sync(&mut sounds); // the samples go to the audio thread once
//!
//! let voice = audio.play(beep, Play::at(Vec3::new(2.0, 0.0, 0.0)));
//! audio.flush(); // the runtime does this after each tick and frame
//! let mut block = [0.0f32; 960];
//! mixer.mix(&mut block, None); // what the device's callback does
//! assert!(block[1] > block[0]); // to the listener's right
//! # let _ = voice;
//! ```
//!
//! ## How it works
//! - **The device asks, kiln answers** (D124). cpal opens the default
//!   output at 48 kHz stereo; every 10 ms Windows calls back for the next
//!   480 frames on a high-priority thread, and [`Mixer::mix`] runs right
//!   there. It never locks, allocates or frees. No device (WSL, CI, a PC
//!   without sound) is not an error: the game runs silently and the
//!   device thread retries each second.
//! - **The game sends commands, never shares state** (D125). "Play this
//!   here", "stop that" go through a lock-free ring as small `Copy`
//!   values; reports come back through another. A sound's samples reach
//!   the audio thread once ([`Sounds`] → [`Audio::sync`]) and come back to
//!   be freed: the audio thread never frees memory.
//! - **Sounds are baked ready to play** (D126): 48 kHz, as 16-bit PCM
//!   (effects) or QOA (music, long loops: a fifth of the size, decoded as
//!   it plays). Everything is in memory.
//! - **The mixer** (D127): a voice at speed 1 copies its samples (0.6 ns
//!   a frame); a pitched one interpolates (cubic Hermite). Gains glide
//!   across each block and a stopped voice fades over 5 ms, so nothing
//!   clicks. Four [`Bus`]es, a master and a peak limiter. 128 voices
//!   mixed; past that the least important go *virtual* (time passes,
//!   nothing is heard) until there's room. Each sound has an instance
//!   limit (the oldest copy is stopped). The same sound started twice in
//!   one tick plays once, louder.
//! - **On time with the ticks** (D128, D130). Ticks run in bursts at the
//!   start of frames, so "start in the next block" would put a steady
//!   rhythm up to 13 ms off at 144 Hz. Instead each command carries its
//!   tick's time, and starts at that time plus a delay the audio thread
//!   measures, at the exact sample. Commands from `render` start at once.
//! - **In the world** (D129): a listener (the camera, unless the game
//!   sets one) and placed voices: distance fade (OpenAL's inverse distance
//!   clamped) and equal-power panning.
//! - **Seeing it** (D129): each block's run is an "audio" track in F12's
//!   trace, and the overlay counts voices, callback time, the start
//!   delay, late and dropped commands.

mod clock;
mod command;
mod device;
mod mixer;
mod resample;
mod sound;
mod voice;

#[cfg(test)]
mod tests;

pub use command::{Bus, Play, Voice};
pub use mixer::Mixer;
pub use sound::{Sound, SoundData, SoundSettings, Sounds};

use command::{Command, Listener, Report, Shared};
use device::{Device, Parked};
use kiln_core::Handle;
use kiln_math::{Mat4, Vec3};
use kiln_trace::counter;
use sound::Change;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, PoisonError};

/// How to set up sound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    /// Open the sound device. Off (`KILN_AUDIO=0`), everything works but
    /// nothing is heard.
    pub device: bool,
    /// Voices mixed at once (D127): 128.
    pub voices: usize,
    /// Voices playing at once, mixed or virtual: the voice handles there
    /// are. 512.
    pub max_voices: usize,
    /// Sounds a [`Sounds`] store can hand to the audio thread: 4,096.
    pub max_sounds: usize,
    /// Room in the command ring: 4,096. A full ring drops commands (and
    /// counts them); the game never waits.
    pub commands: usize,
}

impl Default for AudioConfig {
    fn default() -> AudioConfig {
        AudioConfig {
            device: true,
            voices: 128,
            max_voices: 512,
            max_sounds: 4096,
            commands: 4096,
        }
    }
}

/// What sound did lately, for the overlay and tests (D129).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioStats {
    /// Voices mixed in the last block reported.
    pub mixed: u32,
    /// Voices virtual in it.
    pub virtual_voices: u32,
    /// The slowest mix this frame, in µs (0 if none ran).
    pub mix_us: f32,
    /// Mixes reported this frame.
    pub blocks: u32,
    /// The start delay in use, in ms (D128).
    pub delay_ms: f32,
    /// Commands that arrived after their time + delay (they started at
    /// once), since the start.
    pub late: u64,
    /// Commands dropped because the ring was full or no voice handle was
    /// free, since the start.
    pub dropped: u64,
    /// Plays of sounds with no samples yet, since the start.
    pub silent_plays: u64,
    /// Voices stopped for their sound's instance limit, since the start.
    pub stolen: u64,
    /// Voice handles in use (playing, virtual or about to start).
    pub voices_in_use: u32,
    /// The device's rate and channels, if one is open.
    pub device: Option<(u32, u32)>,
}

/// The game's side of sound: what `ctx.audio` is. Plays and stops sounds,
/// moves them, sets the listener and the buses; the commands reach the
/// audio thread at each [`flush`](Audio::flush) (the runtime flushes
/// after every tick and every frame).
#[derive(Debug)]
pub struct Audio {
    commands: rtrb::Producer<Command>,
    changes: rtrb::Producer<Change>,
    reports: rtrb::Consumer<Report>,
    garbage: rtrb::Consumer<Box<SoundData>>,
    shared: Arc<Shared>,
    parked: Parked,
    device: Option<Device>,
    /// Each voice handle's generation, whether it is in use, and the free
    /// ones.
    generations: Vec<u16>,
    live: Vec<bool>,
    free: Vec<u16>,
    /// The time stamped on commands: a tick's (D128), or 0 for at once.
    at: u64,
    /// Plays are ignored (a seek's catch-up ticks).
    muted: bool,
    /// Commands waiting for the next flush.
    pending: Vec<Command>,
    /// The game set the listener itself: the camera no longer does.
    own_listener: bool,
    stats: AudioStats,
    dropped: u64,
}

impl Audio {
    /// Sound with the device opened on its own thread (unless
    /// `config.device` is off). Returns at once: the device opens in the
    /// background, and until it does (or if it never does) sound is
    /// silent.
    #[must_use]
    pub fn new(config: &AudioConfig) -> Audio {
        let (mut audio, mixer) = Audio::headless(config);
        *audio.parked.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(mixer));
        if config.device {
            audio.device = Some(Device::start(audio.parked.clone(), audio.shared.clone()));
        }
        audio
    }

    /// Sound with no device: the caller gets the [`Mixer`] and calls
    /// [`Mixer::mix`] itself (tests, tools, offline rendering).
    #[must_use]
    pub fn headless(config: &AudioConfig) -> (Audio, Mixer) {
        let voices = config.max_voices.clamp(1, 1 << 16);
        let (ctx, crx) = rtrb::RingBuffer::new(config.commands.max(16));
        let (ltx, lrx) = rtrb::RingBuffer::new(1024);
        // Room for every voice's end report, and for the block reports of
        // a second or two without frames.
        let (rtx, rrx) = rtrb::RingBuffer::new(voices + 512);
        // Room for every sound's samples, and every change in flight.
        let (gtx, grx) = rtrb::RingBuffer::new(config.max_sounds + 1024);
        let shared = Arc::new(Shared::default());
        shared.set_ns_per_tick(kiln_trace::ns_per_tick());
        let mixer = Mixer::new(crx, lrx, rtx, gtx, shared.clone(), config);
        #[allow(clippy::cast_possible_truncation, reason = "at most 65,536 voices")]
        let free = (0..voices).rev().map(|i| i as u16).collect();
        let audio = Audio {
            commands: ctx,
            changes: ltx,
            reports: rrx,
            garbage: grx,
            shared,
            parked: Arc::new(Mutex::new(None)),
            device: None,
            generations: vec![0; voices],
            live: vec![false; voices],
            free,
            at: 0,
            muted: false,
            pending: Vec::with_capacity(1024),
            own_listener: false,
            stats: AudioStats::default(),
            dropped: 0,
        };
        (audio, mixer)
    }

    /// Plays `sound` and returns its voice ([`Voice::NONE`] if every
    /// voice handle is in use). Inside a tick it starts at the tick's
    /// time plus the start delay (D128); from `render`, at once.
    ///
    /// The same sound played twice in one tick (not placed, not looping,
    /// same bus, pitch and pan) plays once, louder: the volumes add as
    /// powers, at most twice the louder. Both calls get the same voice.
    pub fn play(&mut self, sound: Handle<Sound>, play: Play) -> Voice {
        if self.muted {
            return Voice::NONE;
        }
        if self.at != 0 && play.position.is_none() && !play.looping {
            for c in &mut self.pending {
                if let Command::Play {
                    voice,
                    sound: s,
                    sound_generation: g,
                    play: p,
                    ..
                } = c
                    && *s == sound.index()
                    && *g == sound.generation()
                    && p.position.is_none()
                    && !p.looping
                    && p.bus == play.bus
                    && p.pitch == play.pitch
                    && p.pan == play.pan
                {
                    let (a, b) = (p.volume, play.volume);
                    p.volume = (a * a + b * b).sqrt().min(2.0 * a.max(b));
                    return *voice;
                }
            }
        }
        let Some(i) = self.free.pop() else {
            self.dropped += 1;
            return Voice::NONE;
        };
        let i = usize::from(i);
        let g = self.generations[i].wrapping_add(1).max(1);
        self.generations[i] = g;
        self.live[i] = true;
        #[allow(clippy::cast_possible_truncation, reason = "at most 65,536 voices")]
        let voice = Voice::new(i as u16, g);
        self.pending.push(Command::Play {
            at: self.at,
            voice,
            sound: sound.index(),
            sound_generation: sound.generation(),
            play,
        });
        voice
    }

    /// Stops `voice` with a 5 ms fade (at the tick's time, inside a tick).
    pub fn stop(&mut self, voice: Voice) {
        if self.is_playing(voice) {
            self.pending.push(Command::Stop { at: self.at, voice });
        }
    }

    /// Changes `voice`'s volume; it glides there over a block.
    pub fn set_volume(&mut self, voice: Voice, volume: f32) {
        if self.is_playing(voice) {
            self.pending.push(Command::Volume { voice, volume });
        }
    }

    /// Changes `voice`'s pitch (speed).
    pub fn set_pitch(&mut self, voice: Voice, pitch: f32) {
        if self.is_playing(voice) {
            self.pending.push(Command::Pitch { voice, pitch });
        }
    }

    /// Moves a placed voice (or places one that wasn't).
    pub fn set_position(&mut self, voice: Voice, position: Vec3) {
        if self.is_playing(voice) {
            self.pending.push(Command::Position { voice, position });
        }
    }

    /// Whether `voice` is still playing (as far as the game has heard:
    /// its end report arrives a frame or so after it ends).
    #[must_use]
    pub fn is_playing(&self, voice: Voice) -> bool {
        let i = voice.index();
        !voice.is_none()
            && i < self.live.len()
            && self.live[i]
            && self.generations[i] == voice.generation()
    }

    /// Hears from `position`, with `forward` and `up` giving the listener's
    /// right. From then on the camera no longer moves the listener.
    pub fn set_listener(&mut self, position: Vec3, forward: Vec3, up: Vec3) {
        self.own_listener = true;
        let right = forward.cross(up).normalize_or_zero();
        self.pending
            .push(Command::Listener(Listener { position, right }));
    }

    /// The runtime calls this with the camera's view matrix each frame
    /// (`RenderCtx::set_camera`): the listener follows the camera until
    /// the game sets its own ([`set_listener`](Audio::set_listener)).
    pub fn follow_camera(&mut self, view: &Mat4) {
        if self.own_listener {
            return;
        }
        let world = view.inverse();
        let c = world.cols;
        self.pending.push(Command::Listener(Listener {
            position: Vec3::new(c[3].x, c[3].y, c[3].z),
            right: Vec3::new(c[0].x, c[0].y, c[0].z).normalize_or_zero(),
        }));
    }

    /// Sets a bus's volume (it glides there over a block).
    pub fn set_bus_volume(&mut self, bus: Bus, volume: f32) {
        self.pending.push(Command::BusVolume { bus, volume });
    }

    /// Sets the master volume.
    pub fn set_master_volume(&mut self, volume: f32) {
        self.pending.push(Command::Master { volume });
    }

    /// Pauses or resumes the buses that follow the ticks (F9, D129):
    /// their voices fade out over a block and hold their place.
    pub fn pause_ticks(&mut self, paused: bool) {
        self.pending.push(Command::PauseTicks(paused));
    }

    /// Stops every voice on the buses that follow the ticks: a reset or
    /// seek put the simulation somewhere their sounds didn't come from
    /// (D129). Music and the UI play on.
    pub fn stop_ticks(&mut self) {
        // Plays not yet sent are dropped with the rest.
        let (live, free) = (&mut self.live, &mut self.free);
        self.pending.retain(|c| match c {
            Command::Play { voice, play, .. } if play.bus.follows_ticks() => {
                live[voice.index()] = false;
                #[allow(clippy::cast_possible_truncation, reason = "at most 65,536 voices")]
                free.push(voice.index() as u16);
                false
            }
            _ => true,
        });
        self.pending.push(Command::StopTicks);
        self.flush();
    }

    /// The trace time stamped on the commands that follow: a tick's own
    /// time (D128), or `None` for "at once" (`render`). The runtime sets
    /// it before each tick and before `render`.
    pub fn set_time(&mut self, at: Option<u64>) {
        // 0 means "at once", so a tick's time is never 0.
        self.at = match at {
            Some(t) => t.max(1),
            None => 0,
        };
    }

    /// The trace time stamped on commands now: the running tick's, or
    /// `None` (`render`: at once).
    #[must_use]
    pub fn time(&self) -> Option<u64> {
        (self.at != 0).then_some(self.at)
    }

    /// Ignores plays until unmuted: the runtime mutes the ticks a seek
    /// runs at once (their sounds would all start together).
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// Sends the commands given since the last flush. A full ring drops
    /// the rest (counted in [`AudioStats::dropped`]); their voices end at
    /// once.
    pub fn flush(&mut self) {
        let mut i = 0;
        for &c in &self.pending {
            if self.commands.push(c).is_err() {
                break;
            }
            i += 1;
        }
        for c in &self.pending[i..] {
            self.dropped += 1;
            if let Command::Play { voice, .. } = c {
                self.live[voice.index()] = false;
                #[allow(clippy::cast_possible_truncation, reason = "at most 65,536 voices")]
                self.free.push(voice.index() as u16);
            }
        }
        self.pending.clear();
    }

    /// Sends what changed in `sounds` (new samples, settings, removals)
    /// to the audio thread. The runtime calls it each frame with the
    /// game's store ([`kiln_runtime::Game::sounds`]); a game without the
    /// runtime calls it itself. What doesn't fit the ring waits for the
    /// next call, in order.
    ///
    /// [`kiln_runtime::Game::sounds`]: https://docs.rs/kiln-runtime
    pub fn sync(&mut self, sounds: &mut Sounds) {
        let changes = sounds.changes_mut();
        let n = changes.len().min(self.changes.slots());
        for c in changes.drain(..n) {
            let _ = self.changes.push(c);
        }
    }

    /// Once a frame, before the ticks (the runtime calls it): reads the
    /// audio thread's reports (voices ended, each mix's time for the
    /// trace's "audio" track), frees the samples it sent back, and records
    /// the overlay's counters. With no device open it also lets the
    /// mixer take what was sent, so loads land and voices end.
    pub fn begin_frame(&mut self) {
        self.shared.set_ns_per_tick(kiln_trace::ns_per_tick());
        if self.shared.device.load(Relaxed) == 0
            && let Ok(mut g) = self.parked.try_lock()
            && let Some(m) = g.as_mut()
        {
            m.idle();
        }
        self.stats.blocks = 0;
        self.stats.mix_us = 0.0;
        let ns = self.shared.ns_per_tick();
        while let Ok(r) = self.reports.pop() {
            match r {
                Report::Ended(v) => {
                    let i = v.index();
                    if i < self.live.len() && self.live[i] && self.generations[i] == v.generation()
                    {
                        self.live[i] = false;
                        #[allow(
                            clippy::cast_possible_truncation,
                            reason = "at most 65,536 voices"
                        )]
                        self.free.push(i as u16);
                    }
                }
                Report::Block {
                    start,
                    end,
                    mixed,
                    virtual_voices,
                } => {
                    kiln_trace::audio_zone("audio::mix", start, end);
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_precision_loss,
                        reason = "µs"
                    )]
                    let us = (end.saturating_sub(start) as f64 * ns / 1000.0) as f32;
                    self.stats.mix_us = self.stats.mix_us.max(us);
                    self.stats.blocks += 1;
                    self.stats.mixed = u32::from(mixed);
                    self.stats.virtual_voices = u32::from(virtual_voices);
                }
            }
        }
        // The audio thread never frees: its old samples are freed here.
        while let Ok(data) = self.garbage.pop() {
            drop(data);
        }
        let s = &self.shared;
        #[allow(clippy::cast_precision_loss, reason = "samples to ms")]
        {
            self.stats.delay_ms = s.delay.load(Relaxed) as f32 / 48.0;
        }
        self.stats.late = s.late.load(Relaxed);
        self.stats.dropped = self.dropped;
        self.stats.silent_plays = s.silent_plays.load(Relaxed);
        self.stats.stolen = s.stolen.load(Relaxed);
        #[allow(clippy::cast_possible_truncation, reason = "at most 65,536 voices")]
        {
            self.stats.voices_in_use = (self.live.len() - self.free.len()) as u32;
        }
        self.stats.device = (s.device.load(Relaxed) == 1)
            .then(|| (s.device_rate.load(Relaxed), s.device_channels.load(Relaxed)));
        let st = &self.stats;
        counter!("audio voices", st.mixed);
        counter!("audio virtual", st.virtual_voices);
        counter!("audio mix us", st.mix_us);
        counter!("audio delay ms", st.delay_ms);
        counter!("audio late", st.late);
        counter!("audio dropped", st.dropped);
    }

    /// What sound did lately (updated by
    /// [`begin_frame`](Audio::begin_frame)).
    #[must_use]
    pub fn stats(&self) -> AudioStats {
        self.stats
    }
}

/// The mix converter (D127), as a device at another rate uses it: for
/// the benchmark only.
#[doc(hidden)]
#[derive(Debug)]
pub struct BenchResampler(resample::Resampler);

/// A converter from 48 kHz to `rate`, for the benchmark.
#[doc(hidden)]
#[must_use]
pub fn bench_resampler(rate: u32) -> BenchResampler {
    BenchResampler(resample::Resampler::new(rate))
}

/// Fills `out` (stereo at the converter's rate) from `mixer`, for the
/// benchmark.
#[doc(hidden)]
pub fn bench_resample(r: &mut BenchResampler, out: &mut [f32], mixer: &mut Mixer) {
    r.0.process(out, mixer, None);
}
