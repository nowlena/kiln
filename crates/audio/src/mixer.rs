//! The audio thread's side: [`Mixer`], which the device's callback calls
//! for each block (D124, D127). It reads the command ring, starts and
//! stops voices at their samples, mixes the audible ones, and reports
//! back. Nothing in it allocates, locks or frees (D125, D129).

use crate::Voice;
use crate::clock::StartClock;
use crate::command::{Bus, Command, Listener, Report, Shared};
use crate::sound::{Change, SoundData, SoundSettings};
use crate::voice::{self, MAX_RUN, SCRATCH_FRAMES, State, VoiceState};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// A sound's slot on the audio thread.
#[derive(Debug, Default)]
struct Slot {
    data: Option<Box<SoundData>>,
    generation: u32,
    settings: SoundSettings,
    /// Its voices that aren't stopping, for the instance limit.
    playing: u16,
}

/// A voice's gains this block (left, right), before the mixed/virtual
/// choice: volume × sound × bus × distance, panned (D129).
fn target(
    listener: &Listener,
    v: &VoiceState,
    settings: &SoundSettings,
    bus: f32,
    channels: u8,
) -> [f32; 2] {
    let mut g = v.play.volume * settings.volume * bus;
    let mut pan = v.play.pan;
    if let Some(p) = v.play.position {
        let to = p - listener.position;
        let d = to.length();
        let min = settings.min_distance.max(1e-3);
        let dc = d.clamp(min, settings.max_distance.max(min));
        g *= min / (min + settings.rolloff * (dc - min));
        if d > 1e-4 {
            pan += to.dot(listener.right) / d;
        }
    }
    let pan = pan.clamp(-1.0, 1.0);
    // Equal power: left cos θ, right sin θ, θ from 0 to a quarter turn.
    let (s, c) = kiln_math::sin_cos((pan + 1.0) * std::f32::consts::FRAC_PI_4);
    if channels == 2 {
        // A stereo sound centred plays at its own level in each ear.
        let k = std::f32::consts::SQRT_2 * g;
        [c * k, s * k]
    } else {
        [c * g, s * g]
    }
}

/// The peak limiter on the master (D127): never lets a sample past
/// `CEILING`. It drops at once to what the loudest sample needs and
/// recovers with a 100 ms time constant, so many sounds at once get
/// quieter instead of clipping.
#[derive(Clone, Copy, Debug)]
struct Limiter {
    gain: f32,
    /// The smallest gain since the last report.
    least: f32,
}

const CEILING: f32 = 0.98;
/// Per-sample recovery: `1 / (0.1 s × 48,000)`.
const RELEASE: f32 = 1.0 / 4_800.0;

impl Limiter {
    fn process(&mut self, out: &mut [f32], master0: f32, master1: f32) {
        #[allow(clippy::cast_precision_loss, reason = "a block length")]
        let dm = (master1 - master0) / (out.len() / 2).max(1) as f32;
        let mut m = master0;
        let mut g = self.gain;
        for o in out.as_chunks_mut::<2>().0 {
            let peak = o[0].abs().max(o[1].abs()) * m;
            if peak * g > CEILING {
                g = CEILING / peak;
            }
            o[0] *= g * m;
            o[1] *= g * m;
            self.least = self.least.min(g);
            g += (1.0 - g) * RELEASE;
            m += dm;
        }
        self.gain = g;
    }
}

/// The mixer: everything the audio thread owns. Made in pairs with an
/// [`Audio`](crate::Audio) ([`Audio::new`](crate::Audio::new) hands it
/// to the device; [`Audio::headless`](crate::Audio::headless) hands it to
/// the caller, for tests and tools).
#[derive(Debug)]
pub struct Mixer {
    commands: rtrb::Consumer<Command>,
    changes: rtrb::Consumer<Change>,
    reports: rtrb::Producer<Report>,
    garbage: rtrb::Producer<Box<SoundData>>,
    shared: Arc<Shared>,
    slots: Vec<Slot>,
    voices: Vec<VoiceState>,
    /// Indices of voices that aren't free.
    active: Vec<u16>,
    /// (keep score, index) for choosing the mixed voices.
    rank: Vec<(u32, u16)>,
    scratch: Vec<i16>,
    mixed_limit: usize,
    bus_volume: [f32; Bus::COUNT],
    master: f32,
    master_now: f32,
    ticks_paused: bool,
    listener: Listener,
    limiter: Limiter,
    clock: StartClock,
    /// Samples made so far: the next block's first.
    sample: u64,
    serial: u64,
}

