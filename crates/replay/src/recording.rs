//! [`Recording`]: every tick's input and state hash since tick 0, and the
//! replay file (D57, D60).

use crate::record::{MAX_TICK_BYTES, TickInput, decode, encode};
use kiln_alloc::Scope;
use kiln_input::ActionMap;
use std::fmt;
use xxhash_rust::xxh3::xxh3_64;

/// The file's first eight bytes.
pub const MAGIC: [u8; 8] = *b"KILNRPLY";

/// The file layout this version of kiln writes and reads (D60). A file
/// with another is refused.
pub const LAYOUT_VERSION: u32 = 1;

/// Room reserved at the start: about 20 minutes of mouse-look (D57).
const START_INPUT_BYTES: usize = 1 << 20;
const START_TICKS: usize = 1 << 16;

/// What a recording was made by, and how to start a replay of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The game's name.
    pub game: String,
    /// The game's build (the runtime's `Config::build_id`): its version,
    /// ideally with its commit. A replay of another build plays with a
    /// warning (D60).
    pub build_id: String,
    /// The kiln version that recorded it.
    pub kiln_version: String,
    /// Simulation ticks per second.
    pub ticks_per_second: u32,
    /// The seed `Game::reset` got before tick 0.
    pub seed: u64,
    /// The action bindings the ticks evaluated (D58).
    pub actions: ActionMap,
}

/// Why a replay file couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    /// It doesn't start with `KILNRPLY`.
    NotAReplay,
    /// It was written in a layout this kiln doesn't know (D60).
    UnknownLayout(u32),
    /// Its checksum doesn't match: cut off or damaged.
    Damaged,
    /// The checksum matches but the contents don't make sense (a bug in
    /// whatever wrote it).
    Malformed(&'static str),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplayError::NotAReplay => write!(f, "not a kiln replay file"),
            ReplayError::UnknownLayout(v) => write!(
                f,
                "replay file layout {v} is unknown to this kiln (it reads layout {LAYOUT_VERSION})"
            ),
            ReplayError::Damaged => write!(f, "the replay file is cut off or damaged"),
            ReplayError::Malformed(what) => write!(f, "the replay file is malformed: {what}"),
        }
    }
}

impl std::error::Error for ReplayError {}

/// Every tick's input and state hash since tick 0: the whole game, given
/// its [`Header`] (D57).
///
/// The runtime keeps one always: [`push`](Recording::push) once a tick
/// costs a few nanoseconds and 1–13 bytes, plus 8 for the hash (D57, D58).
/// Its buffers start with room for about 20 minutes and double when full,
/// in the developer tools' allocation scope (`Scope::Dev`), so kiln's own
/// per-frame count stays 0.
///
/// [`write`](Recording::write) and [`read`](Recording::read) turn it into
/// a replay file and back; a [`ReplayCursor`] reads its ticks back in
/// order.
#[derive(Clone, Debug)]
pub struct Recording {
    /// What made it, and how to start it again.
    pub header: Header,
    inputs: Vec<u8>,
    hashes: Vec<u64>,
    last: TickInput,
}

impl Recording {
    /// An empty recording, its buffers reserved.
    #[must_use]
    pub fn new(header: Header) -> Recording {
        Recording {
            header,
            inputs: Vec::with_capacity(START_INPUT_BYTES),
            hashes: Vec::with_capacity(START_TICKS),
            last: TickInput::default(),
        }
    }

    /// Empties it to record from tick 0 again with `seed`, keeping its
    /// buffers.
    pub fn restart(&mut self, seed: u64) {
        self.header.seed = seed;
        self.inputs.clear();
        self.hashes.clear();
        self.last = TickInput::default();
    }

    /// Records one tick: the input it saw and the hash of the state it
    /// left. Grows the buffers (in `Scope::Dev`) when they are full.
    pub fn push(&mut self, tick: &TickInput, hash: u64) {
        if self.inputs.capacity() - self.inputs.len() < MAX_TICK_BYTES
            || self.hashes.len() == self.hashes.capacity()
        {
            let _dev = kiln_alloc::enter(Scope::Dev);
            self.inputs
                .reserve(self.inputs.capacity().max(START_INPUT_BYTES));
            self.hashes.reserve(self.hashes.capacity().max(START_TICKS));
        }
        encode(&mut self.inputs, &self.last, tick);
        self.last = *tick;
        self.hashes.push(hash);
    }

    /// Ticks recorded.
    #[must_use]
    pub fn ticks(&self) -> u64 {
        self.hashes.len() as u64
    }

    /// Every tick's state hash, from tick 0.
    #[must_use]
    pub fn hashes(&self) -> &[u64] {
        &self.hashes
    }

