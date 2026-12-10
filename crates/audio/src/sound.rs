//! Sounds: their samples ([`SoundData`]) and the game's store of them
//! ([`Sounds`]), which hands out the handles the game plays.

use kiln_core::{Handle, Pool};
use kiln_format::qoa::{self, QoaState};
use kiln_format::sound::{Encoding, MIX_RATE, SoundRecords};

/// A sound in a [`Sounds`] store. The type is only a label for
/// `Handle<Sound>`.
#[derive(Debug)]
pub struct Sound;

/// How a sound plays wherever it plays: its loudness, how many copies
/// may play at once, and how it fades with distance (D127, D129).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundSettings {
    /// Its own volume, times each play's. 1 by default.
    pub volume: f32,
    /// The most copies playing at once; one more stops the oldest (with
    /// a 5 ms fade). 0: no limit. 8 by default.
    pub max_instances: u16,
    /// When more voices play than are mixed, the lower priorities, then
    /// the quieter, go virtual first (D127). 128 by default.
    pub priority: u8,
    /// Positional plays: full volume up to this distance, in metres. 1
    /// by default.
    pub min_distance: f32,
    /// Positional plays: no quieter beyond this distance. 50 by default.
    pub max_distance: f32,
    /// Positional plays: how fast it fades between the two (OpenAL's
    /// "inverse distance clamped": `min / (min + rolloff × (d − min))`).
    /// 1 by default.
    pub rolloff: f32,
}

impl Default for SoundSettings {
    fn default() -> SoundSettings {
        SoundSettings {
            volume: 1.0,
            max_instances: 8,
            priority: 128,
            min_distance: 1.0,
            max_distance: 50.0,
            rolloff: 1.0,
        }
    }
}

/// How the samples are kept.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Samples {
    /// Interleaved 16-bit samples.
    Pcm(Box<[i16]>),
    /// QOA (D126): a filter state per channel per frame, and the slices.
    Qoa {
        states: Box<[QoaState]>,
        slices: Box<[u64]>,
    },
}

/// A sound's samples at 48 kHz, mono or stereo, as 16-bit PCM or QOA
/// (D126). Immutable once made: a [`Sounds`] store hands it to the audio
/// thread once, and it comes back to the main thread to be freed.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundData {
    pub(crate) channels: u8,
    pub(crate) frames: u32,
    pub(crate) samples: Samples,
}

impl SoundData {
    /// 16-bit samples at 48 kHz, interleaved if stereo.
    ///
    /// # Panics
    /// If `channels` isn't 1 or 2, or `samples` isn't whole frames, or is
    /// longer than a day.
    #[must_use]
    pub fn pcm(channels: u8, samples: Vec<i16>) -> SoundData {
        assert!(matches!(channels, 1 | 2), "a sound is mono or stereo");
        assert!(samples.len().is_multiple_of(usize::from(channels)));
        let frames =
            u32::try_from(samples.len() / usize::from(channels)).expect("shorter than a day");
        SoundData {
            channels,
            frames,
            samples: Samples::Pcm(samples.into_boxed_slice()),
        }
    }

    /// Float samples (−1 to 1) at 48 kHz, made 16-bit: a sound the game
    /// makes itself (a tone, a click).
    ///
    /// # Panics
    /// As [`pcm`](SoundData::pcm).
    #[must_use]
    pub fn from_f32(channels: u8, samples: &[f32]) -> SoundData {
        #[allow(clippy::cast_possible_truncation, reason = "clamped to 16 bits")]
        let pcm = samples
            .iter()
            .map(|&x| (x.clamp(-1.0, 1.0) * 32767.0) as i16)
            .collect();
        SoundData::pcm(channels, pcm)
    }

    /// Encodes 16-bit samples as QOA (D126): a fifth of the memory, for
    /// long sounds. The baker does this for sounds over 10 s.
    ///
    /// # Panics
    /// As [`pcm`](SoundData::pcm).
    #[must_use]
    pub fn qoa(channels: u8, samples: &[i16]) -> SoundData {
        assert!(matches!(channels, 1 | 2), "a sound is mono or stereo");
        let enc = qoa::encode(samples, usize::from(channels));
        let frames =
            u32::try_from(samples.len() / usize::from(channels)).expect("shorter than a day");
        SoundData {
            channels,
            frames,
            samples: Samples::Qoa {
                states: enc.states.into_boxed_slice(),
                slices: enc.slices.into_boxed_slice(),
            },
        }
    }

    /// A copy of a baked sound's samples ([`kiln_format::sound::read`]
    /// checked them).
    #[must_use]
    pub fn from_records(r: &SoundRecords<'_>) -> SoundData {
        #[allow(clippy::cast_possible_truncation, reason = "checked to be 1 or 2")]
        let channels = r.info.channels as u8;
        SoundData {
            channels,
            frames: r.info.frames,
            samples: match r.encoding {
                Encoding::Pcm16 => Samples::Pcm(r.pcm.into()),
                Encoding::Qoa => Samples::Qoa {
                    states: r.states.into(),
                    slices: r.slices.into(),
                },
            },
        }
    }

    /// 1 (mono) or 2 (stereo).
    #[must_use]
    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Samples per channel.
    #[must_use]
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// Its length in seconds.
    #[must_use]
    pub fn seconds(&self) -> f32 {
        #[allow(clippy::cast_precision_loss, reason = "a duration")]
        let s = self.frames as f32 / MIX_RATE as f32;
        s
    }