impl Mixer {
    pub(crate) fn new(
        commands: rtrb::Consumer<Command>,
        changes: rtrb::Consumer<Change>,
        reports: rtrb::Producer<Report>,
        garbage: rtrb::Producer<Box<SoundData>>,
        shared: Arc<Shared>,
        config: &crate::AudioConfig,
    ) -> Mixer {
        let voices = config.max_voices.clamp(1, 1 << 16);
        Mixer {
            commands,
            changes,
            reports,
            garbage,
            shared,
            slots: (0..config.max_sounds).map(|_| Slot::default()).collect(),
            voices: vec![VoiceState::default(); voices],
            active: Vec::with_capacity(voices),
            rank: Vec::with_capacity(voices),
            scratch: vec![0; SCRATCH_FRAMES * 2],
            mixed_limit: config.voices.max(1),
            bus_volume: [1.0; Bus::COUNT],
            master: 1.0,
            master_now: 1.0,
            ticks_paused: false,
            listener: Listener::default(),
            limiter: Limiter {
                gain: 1.0,
                least: 1.0,
            },
            clock: StartClock::new(),
            sample: 0,
            serial: 0,
        }
    }

    /// Mixes the next `out.len() / 2` frames (stereo, interleaved, 48 kHz)
    /// into `out`, overwriting it. `now` is the trace time (`kiln_trace::
    /// now()`) the block is due to be played from: the callback's start.
    /// `None` when this is a second call in the same callback (a device
    /// that needs the mix converted asks for it in pieces).
    ///
    /// Allocates nothing, locks nothing, frees nothing.
    pub fn mix(&mut self, out: &mut [f32], now: Option<u64>) {
        let started = kiln_trace::now();
        if let Some(now) = now {
            self.clock
                .update(now, self.sample, self.shared.ns_per_tick());
        }
        self.receive();
        out.fill(0.0);
        let mut mixed = 0;
        let mut virtual_voices = 0;
        for chunk in out.chunks_mut(MAX_RUN * 2) {
            (mixed, virtual_voices) = self.render(chunk);
        }
        let master = self.master;
        self.limiter.process(out, self.master_now, master);
        self.master_now = master;
        self.shared.delay.store(
            u32::try_from(self.clock.delay(self.sample)).unwrap_or(u32::MAX),
            Relaxed,
        );
        // Room is kept for every voice's end report.
        if self.reports.slots() > self.voices.len() {
            let _ = self.reports.push(Report::Block {
                start: started,
                end: kiln_trace::now(),
                mixed,
                virtual_voices,
            });
        } else {
            self.shared.dropped_reports.fetch_add(1, Relaxed);
        }
    }

    /// Applies what arrived, as if the device had asked for nothing: plays
    /// end at once. For when no device is open (D124), so loads and
    /// settings still land and the game's voice handles come back.
    pub(crate) fn idle(&mut self) {
        self.receive();
        while let Some(&i) = self.active.last() {
            self.end_voice(usize::from(i));
            self.active.pop();
        }
    }

    /// Samples made so far.
    #[must_use]
    pub fn samples(&self) -> u64 {
        self.sample
    }

    /// Voices that aren't free (mixed, virtual or waiting to start).
    #[must_use]
    pub fn active_voices(&self) -> usize {
        self.active.len()
    }

    /// The limiter's smallest gain since the last call (1: it did
    /// nothing).
    pub fn take_limiter_least(&mut self) -> f32 {
        std::mem::replace(&mut self.limiter.least, 1.0)
    }

    /// Reads every sound change and command waiting in the rings.
    fn receive(&mut self) {
        while let Ok(change) = self.changes.pop() {
            self.change(change);
        }
        while let Ok(cmd) = self.commands.pop() {
            self.apply(cmd);
        }
    }

    fn change(&mut self, change: Change) {
        match change {
            Change::Load {
                slot: i,
                generation,
                data,
            } => {
                let Some(slot) = self.slots.get_mut(i as usize) else {
                    // Past the table: straight back to be freed.
                    let _ = self.garbage.push(data);
                    return;
                };
                slot.generation = generation;
                let old = slot.data.replace(data);
                // Voices of the replaced samples (a hot reload) end now.
                if let Some(old) = old {
                    self.cut_sound(i);
                    let _ = self.garbage.push(old);
                }
            }
            Change::Settings {
                slot,
                generation,
                settings,
            } => {
                if let Some(s) = self.slots.get_mut(slot as usize)
                    && s.generation == generation
                {
                    s.settings = settings;
                }
            }
            Change::Unload { slot } => {
                if (slot as usize) < self.slots.len() {
                    self.cut_sound(slot);
                    let s = &mut self.slots[slot as usize];
                    s.generation = 0;
                    if let Some(old) = s.data.take() {
                        let _ = self.garbage.push(old);
                    }
                }
            }
        }
    }

