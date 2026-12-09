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

/// The size of each block of recorded input: about 20 minutes of
/// mouse-look (D57). A tick's bytes never straddle two blocks.
const INPUT_BLOCK: usize = 1 << 20;
/// Hashes per block: 1 MB, about 36 minutes at 60 ticks a second.
const HASH_BLOCK: usize = 1 << 17;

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
/// It stores them in fixed 1 MB blocks (about 20 minutes of input, 36 of
/// hashes): when one is full the next is allocated, in the developer
/// tools' allocation scope (`Scope::Dev`), so kiln's own per-frame count
/// stays 0. Nothing is ever copied to grow, however long the game runs
/// (D90, P3: a doubling buffer copied 16–32 MB in one frame after hours).
/// Memory grows by about 4–5 MB an hour of play.
///
/// [`write`](Recording::write) and [`read`](Recording::read) turn it into
/// a replay file and back; a [`ReplayCursor`] reads its ticks back in
/// order.
#[derive(Clone, Debug)]
pub struct Recording {
    /// What made it, and how to start it again.
    pub header: Header,
    /// The encoded inputs, block by block; the last is being filled.
    inputs: Vec<Vec<u8>>,
    /// The hashes, [`HASH_BLOCK`] a block; the last is being filled.
    hashes: Vec<Vec<u64>>,
    /// Emptied blocks kept by [`restart`](Recording::restart) for reuse.
    spare_inputs: Vec<Vec<u8>>,
    spare_hashes: Vec<Vec<u64>>,
    ticks: u64,
    input_bytes: usize,
    last: TickInput,
}

impl Recording {
    /// An empty recording, its buffers reserved.
    #[must_use]
    pub fn new(header: Header) -> Recording {
        Recording {
            header,
            inputs: vec![Vec::with_capacity(INPUT_BLOCK)],
            hashes: vec![Vec::with_capacity(HASH_BLOCK)],
            spare_inputs: Vec::new(),
            spare_hashes: Vec::new(),
            ticks: 0,
            input_bytes: 0,
            last: TickInput::default(),
        }
    }

    /// Empties it to record from tick 0 again with `seed`, keeping its
    /// blocks for reuse.
    pub fn restart(&mut self, seed: u64) {
        self.header.seed = seed;
        restart_blocks(&mut self.inputs, &mut self.spare_inputs);
        restart_blocks(&mut self.hashes, &mut self.spare_hashes);
        self.ticks = 0;
        self.input_bytes = 0;
        self.last = TickInput::default();
    }

    /// Records one tick: the input it saw and the hash of the state it
    /// left. Starts a new block (in `Scope::Dev`) when one is full.
    pub fn push(&mut self, tick: &TickInput, hash: u64) {
        let inputs = last_block(
            &mut self.inputs,
            &mut self.spare_inputs,
            MAX_TICK_BYTES,
            INPUT_BLOCK,
        );
        let before = inputs.len();
        encode(inputs, &self.last, tick);
        self.input_bytes += inputs.len() - before;
        last_block(&mut self.hashes, &mut self.spare_hashes, 1, HASH_BLOCK).push(hash);
        self.last = *tick;
        self.ticks += 1;
    }

    /// Ticks recorded.
    #[must_use]
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Tick `tick`'s state hash; `None` past the last tick recorded.
    #[must_use]
    pub fn hash(&self, tick: u64) -> Option<u64> {
        let t = usize::try_from(tick).ok()?;
        self.hashes
            .get(t / HASH_BLOCK)?
            .get(t % HASH_BLOCK)
            .copied()
    }