    /// Bytes the recorded input takes (without the hashes).
    #[must_use]
    pub fn input_bytes(&self) -> usize {
        self.inputs.len()
    }

    /// Writes the replay file into `out` (D60): the magic, the layout
    /// version, the header, the inputs, the hashes, and an XXH3-64
    /// checksum of everything before it. Little-endian throughout.
    pub fn write(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&LAYOUT_VERSION.to_le_bytes());
        let mut header = Vec::new();
        let h = &self.header;
        for s in [&h.game, &h.build_id, &h.kiln_version] {
            let n = u16::try_from(s.len()).unwrap_or(u16::MAX);
            header.extend_from_slice(&n.to_le_bytes());
            header.extend_from_slice(&s.as_bytes()[..usize::from(n)]);
        }
        header.extend_from_slice(&h.ticks_per_second.to_le_bytes());
        header.extend_from_slice(&h.seed.to_le_bytes());
        header.extend_from_slice(&self.ticks().to_le_bytes());
        h.actions.write_to(&mut header);
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(&(self.inputs.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.inputs);
        out.reserve(8 * self.hashes.len() + 8);
        for h in &self.hashes {
            out.extend_from_slice(&h.to_le_bytes());
        }
        let sum = xxh3_64(&out[start..]);
        out.extend_from_slice(&sum.to_le_bytes());
    }

    /// Reads a replay file written by [`write`](Recording::write).
    ///
    /// # Errors
    /// If it isn't a replay, has an unknown layout, is cut off or damaged
    /// (its checksum), or doesn't make sense.
    pub fn read(bytes: &[u8]) -> Result<Recording, ReplayError> {
        let mut r = Reader(bytes);
        if r.take(8).ok() != Some(&MAGIC[..]) {
            return Err(ReplayError::NotAReplay);
        }
        let layout = r.u32().map_err(|_| ReplayError::Damaged)?;
        if layout != LAYOUT_VERSION {
            return Err(ReplayError::UnknownLayout(layout));
        }
        let (body, sum) = bytes.split_last_chunk::<8>().ok_or(ReplayError::Damaged)?;
        if body.len() < 12 || xxh3_64(body) != u64::from_le_bytes(*sum) {
            return Err(ReplayError::Damaged);
        }
        let mut r = Reader(&body[12..]);
        let header_len = r.u32()? as usize;
        let mut h = Reader(r.take(header_len)?);
        let mut text = || -> Result<String, ReplayError> {
            let n = usize::from(u16::from_le_bytes(h.array()?));
            String::from_utf8(h.take(n)?.to_vec()).map_err(|_| ReplayError::Malformed("text"))
        };
        let (game, build_id, kiln_version) = (text()?, text()?, text()?);
        let ticks_per_second = h.u32()?;
        let seed = h.u64()?;
        let ticks = h.u64()?;
        let actions = ActionMap::read_from(&mut h.0).ok_or(ReplayError::Malformed("action map"))?;
        // Anything after is a newer kiln's header field: skipped (D60).
        let input_len = usize::try_from(r.u64()?).map_err(|_| ReplayError::Malformed("size"))?;
        let inputs = r.take(input_len)?.to_vec();
        let count = usize::try_from(ticks).map_err(|_| ReplayError::Malformed("size"))?;
        if r.0.len() != count.checked_mul(8).ok_or(ReplayError::Malformed("size"))? {
            return Err(ReplayError::Malformed("hash count"));
        }
        let hashes =
            r.0.as_chunks::<8>()
                .0
                .iter()
                .map(|c| u64::from_le_bytes(*c))
                .collect();
        let rec = Recording {
            header: Header {
                game,
                build_id,
                kiln_version,
                ticks_per_second,
                seed,
                actions,
            },
            inputs,
            hashes,
            last: TickInput::default(),
        };
        // Every tick must decode, and use up the inputs exactly.
        let mut cursor = ReplayCursor::new();
        let mut last = TickInput::default();
        while let Some(t) = cursor.next(&rec) {
            last = t;
        }
        if cursor.tick != rec.ticks() || cursor.pos != rec.inputs.len() {
            return Err(ReplayError::Malformed("tick records"));
        }
        Ok(Recording { last, ..rec })
    }
}

/// Reads fields from the front of a slice; a short read is malformed (the
/// checksum already passed, so the writer got it wrong).
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ReplayError> {
        let (head, rest) = self
            .0
            .split_at_checked(n)
            .ok_or(ReplayError::Malformed("cut short"))?;
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], ReplayError> {
        let (head, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(ReplayError::Malformed("cut short"))?;
        self.0 = rest;
        Ok(*head)
    }
    fn u32(&mut self) -> Result<u32, ReplayError> {
        self.array().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Result<u64, ReplayError> {
        self.array().map(u64::from_le_bytes)
    }
}

/// Where a replay has got to in a [`Recording`]: reads its ticks back in
/// order, without borrowing it between ticks.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplayCursor {
    pos: usize,
    tick: u64,
    prev: TickInput,
}