    fn apply(&mut self, cmd: Command) {
        match cmd {
            Command::Play {
                at,
                voice,
                sound,
                sound_generation,
                play,
            } => self.play(at, voice, sound, sound_generation, play),
            Command::Stop { at, voice } => {
                if self.voice_mut(voice).is_none() {
                    return;
                }
                let (stop, _) = self.clock.start_of(at, self.sample);
                let v = &mut self.voices[voice.index()];
                if v.state == State::Waiting && stop <= v.start_at {
                    self.end_voice(voice.index());
                    self.remove_active(voice.index());
                } else if v.state != State::Stopping {
                    v.stop_at = v.stop_at.min(stop);
                }
            }
            Command::Volume { voice, volume } => {
                if let Some(v) = self.voice_mut(voice) {
                    v.play.volume = volume;
                }
            }
            Command::Pitch { voice, pitch } => {
                if let Some(v) = self.voice_mut(voice) {
                    v.play.pitch = pitch;
                    v.step = voice::step_of(pitch);
                }
            }
            Command::Position { voice, position } => {
                if let Some(v) = self.voice_mut(voice) {
                    v.play.position = Some(position);
                }
            }
            Command::Listener(l) => self.listener = l,
            Command::BusVolume { bus, volume } => self.bus_volume[bus as usize] = volume,
            Command::Master { volume } => self.master = volume,
            Command::PauseTicks(p) => self.ticks_paused = p,
            Command::StopTicks => {
                let mut i = 0;
                while i < self.active.len() {
                    let idx = usize::from(self.active[i]);
                    let v = &mut self.voices[idx];
                    if v.play.bus.follows_ticks() {
                        if v.state == State::Waiting {
                            self.end_voice(idx);
                            self.active.swap_remove(i);
                            continue;
                        }
                        self.begin_stop(idx);
                    }
                    i += 1;
                }
            }
        }
    }

    fn play(&mut self, at: u64, voice: Voice, sound: u32, generation: u32, play: crate::Play) {
        let idx = voice.index();
        if idx >= self.voices.len() {
            return;
        }
        let loaded = self
            .slots
            .get(sound as usize)
            .is_some_and(|s| s.generation == generation && s.data.is_some());
        // The slot might still be playing an older voice (it can't: the
        // game reuses a handle only after its end report).
        if self.voices[idx].state != State::Free {
            self.end_voice(idx);
            self.remove_active(idx);
        }
        if !loaded {
            self.shared.silent_plays.fetch_add(1, Relaxed);
            self.voices[idx].generation = voice.generation();
            self.end_voice(idx);
            return;
        }
        // The instance limit: the oldest copy fades out.
        let slot = &self.slots[sound as usize];
        let limit = slot.settings.max_instances;
        if limit > 0 && slot.playing >= limit {
            let oldest = self
                .active
                .iter()
                .map(|&i| usize::from(i))
                .filter(|&i| {
                    let v = &self.voices[i];
                    v.sound == sound && matches!(v.state, State::Playing | State::Waiting)
                })
                .min_by_key(|&i| self.voices[i].serial);
            if let Some(i) = oldest {
                self.shared.stolen.fetch_add(1, Relaxed);
                if self.voices[i].state == State::Waiting {
                    self.end_voice(i);
                    self.remove_active(i);
                } else {
                    self.begin_stop(i);
                }
            }
        }
        let (start, late) = self.clock.start_of(at, self.sample);
        if late {
            self.shared.late.fetch_add(1, Relaxed);
        }
        self.serial += 1;
        let v = &mut self.voices[idx];
        *v = VoiceState {
            generation: voice.generation(),
            state: State::Waiting,
            sound,
            start_at: start,
            stop_at: u64::MAX,
            pos: 0,
            step: voice::step_of(play.pitch),
            play,
            gain: [0.0; 2],
            fade_left: 0,
            was_mixed: false,
            mixed: false,
            serial: self.serial,
            qoa: voice::QoaReader::default(),
        };
        self.slots[sound as usize].playing += 1;
        #[allow(clippy::cast_possible_truncation, reason = "voices are at most 65,536")]
        self.active.push(idx as u16);
    }