    /// Every tick's state hash, from tick 0.
    pub fn hashes(&self) -> impl Iterator<Item = u64> + '_ {
        self.hashes.iter().flatten().copied()
    }

    /// Bytes the recorded input takes (without the hashes).
    #[must_use]
    pub fn input_bytes(&self) -> usize {
        self.input_bytes
    }

    /// A cursor at the end: the next tick it would read is the next one
    /// recorded. Kept with a snapshot of the state at this tick, it says
    /// where a replay from that snapshot starts reading (D113).
    #[must_use]
    pub fn end(&self) -> ReplayCursor {
        let block = self.inputs.len().saturating_sub(1);
        ReplayCursor {
            pos: self.input_bytes,
            block,
            in_block: self.inputs.get(block).map_or(0, Vec::len),
            tick: self.ticks,
            prev: self.last,
        }
    }

    /// `cursor`, taken from a recording whose first ticks are the same as
    /// this one's (a copy of it, or the same ticks read from a file),
    /// placed in this one's blocks. `None` if this one has fewer ticks.
    #[must_use]
    pub fn cursor_at(&self, cursor: &ReplayCursor) -> Option<ReplayCursor> {
        if cursor.tick > self.ticks || cursor.pos > self.input_bytes {
            return None;
        }
        let mut left = cursor.pos;
        for (block, b) in self.inputs.iter().enumerate() {
            if left <= b.len() {
                return Some(ReplayCursor {
                    block,
                    in_block: left,
                    ..*cursor
                });
            }
            left -= b.len();
        }
        None
    }

    /// Forgets every tick from `at` on: it records on from there, as if
    /// the ticks after had never run (a rewind, D113). `at` must be a
    /// cursor into this recording ([`cursor_at`](Recording::cursor_at)).
    /// Keeps the freed blocks for reuse.
    ///
    /// # Panics
    /// If `at` is past the end.
    pub fn truncate(&mut self, at: &ReplayCursor) {
        assert!(
            at.tick <= self.ticks && at.block < self.inputs.len(),
            "truncate past the end of the recording"
        );
        while self.inputs.len() > at.block + 1 {
            let mut b = self.inputs.pop().expect("more than one");
            b.clear();
            self.spare_inputs.push(b);
        }
        self.inputs[at.block].truncate(at.in_block);
        let tick = usize::try_from(at.tick).expect("ticks fit memory");
        let keep = tick.div_ceil(HASH_BLOCK).max(1);
        while self.hashes.len() > keep {
            let mut b = self.hashes.pop().expect("more than one");
            b.clear();
            self.spare_hashes.push(b);
        }
        self.hashes[keep - 1].truncate(tick - (keep - 1) * HASH_BLOCK);
        self.ticks = at.tick;
        self.input_bytes = at.pos;
        self.last = at.prev;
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
            // Over 64 KB, cut at a character's start, or the file wouldn't
            // read back as text (D90, R21).
            let s = &s[..s.floor_char_boundary(usize::from(u16::MAX))];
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
        out.extend_from_slice(&(self.input_bytes as u64).to_le_bytes());
        for block in &self.inputs {
            out.extend_from_slice(block);
        }
        out.reserve(8 * self.hashes.len() * HASH_BLOCK + 8);
        for h in self.hashes() {
            out.extend_from_slice(&h.to_le_bytes());
        }
        let sum = xxh3_64(&out[start..]);
        out.extend_from_slice(&sum.to_le_bytes());
    }

    /// Reads a replay file written by [`write`](Recording::write).
    ///
    /// Every layout, present and future, starts with the magic and the
    /// layout number and ends with the XXH3-64 of everything before it, so
    /// the checksum is checked first: damage anywhere, the layout number
    /// included, reads as [`ReplayError::Damaged`] (D90, R22).
    ///
    /// # Errors
    /// If it isn't a replay, is cut off or damaged (its checksum), has an
    /// unknown layout, or doesn't make sense.
    pub fn read(bytes: &[u8]) -> Result<Recording, ReplayError> {
        let mut r = Reader(bytes);
        if r.take(8).ok() != Some(&MAGIC[..]) {
            return Err(ReplayError::NotAReplay);
        }
        let (body, sum) = bytes.split_last_chunk::<8>().ok_or(ReplayError::Damaged)?;
        if body.len() < 12 || xxh3_64(body) != u64::from_le_bytes(*sum) {
            return Err(ReplayError::Damaged);
        }
        let layout = r.u32().map_err(|_| ReplayError::Damaged)?;
        if layout != LAYOUT_VERSION {
            return Err(ReplayError::UnknownLayout(layout));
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
            r.0.chunks(8 * HASH_BLOCK)
                .map(|block| {
                    let mut v = Vec::with_capacity(HASH_BLOCK);
                    v.extend(
                        block
                            .as_chunks::<8>()
                            .0
                            .iter()
                            .map(|c| u64::from_le_bytes(*c)),
                    );
                    v
                })
                .collect::<Vec<_>>();
        let hashes = if hashes.is_empty() {
            vec![Vec::with_capacity(HASH_BLOCK)]
        } else {
            hashes
        };
        let rec = Recording {
            header: Header {
                game,
                build_id,
                kiln_version,
                ticks_per_second,
                seed,
                actions,
            },
            input_bytes: inputs.len(),
            inputs: vec![inputs],
            hashes,
            spare_inputs: Vec::new(),
            spare_hashes: Vec::new(),
            ticks,
            last: TickInput::default(),
        };
        // Every tick must decode, and use up the inputs exactly.
        let mut cursor = ReplayCursor::new();
        let mut last = TickInput::default();
        while let Some(t) = cursor.next(&rec) {
            last = t;
        }
        if cursor.tick != rec.ticks() || cursor.pos != rec.input_bytes {
            return Err(ReplayError::Malformed("tick records"));
        }
        Ok(Recording { last, ..rec })
    }
}