    /// Whether it is kept as QOA.
    #[must_use]
    pub fn is_qoa(&self) -> bool {
        matches!(self.samples, Samples::Qoa { .. })
    }

    /// The memory its samples take, in bytes.
    #[must_use]
    pub fn bytes(&self) -> usize {
        match &self.samples {
            Samples::Pcm(s) => s.len() * 2,
            Samples::Qoa { states, slices } => states.len() * 32 + slices.len() * 8,
        }
    }
}

/// What a store has to tell the audio thread at the next
/// [`Audio::sync`](crate::Audio::sync).
#[derive(Debug)]
pub(crate) enum Change {
    Load {
        slot: u32,
        generation: u32,
        data: Box<SoundData>,
    },
    Settings {
        slot: u32,
        generation: u32,
        settings: SoundSettings,
    },
    Unload {
        slot: u32,
    },
}

/// One sound's entry: what the game side knows of it.
#[derive(Clone, Copy, Debug)]
struct Entry {
    settings: SoundSettings,
    /// Its data has been given (it may not have reached the audio thread
    /// yet).
    ready: bool,
    frames: u32,
    channels: u8,
}

/// The game's sounds: hands out a `Handle<Sound>` for each, and keeps
/// what the audio thread must be told (D125). Like `Meshes` for the
/// renderer: the game (or its `Assets`, which owns one) keeps the store,
/// and [`Audio::sync`](crate::Audio::sync) sends what changed. A sound's
/// samples go to the audio thread and are never kept here.
///
/// One store per [`Audio`](crate::Audio): handles from another store
/// would name other sounds.
#[derive(Debug, Default)]
pub struct Sounds {
    pool: Pool<Entry>,
    changes: Vec<Change>,
}

impl Sounds {
    /// An empty store.
    #[must_use]
    pub fn new() -> Sounds {
        Sounds::default()
    }

    /// Adds a sound and returns its handle; it reaches the audio thread
    /// at the next sync.
    pub fn add(&mut self, data: SoundData) -> Handle<Sound> {
        let h = self.reserve();
        self.set_data(h, data);
        h
    }

    /// A handle for a sound whose samples come later
    /// ([`set_data`](Sounds::set_data)): an asset still loading. Plays of
    /// it are silent until then.
    pub fn reserve(&mut self) -> Handle<Sound> {
        self.pool
            .insert(Entry {
                settings: SoundSettings::default(),
                ready: false,
                frames: 0,
                channels: 0,
            })
            .cast()
    }

    /// Gives (or replaces: a hot reload) a sound's samples. Voices still
    /// playing the old samples stop at once. Does nothing for a removed
    /// sound.
    pub fn set_data(&mut self, sound: Handle<Sound>, data: SoundData) {
        let Some(e) = self.pool.get_mut(sound.cast()) else {
            return;
        };
        e.ready = true;
        e.frames = data.frames;
        e.channels = data.channels;
        // A replaced sound's earlier load, not yet sent, is dropped here.
        self.changes
            .retain(|c| !matches!(c, Change::Load { slot, .. } if *slot == sound.index()));
        self.changes.push(Change::Load {
            slot: sound.index(),
            generation: sound.generation(),
            data: Box::new(data),
        });
        // The settings go with every load (the audio thread's slot starts
        // fresh).
        let settings = e.settings;
        self.changes.push(Change::Settings {
            slot: sound.index(),
            generation: sound.generation(),
            settings,
        });
    }

    /// Removes a sound: voices playing it stop at once, and its samples
    /// come back from the audio thread to be freed.
    pub fn remove(&mut self, sound: Handle<Sound>) {
        if self.pool.remove(sound.cast()).is_some() {
            self.changes.retain(|c| match c {
                Change::Load { slot, .. } | Change::Settings { slot, .. } => *slot != sound.index(),
                Change::Unload { .. } => true,
            });
            self.changes.push(Change::Unload {
                slot: sound.index(),
            });
        }
    }

    /// A sound's settings (`None` once removed).
    #[must_use]
    pub fn settings(&self, sound: Handle<Sound>) -> Option<SoundSettings> {
        self.pool.get(sound.cast()).map(|e| e.settings)
    }

    /// Changes a sound's settings; voices playing it follow within a
    /// block (10 ms).
    pub fn set_settings(&mut self, sound: Handle<Sound>, settings: SoundSettings) {
        if let Some(e) = self.pool.get_mut(sound.cast()) {
            e.settings = settings;
            self.changes.push(Change::Settings {
                slot: sound.index(),
                generation: sound.generation(),
                settings,
            });
        }
    }

    /// Whether the sound's samples have been given.
    #[must_use]
    pub fn is_ready(&self, sound: Handle<Sound>) -> bool {
        self.pool.get(sound.cast()).is_some_and(|e| e.ready)
    }

    /// A sound's length in seconds (0 until its samples are given).
    #[must_use]
    pub fn seconds(&self, sound: Handle<Sound>) -> f32 {
        #[allow(clippy::cast_precision_loss, reason = "a duration")]
        self.pool
            .get(sound.cast())
            .map_or(0.0, |e| e.frames as f32 / MIX_RATE as f32)
    }

    /// Whether the store holds `sound`.
    #[must_use]
    pub fn contains(&self, sound: Handle<Sound>) -> bool {
        self.pool.contains(sound.cast())
    }

    /// How many sounds it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pool.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pool.is_empty()
    }

    /// Changes not yet sent.
    pub(crate) fn changes_mut(&mut self) -> &mut Vec<Change> {
        &mut self.changes
    }
}