    /// The voice `voice` names, if it is still that voice.
    fn voice_mut(&mut self, voice: Voice) -> Option<&mut VoiceState> {
        self.voices
            .get_mut(voice.index())
            .filter(|v| v.generation == voice.generation() && v.state != State::Free)
    }

    /// Starts a voice's fade out (D127).
    fn begin_stop(&mut self, idx: usize) {
        let v = &mut self.voices[idx];
        if v.state == State::Playing {
            v.state = State::Stopping;
            v.fade_left = voice::FADE;
            if let Some(s) = self.slots.get_mut(v.sound as usize) {
                s.playing = s.playing.saturating_sub(1);
            }
        }
    }

    /// Frees a voice and reports it.
    fn end_voice(&mut self, idx: usize) {
        let v = &mut self.voices[idx];
        if matches!(v.state, State::Playing | State::Waiting)
            && let Some(s) = self.slots.get_mut(v.sound as usize)
        {
            s.playing = s.playing.saturating_sub(1);
        }
        v.state = State::Free;
        #[allow(clippy::cast_possible_truncation, reason = "voices are at most 65,536")]
        let report = Report::Ended(Voice::new(idx as u16, v.generation));
        // Room for every voice's report is kept (blocks stop first).
        let _ = self.reports.push(report);
    }

    fn remove_active(&mut self, idx: usize) {
        if let Some(i) = self.active.iter().position(|&a| usize::from(a) == idx) {
            self.active.swap_remove(i);
        }
    }

    /// Ends every voice of a sound whose samples are going away.
    fn cut_sound(&mut self, slot: u32) {
        let mut i = 0;
        while i < self.active.len() {
            let idx = usize::from(self.active[i]);
            if self.voices[idx].sound == slot {
                self.end_voice(idx);
                self.active.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// Mixes one run (at most [`MAX_RUN`] frames) into `out`. Returns the
    /// voices mixed and virtual.
    fn render(&mut self, out: &mut [f32]) -> (u16, u16) {
        let n = out.len() / 2;
        let block_start = self.sample;
        // Bus volumes ramp from where they were: the voices' gains carry
        // them.
        let buses = self.bus_volume;
        // Which voices are heard: all, or the `mixed_limit` that matter
        // most (D127).
        let over = self.active.len() > self.mixed_limit;
        self.rank.clear();
        for &i in &self.active {
            let v = &self.voices[usize::from(i)];
            let keep = if !over {
                u32::MAX
            } else if v.state == State::Stopping {
                // Fading out: finish it, or it clicks.
                u32::MAX
            } else {
                let slot = &self.slots[v.sound as usize];
                let channels = slot.data.as_ref().map_or(1, |d| d.channels);
                let t = target(
                    &self.listener,
                    v,
                    &slot.settings,
                    buses[v.play.bus as usize],
                    channels,
                );
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped"
                )]
                let loud = (t[0].max(t[1]).clamp(0.0, 1.0) * 16_777_215.0) as u32;
                u32::from(slot.settings.priority) << 24 | loud
            };
            self.rank.push((keep, i));
        }
        if over {
            let limit = self.mixed_limit;
            self.rank
                .select_nth_unstable_by(limit, |a, b| b.0.cmp(&a.0));
        }
        let limit = if over {
            self.mixed_limit
        } else {
            self.rank.len()
        };
        for (k, &(_, i)) in self.rank.iter().enumerate() {
            self.voices[usize::from(i)].mixed = k < limit;
        }
        let mut mixed = 0u16;
        let mut virtual_voices = 0u16;
        let mut i = 0;
        while i < self.active.len() {
            let idx = usize::from(self.active[i]);
            let v = &mut self.voices[idx];
            let slot = &self.slots[v.sound as usize];
            let ended = match slot.data.as_deref() {
                None => true,
                Some(data) => {
                    let paused = self.ticks_paused && v.play.bus.follows_ticks();
                    if paused && (v.state == State::Waiting || v.gain == [0.0; 2]) {
                        // Held where it is until the ticks resume.
                        i += 1;
                        continue;
                    }
                    let t = if paused {
                        [0.0; 2]
                    } else {
                        let bus = buses[v.play.bus as usize];
                        target(&self.listener, v, &slot.settings, bus, data.channels)
                    };
                    if v.mixed {
                        mixed += 1;
                    } else {
                        virtual_voices += 1;
                    }
                    voice::render(v, data, out, block_start, t, &mut self.scratch)
                }
            };
            if ended {
                self.end_voice(idx);
                self.active.swap_remove(i);
            } else {
                i += 1;
            }
        }
        self.sample += n as u64;
        (mixed, virtual_voices)
    }
}