/// Empties `blocks` down to its first, moving the rest to `spare`.
fn restart_blocks<T>(blocks: &mut Vec<Vec<T>>, spare: &mut Vec<Vec<T>>) {
    while blocks.len() > 1 {
        let mut b = blocks.pop().expect("more than one");
        b.clear();
        spare.push(b);
    }
    blocks[0].clear();
}

/// The block to append to: the last one if it has room for `need` more,
/// else a new one of `size` (a spare one if there is one).
fn last_block<'a, T>(
    blocks: &'a mut Vec<Vec<T>>,
    spare: &mut Vec<Vec<T>>,
    need: usize,
    size: usize,
) -> &'a mut Vec<T> {
    let full = blocks.last().is_none_or(|b| b.capacity() - b.len() < need);
    if full {
        let _dev = kiln_alloc::enter(Scope::Dev);
        let b = spare.pop().unwrap_or_else(|| Vec::with_capacity(size));
        blocks.push(b);
    }
    blocks.last_mut().expect("just made sure")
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
    /// Bytes read, over all blocks.
    pos: usize,
    /// The block being read, and how far into it.
    block: usize,
    in_block: usize,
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
        let mut block = rec.inputs.get(self.block)?;
        while self.in_block == block.len() {
            self.block += 1;
            self.in_block = 0;
            block = rec.inputs.get(self.block)?;
        }
        let (t, used) = decode(block.get(self.in_block..)?, &self.prev)?;
        self.in_block += used;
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

    /// Reads `bytes` as a replay and, if that works, walks every tick and
    /// hash. Must not panic, whatever the bytes.
    fn read_all(bytes: &[u8]) {
        if let Ok(rec) = Recording::read(bytes) {
            let mut cursor = ReplayCursor::new();
            while cursor.next(&rec).is_some() {}
            for t in 0..rec.ticks() + 2 {
                let _ = rec.hash(t);
            }
            let _ = rec.hashes().count();
        }
    }

    /// The review's fuzzer, smaller (D90): damaged replays (the checksum
    /// recomputed, so the damage reaches the parser) and random bodies
    /// behind a good magic and layout never make reading panic.
    #[test]
    fn damaged_files_never_panic() {
        let mut rng = Rng::new(31);
        let mut file = Vec::new();
        sample(300).0.write(&mut file);
        let n = |rng: &mut Rng, k: usize| rng.below(k as u32) as usize;
        for _ in 0..if cfg!(miri) { 5 } else { 4_000 } {
            let mut f = file[..file.len() - 8].to_vec();
            for _ in 0..1 + n(&mut rng, 4) {
                match n(&mut rng, 4) {
                    0 => {
                        let i = n(&mut rng, f.len());
                        f[i] ^= 1 << n(&mut rng, 8);
                    }
                    1 => {
                        let i = n(&mut rng, f.len());
                        f[i] = rng.next_u32() as u8;
                    }
                    2 => f.truncate(12 + n(&mut rng, f.len() - 12)),
                    _ => {
                        let i = n(&mut rng, f.len());
                        f.insert(i, rng.next_u32() as u8);
                    }
                }
            }
            let sum = xxh3_64(&f);
            f.extend_from_slice(&sum.to_le_bytes());
            let damaged = f.clone();
            assert!(
                std::panic::catch_unwind(|| read_all(&damaged)).is_ok(),
                "a damaged file made reading panic"
            );
        }
        for _ in 0..if cfg!(miri) { 5 } else { 2_000 } {
            let mut f = file[..12].to_vec();
            for _ in 0..n(&mut rng, 400) {
                f.push(rng.next_u32() as u8);
            }
            let sum = xxh3_64(&f);
            f.extend_from_slice(&sum.to_le_bytes());
            assert!(
                std::panic::catch_unwind(|| read_all(&f)).is_ok(),
                "a random body made reading panic"
            );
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

    /// D113's rewind: a cursor kept at tick k, placed in a copy read
    /// from a file (one block) and back in the recording (several), cuts
    /// the recording to k; recording on gives the same bytes as a
    /// recording that only ever had those ticks. Past both block sizes.
    #[test]
    fn truncating_at_a_kept_cursor_records_on_from_there() {
        let n = if cfg!(miri) { 300 } else { 300_000 };
        let (rec, ticks) = sample(n);
        assert!(rec.inputs.len() > 1 && rec.hashes.len() > 2 || cfg!(miri));
        let mut bytes = Vec::new();
        rec.write(&mut bytes);
        let file = Recording::read(&bytes).unwrap();
        for k in [0, 1, n / 3, (n / 3) * 2 + 7, n - 1, n] {
            let (mut kept, _) = sample(k);
            let at = kept.end();
            assert_eq!(at.tick(), k as u64);
            // The same place in the file's copy: reading on gives tick k.
            let mut c = file.cursor_at(&at).unwrap();
            assert_eq!(c.next(&file).as_ref(), ticks.get(k));
            let mut cut = rec.clone();
            let at = cut.cursor_at(&at).unwrap();
            cut.truncate(&at);
            assert_eq!(cut.ticks(), k as u64);
            assert!(cut.hashes().eq(rec.hashes().take(k)));
            if let Some(t) = ticks.get(k) {
                cut.push(t, 5);
                kept.push(t, 5);
            }
            assert_eq!(cut.inputs.concat(), kept.inputs.concat(), "tick {k}");
            assert_eq!(cut.input_bytes(), kept.input_bytes());
            assert!(cut.hashes().eq(kept.hashes()));
        }
        let (longer, _) = sample(n + 1);
        assert!(rec.cursor_at(&longer.end()).is_none());
    }

    #[test]
    fn a_file_round_trips() {
        let (rec, ticks) = sample(500);
        let mut bytes = Vec::new();
        rec.write(&mut bytes);
        let back = Recording::read(&bytes).expect("reads");
        assert_eq!(back.header, rec.header);
        assert!(back.hashes().eq(rec.hashes()));
        let mut c = ReplayCursor::new();
        for t in &ticks {
            assert_eq!(c.next(&back).as_ref(), Some(t));
        }
        assert_eq!(c.next(&back), None);
        // Recording carries on from the read file as from the original.
        let (mut a, mut b) = (rec.clone(), back);
        a.push(&ticks[0], 1);
        b.push(&ticks[0], 1);
        assert_eq!(a.inputs.concat(), b.inputs.concat());
        assert_eq!(a.input_bytes(), b.input_bytes());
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
        // R22: a damaged layout number is damage; a whole file of
        // another layout (its checksum right) is an unknown layout.
        let mut b = bytes.clone();
        b[8] = 2;
        assert_eq!(Recording::read(&b).unwrap_err(), ReplayError::Damaged);
        let n = b.len() - 8;
        let sum = xxh3_64(&b[..n]);
        b[n..].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(
            Recording::read(&b).unwrap_err(),
            ReplayError::UnknownLayout(2)
        );
    }

    /// R21: a name over 64 KB is cut at a character's start, so the file
    /// still reads.
    #[test]
    fn long_names_are_cut_between_characters() {
        let (mut rec, _) = sample(10);
        // 65,535 is the cut; "é" is 2 bytes, so byte 65,535 is mid-"é".
        rec.header.game = "é".repeat(40_000);
        let mut bytes = Vec::new();
        rec.write(&mut bytes);
        let back = Recording::read(&bytes).expect("reads");
        assert_eq!(back.header.game.len(), 65_535 - 1);
        assert!(rec.header.game.starts_with(&back.header.game));
    }

    #[test]
    fn restart_empties_but_keeps_room() {
        let (mut rec, _) = sample(50);
        let room = rec.inputs[0].capacity();
        rec.restart(5);
        assert_eq!((rec.ticks(), rec.input_bytes(), rec.header.seed), (0, 0, 5));
        assert_eq!(rec.inputs[0].capacity(), room);
        assert_eq!(rec.last, TickInput::default());
        assert_eq!(rec.hash(0), None);
    }

    /// P3: past a block, the next is started and nothing is copied: the
    /// first blocks stay where they are. Ticks and hashes read back across
    /// the boundaries, and a restart reuses the blocks.
    #[test]
    fn full_blocks_start_new_ones() {
        let mut rec = Recording::new(header());
        let mut rng = Rng::new(3);
        let mut ticks = Vec::new();
        let mut s = kiln_input::InputState::default();
        let first_inputs = rec.inputs[0].as_ptr();
        let first_hashes = rec.hashes[0].as_ptr();
        // Big ticks (motion and the cursor every tick) fill input blocks
        // fast: ~2 blocks of hashes and many of input.
        for i in 0..(2 * HASH_BLOCK + 10) {
            s.end_tick();
            s.add_motion(Vec2::new(rng.range_f32(-9.0, 9.0), 1.5));
            s.cursor_moved(Vec2::new(rng.range_f32(0.0, 99.0), 2.5), false);
            let t = TickInput {
                input: s,
                window: TickWindow::default(),
            };
            rec.push(&t, i as u64 * 7);
            if i % 997 == 0 {
                ticks.push((i, t));
            }
        }
        assert_eq!(rec.hashes.len(), 3);
        assert!(rec.inputs.len() > 3, "{} input blocks", rec.inputs.len());
        assert_eq!(rec.inputs[0].as_ptr(), first_inputs, "never moved");
        assert_eq!(rec.hashes[0].as_ptr(), first_hashes, "never moved");
        assert!(rec.inputs.iter().all(|b| b.capacity() == INPUT_BLOCK));
        assert_eq!(
            rec.input_bytes(),
            rec.inputs.iter().map(Vec::len).sum::<usize>()
        );
        for i in [0, HASH_BLOCK - 1, HASH_BLOCK, 2 * HASH_BLOCK + 9] {
            assert_eq!(rec.hash(i as u64), Some(i as u64 * 7));
        }
        assert_eq!(rec.hash(2 * HASH_BLOCK as u64 + 10), None);
        let mut c = ReplayCursor::new();
        let mut want = ticks.iter().peekable();
        let mut n = 0;
        while let Some(t) = c.next(&rec) {
            if want.peek().is_some_and(|w| w.0 == n) {
                assert_eq!(want.next().expect("peeked").1, t, "tick {n}");
            }
            n += 1;
        }
        assert_eq!(n, 2 * HASH_BLOCK + 10);
        // Through a file and back.
        let mut bytes = Vec::new();
        rec.write(&mut bytes);
        let back = Recording::read(&bytes).expect("reads");
        assert!(back.hashes().eq(rec.hashes()));
        let blocks = rec.inputs.len();
        rec.restart(1);
        assert_eq!((rec.inputs.len(), rec.spare_inputs.len()), (1, blocks - 1));
    }
}