impl ReplayCursor {
    /// A cursor at tick 0.
    #[must_use]
    pub fn new() -> ReplayCursor {
        ReplayCursor::default()
    }

    /// The next tick to be read, from 0.
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Reads the next tick's input from `rec`; `None` after the last.
    pub fn next(&mut self, rec: &Recording) -> Option<TickInput> {
        if self.tick >= rec.ticks() {
            return None;
        }
        let (t, used) = decode(rec.inputs.get(self.pos..)?, &self.prev)?;
        self.pos += used;
        self.tick += 1;
        self.prev = t;
        Some(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::TickWindow;
    use kiln_input::{Action, Key};
    use kiln_math::{Rng, Vec2};

    fn header() -> Header {
        let mut actions = ActionMap::new();
        actions
            .bind(Action(3), Key::Space)
            .bind_axis(kiln_input::Axis(1), Key::A, Key::D);
        Header {
            game: "test".into(),
            build_id: "1.2.3+abc".into(),
            kiln_version: "0.1.0".into(),
            ticks_per_second: 60,
            seed: 0xDEAD_BEEF,
            actions,
        }
    }

    fn sample(ticks: usize) -> (Recording, Vec<TickInput>) {
        let mut rng = Rng::new(9);
        let mut rec = Recording::new(header());
        let mut s = kiln_input::InputState::default();
        let window = TickWindow {
            size: (1280, 720),
            scale_factor: 1.0,
            focused: true,
            ..TickWindow::default()
        };
        let mut all = Vec::new();
        for i in 0..ticks {
            s.end_tick();
            if rng.chance(0.1) {
                s.key_event(Key::W, rng.chance(0.5));
            }
            s.add_motion(Vec2::new(rng.range_f32(-3.0, 3.0), 0.0));
            let t = TickInput { input: s, window };
            rec.push(&t, i as u64 * 31);
            all.push(t);
        }
        (rec, all)
    }

    #[test]
    fn a_file_round_trips() {
        let (rec, ticks) = sample(500);
        let mut bytes = Vec::new();
        rec.write(&mut bytes);
        let back = Recording::read(&bytes).expect("reads");
        assert_eq!(back.header, rec.header);
        assert_eq!(back.hashes(), rec.hashes());
        let mut c = ReplayCursor::new();
        for t in &ticks {
            assert_eq!(c.next(&back).as_ref(), Some(t));
        }
        assert_eq!(c.next(&back), None);
        // Recording carries on from the read file as from the original.
        let (mut a, mut b) = (rec.clone(), back);
        a.push(&ticks[0], 1);
        b.push(&ticks[0], 1);
        assert_eq!(a.inputs, b.inputs);
    }

    #[test]
    fn damage_is_refused_never_a_panic() {
        let (rec, _) = sample(100);
        let mut bytes = Vec::new();
        rec.write(&mut bytes);
        assert_eq!(
            Recording::read(b"hello").unwrap_err(),
            ReplayError::NotAReplay
        );
        for n in [0, 8, 12, 20, bytes.len() / 2, bytes.len() - 1] {
            assert!(Recording::read(&bytes[..n]).is_err(), "cut at {n}");
        }
        for i in (12..bytes.len()).step_by(7) {
            let mut b = bytes.clone();
            b[i] ^= 0x10;
            assert_eq!(
                Recording::read(&b).unwrap_err(),
                ReplayError::Damaged,
                "byte {i}"
            );
        }
        let mut b = bytes.clone();
        b[8] = 2;
        assert_eq!(
            Recording::read(&b).unwrap_err(),
            ReplayError::UnknownLayout(2)
        );
    }

    #[test]
    fn restart_empties_but_keeps_room() {
        let (mut rec, _) = sample(50);
        let room = rec.inputs.capacity();
        rec.restart(5);
        assert_eq!((rec.ticks(), rec.input_bytes(), rec.header.seed), (0, 0, 5));
        assert_eq!(rec.inputs.capacity(), room);
        assert_eq!(rec.last, TickInput::default());
    }

    /// Past the first reservation the buffers double (in `Scope::Dev`;
    /// the sandbox's zero-alloc test checks kiln's count in real frames).
    #[test]
    fn full_buffers_double() {
        let mut rec = Recording::new(header());
        let t = TickInput::default();
        for i in 0..=START_TICKS {
            rec.push(&t, i as u64);
        }
        assert!(rec.hashes.capacity() >= 2 * START_TICKS);
    }
}
