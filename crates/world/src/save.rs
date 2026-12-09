//! Save games (D113): a file that must still load after the game changes,
//! so it is made of **numbered fields**, protobuf's rule. A field number
//! is never reused; a reader skips the numbers it doesn't know and leaves
//! the ones a file lacks at their defaults. So a newer build reads an
//! older save, and an older build reads a newer one, losing only what it
//! doesn't know.
//!
//! A save is what the game chooses to keep (the player, the unlocks, the
//! run), not a dump of every store: that is a [snapshot], which only the
//! same running build reads back. Things that refer to each other are
//! saved with numbers given out while saving, never with handles or
//! slots.
//!
//! [snapshot]: https://docs.rs/kiln-runtime "kiln_runtime::Snapshot"
//!
//! ```
//! use kiln_core::name;
//! use kiln_world::save::{SaveFile, SaveWriter};
//!
//! // Field numbers: never change or reuse one.
//! const SCORE: u32 = 1;
//! const NAME: u32 = 2;
//! const SHIP: u32 = 3; // a message: one per ship
//! const SHIP_X: u32 = 1;
//! const SHIP_HP: u32 = 2;
//!
//! let mut w = SaveWriter::new(name!("my game"), 1);
//! w.u64(SCORE, 1200).str(NAME, "Ada");
//! for (x, hp) in [(1.5f32, 3u32), (-2.0, 1)] {
//!     w.begin(SHIP).f32(SHIP_X, x).u32(SHIP_HP, hp).end();
//! }
//! let bytes = w.finish();
//! // kiln_world::save::write_file(path, &bytes)?;
//!
//! let file = SaveFile::read(&bytes, name!("my game")).unwrap();
//! let (mut score, mut ships) = (0, Vec::new());
//! for field in file.fields() {
//!     let field = field.unwrap();
//!     match field.number {
//!         SCORE => score = field.u64().unwrap_or(0),
//!         SHIP => {
//!             let (mut x, mut hp) = (0.0, 1); // the defaults
//!             for f in field.message().into_iter().flatten().flatten() {
//!                 match f.number {
//!                     SHIP_X => x = f.f32().unwrap_or(x),
//!                     SHIP_HP => hp = f.u32().unwrap_or(hp),
//!                     _ => {} // a newer build's field: skipped
//!                 }
//!             }
//!             ships.push((x, hp));
//!         }
//!         _ => {}
//!     }
//! }
//! assert_eq!((score, ships.len()), (1200, 2));
//! ```
//!
//! **Changing the game:** add fields with new numbers; stop writing a
//! field and leave its number unused for ever; when a meaning changes,
//! bump the version given to [`SaveWriter::new`] and convert in the
//! loading code (`if file.version() < 3 { ... }`), oldest first.
//!
//! ## The file
//! `KILNSAVE`, the layout version ([`LAYOUT_VERSION`]), the game's name
//! ([`Name`]), the game's own save version, the fields, and an XXH3-64
//! checksum of everything before it. Little-endian. A field is a varint
//! key (`number << 3 | wire type`, as protobuf) then its value: a varint
//! (integers, `bool`), 4 bytes (`f32`), 8 bytes (`f64`), or a varint
//! length and that many bytes (text, bytes, lists of `f32`, messages).

use kiln_core::Name;
use kiln_math::{Quat, Vec3};
use std::fmt;
use std::io;
use std::path::Path;
use xxhash_rust::xxh3::xxh3_64;

/// A save's first eight bytes.
pub const MAGIC: [u8; 8] = *b"KILNSAVE";

/// The layout of the file around the fields. A file with another is
/// refused (the fields inside follow the game's own version).
pub const LAYOUT_VERSION: u32 = 1;

const HEADER: usize = 8 + 4 + 8 + 4;
const VARINT: u8 = 0;
const FIXED64: u8 = 1;
const BYTES: u8 = 2;
const FIXED32: u8 = 5;
/// The largest field number (protobuf's).
const MAX_FIELD: u32 = (1 << 29) - 1;

/// Writes a save game: fields in any order, messages nested with
/// [`begin`](SaveWriter::begin) / [`end`](SaveWriter::end). Each call
/// returns the writer, so calls chain.
#[derive(Debug)]
pub struct SaveWriter {
    buf: Vec<u8>,
    /// Where each open message's length goes.
    open: Vec<usize>,
}

impl SaveWriter {
    /// A save for `game` (its name: a file of another game is refused),
    /// written by version `version` of the game's own save code.
    #[must_use]
    pub fn new(game: Name, version: u32) -> SaveWriter {
        let mut buf = Vec::with_capacity(4096);
        buf.extend_from_slice(&MAGIC);
        buf.extend_from_slice(&LAYOUT_VERSION.to_le_bytes());
        buf.extend_from_slice(&game.to_bits().to_le_bytes());
        buf.extend_from_slice(&version.to_le_bytes());
        SaveWriter {
            buf,
            open: Vec::new(),
        }
    }

    fn key(&mut self, field: u32, wire: u8) {
        assert!(
            (1..=MAX_FIELD).contains(&field),
            "field numbers are 1 to {MAX_FIELD}"
        );
        varint(&mut self.buf, u64::from(field) << 3 | u64::from(wire));
    }

    /// An unsigned integer (small ones take one byte).
    pub fn u64(&mut self, field: u32, v: u64) -> &mut SaveWriter {
        self.key(field, VARINT);
        varint(&mut self.buf, v);
        self
    }

    /// A signed integer (small negative ones are small too: zigzag).
    pub fn i64(&mut self, field: u32, v: i64) -> &mut SaveWriter {
        self.u64(field, ((v << 1) ^ (v >> 63)) as u64)
    }

    /// An unsigned integer.
    pub fn u32(&mut self, field: u32, v: u32) -> &mut SaveWriter {
        self.u64(field, u64::from(v))
    }

    /// A signed integer.
    pub fn i32(&mut self, field: u32, v: i32) -> &mut SaveWriter {
        self.i64(field, i64::from(v))
    }

    /// A yes or no.
    pub fn bool(&mut self, field: u32, v: bool) -> &mut SaveWriter {
        self.u64(field, u64::from(v))
    }

    /// A float, its exact bits.
    pub fn f32(&mut self, field: u32, v: f32) -> &mut SaveWriter {
        self.key(field, FIXED32);
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        self
    }

    /// A double, its exact bits.
    pub fn f64(&mut self, field: u32, v: f64) -> &mut SaveWriter {
        self.key(field, FIXED64);
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        self
    }

    /// Bytes.
    pub fn bytes(&mut self, field: u32, v: &[u8]) -> &mut SaveWriter {
        self.key(field, BYTES);
        varint(&mut self.buf, v.len() as u64);
        self.buf.extend_from_slice(v);
        self
    }

    /// Text.
    pub fn str(&mut self, field: u32, v: &str) -> &mut SaveWriter {
        self.bytes(field, v.as_bytes())
    }

    /// A list of floats, packed.
    pub fn f32s(&mut self, field: u32, v: &[f32]) -> &mut SaveWriter {
        self.key(field, BYTES);
        varint(&mut self.buf, 4 * v.len() as u64);
        for f in v {
            self.buf.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        self
    }

    /// A vector: three packed floats.
    pub fn vec3(&mut self, field: u32, v: Vec3) -> &mut SaveWriter {
        self.f32s(field, &[v.x, v.y, v.z])
    }

    /// A rotation: four packed floats.
    pub fn quat(&mut self, field: u32, q: Quat) -> &mut SaveWriter {
        self.f32s(field, &[q.x, q.y, q.z, q.w])
    }

    /// A name, as its 64-bit hash.
    pub fn name(&mut self, field: u32, n: Name) -> &mut SaveWriter {
        self.key(field, FIXED64);
        self.buf.extend_from_slice(&n.to_bits().to_le_bytes());
        self
    }

    /// Opens a message: the fields written until [`end`](SaveWriter::end)
    /// are its own, with their own numbers. Repeat a message field for a
    /// list of things.
    pub fn begin(&mut self, field: u32) -> &mut SaveWriter {
        self.key(field, BYTES);
        self.open.push(self.buf.len());
        // A 5-byte varint, filled in by `end`: still a valid varint.
        self.buf.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x00]);
        self
    }

    /// Closes the message [`begin`](SaveWriter::begin) opened.
    ///
    /// # Panics
    /// If none is open, or the message is over 4 GB.
    pub fn end(&mut self) -> &mut SaveWriter {
        let at = self.open.pop().expect("end() without begin()");
        let len = self.buf.len() - at - 5;
        let len = u32::try_from(len).expect("a message under 4 GB");
        for i in 0..5 {
            let bits = ((len >> (7 * i)) & 0x7f) as u8;
            self.buf[at + i] = if i < 4 { bits | 0x80 } else { bits };
        }
        self
    }

    /// The finished file: add the checksum.
    ///
    /// # Panics
    /// If a message is still open.
    #[must_use]
    pub fn finish(mut self) -> Vec<u8> {
        assert!(self.open.is_empty(), "a message wasn't ended");
        let sum = xxh3_64(&self.buf);
        self.buf.extend_from_slice(&sum.to_le_bytes());
        self.buf
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Why a save couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// It doesn't start with [`MAGIC`].
    NotASave,
    /// Cut off or changed: the checksum doesn't match.
    Damaged,
    /// Written with another [`LAYOUT_VERSION`].
    UnknownLayout(u32),
    /// Another game's save.
    OtherGame,
    /// A field doesn't make sense (a bad length or wire type).
    Malformed,
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::NotASave => write!(f, "not a kiln save game"),
            SaveError::Damaged => write!(f, "the save is damaged (its checksum differs)"),
            SaveError::UnknownLayout(v) => write!(f, "an unknown save layout ({v})"),
            SaveError::OtherGame => write!(f, "another game's save"),
            SaveError::Malformed => write!(f, "a field in the save doesn't make sense"),
        }
    }
}

impl std::error::Error for SaveError {}

/// A save game read from bytes, checked: [`fields`](SaveFile::fields)
/// walks it.
#[derive(Clone, Copy, Debug)]
pub struct SaveFile<'a> {
    version: u32,
    body: &'a [u8],
}

impl<'a> SaveFile<'a> {
    /// Checks `bytes` (magic, layout, checksum) and that it is `game`'s.
    ///
    /// # Errors
    /// The [`SaveError`] that says what is wrong.
    pub fn read(bytes: &'a [u8], game: Name) -> Result<SaveFile<'a>, SaveError> {
        if bytes.get(..8) != Some(&MAGIC[..]) {
            return Err(SaveError::NotASave);
        }
        let Some((body, sum)) = bytes.split_last_chunk::<8>() else {
            return Err(SaveError::Damaged);
        };
        if body.len() < HEADER || xxh3_64(body) != u64::from_le_bytes(*sum) {
            return Err(SaveError::Damaged);
        }
        let u32_at = |i: usize| u32::from_le_bytes(body[i..i + 4].try_into().expect("4 bytes"));
        let layout = u32_at(8);
        if layout != LAYOUT_VERSION {
            return Err(SaveError::UnknownLayout(layout));
        }
        let id = u64::from_le_bytes(body[12..20].try_into().expect("8 bytes"));
        if id != game.to_bits() {
            return Err(SaveError::OtherGame);
        }
        Ok(SaveFile {
            version: u32_at(20),
            body: &body[HEADER..],
        })
    }

    /// The game's save version that wrote it.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The top-level fields, in the order written.
    #[must_use]
    pub fn fields(&self) -> Fields<'a> {
        Fields(self.body)
    }
}

/// The fields of a save or of a message, in the order written. Yields an
/// error (then stops) where the bytes don't make sense.
#[derive(Clone, Copy, Debug)]
pub struct Fields<'a>(&'a [u8]);

impl<'a> Iterator for Fields<'a> {
    type Item = Result<Field<'a>, SaveError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let r = self.field();
        if r.is_err() {
            self.0 = &[];
        }
        Some(r)
    }
}

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Result<u64, SaveError> {
        let mut v = 0u64;
        for i in 0..10 {
            let (&b, rest) = self.0.split_first().ok_or(SaveError::Malformed)?;
            self.0 = rest;
            v |= u64::from(b & 0x7f) << (7 * i);
            if b < 0x80 {
                return Ok(v);
            }
        }
        Err(SaveError::Malformed)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], SaveError> {
        if self.0.len() < n {
            return Err(SaveError::Malformed);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn field(&mut self) -> Result<Field<'a>, SaveError> {
        let key = self.varint()?;
        let number = u32::try_from(key >> 3).map_err(|_| SaveError::Malformed)?;
        if number == 0 || number > MAX_FIELD {
            return Err(SaveError::Malformed);
        }
        let value = match (key & 7) as u8 {
            VARINT => Value::Varint(self.varint()?),
            FIXED64 => Value::Fixed64(u64::from_le_bytes(
                self.take(8)?.try_into().expect("8 bytes"),
            )),
            BYTES => {
                let n = usize::try_from(self.varint()?).map_err(|_| SaveError::Malformed)?;
                Value::Bytes(self.take(n)?)
            }
            FIXED32 => Value::Fixed32(u32::from_le_bytes(
                self.take(4)?.try_into().expect("4 bytes"),
            )),
            _ => return Err(SaveError::Malformed),
        };
        Ok(Field { number, value })
    }
}

/// A field's value as stored: which kind the writer used.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// One field: its number and value. Each reader returns `None` if the
/// value was written as another kind (the game then keeps its default).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Field<'a> {
    /// The field's number.
    pub number: u32,
    value: Value<'a>,
}

impl<'a> Field<'a> {
    /// An unsigned integer.
    #[must_use]
    pub fn u64(&self) -> Option<u64> {
        match self.value {
            Value::Varint(v) => Some(v),
            _ => None,
        }
    }

    /// A signed integer.
    #[must_use]
    pub fn i64(&self) -> Option<i64> {
        self.u64().map(|v| (v >> 1) as i64 ^ -((v & 1) as i64))
    }

    /// An unsigned integer that fits 32 bits.
    #[must_use]
    pub fn u32(&self) -> Option<u32> {
        self.u64().and_then(|v| u32::try_from(v).ok())
    }

    /// A signed integer that fits 32 bits.
    #[must_use]
    pub fn i32(&self) -> Option<i32> {
        self.i64().and_then(|v| i32::try_from(v).ok())
    }

    /// A yes or no.
    #[must_use]
    pub fn bool(&self) -> Option<bool> {
        self.u64().map(|v| v != 0)
    }

    /// A float.
    #[must_use]
    pub fn f32(&self) -> Option<f32> {
        match self.value {
            Value::Fixed32(v) => Some(f32::from_bits(v)),
            _ => None,
        }
    }

    /// A double.
    #[must_use]
    pub fn f64(&self) -> Option<f64> {
        match self.value {
            Value::Fixed64(v) => Some(f64::from_bits(v)),
            _ => None,
        }
    }

    /// A name.
    #[must_use]
    pub fn name(&self) -> Option<Name> {
        match self.value {
            Value::Fixed64(v) => Some(Name::from_bits(v)),
            _ => None,
        }
    }

    /// Bytes (also what text, lists and messages are made of).
    #[must_use]
    pub fn bytes(&self) -> Option<&'a [u8]> {
        match self.value {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// Text, if it is UTF-8.
    #[must_use]
    pub fn str(&self) -> Option<&'a str> {
        self.bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    /// A packed list of floats.
    #[must_use]
    pub fn f32s(&self) -> Option<impl ExactSizeIterator<Item = f32> + 'a> {
        let b = self.bytes()?;
        let (words, rest) = b.as_chunks::<4>();
        rest.is_empty()
            .then(|| words.iter().map(|w| f32::from_bits(u32::from_le_bytes(*w))))
    }

    /// A vector.
    #[must_use]
    pub fn vec3(&self) -> Option<Vec3> {
        let mut f = self.f32s().filter(|f| f.len() == 3)?;
        Some(Vec3::new(f.next()?, f.next()?, f.next()?))
    }

    /// A rotation.
    #[must_use]
    pub fn quat(&self) -> Option<Quat> {
        let mut f = self.f32s().filter(|f| f.len() == 4)?;
        Some(Quat {
            x: f.next()?,
            y: f.next()?,
            z: f.next()?,
            w: f.next()?,
        })
    }

    /// A message's own fields.
    #[must_use]
    pub fn message(&self) -> Option<Fields<'a>> {
        self.bytes().map(Fields)
    }
}

/// Writes `bytes` to `path` so a crash never leaves half a file: into
/// `<path>.tmp` first, flushed to disk, then renamed over `path` (D105).
///
/// # Errors
/// What the file system says.
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::name;

    #[test]
    fn every_kind_round_trips() {
        let mut w = SaveWriter::new(name!("g"), 7);
        w.u64(1, u64::MAX)
            .i64(2, i64::MIN)
            .i32(3, -1)
            .u32(4, 300)
            .bool(5, true)
            .f32(6, -0.0)
            .f64(7, f64::NAN)
            .str(8, "héllo")
            .bytes(9, &[])
            .f32s(10, &[1.0, f32::INFINITY])
            .vec3(11, Vec3::new(1.0, 2.0, 3.0))
            .quat(12, Quat::from_rotation_y(0.5))
            .name(13, name!("models/ship.gltf"));
        w.begin(MAX_FIELD).begin(1).u32(1, 5).end().end();
        let bytes = w.finish();
        let file = SaveFile::read(&bytes, name!("g")).unwrap();
        assert_eq!(file.version(), 7);
        let f: Vec<Field<'_>> = file.fields().map(Result::unwrap).collect();
        assert_eq!(f.len(), 14);
        assert_eq!(f[0].u64(), Some(u64::MAX));
        assert_eq!(f[1].i64(), Some(i64::MIN));
        assert_eq!(f[2].i32(), Some(-1));
        assert_eq!(f[3].u32(), Some(300));
        assert_eq!(f[4].bool(), Some(true));
        assert_eq!(f[5].f32().unwrap().to_bits(), (-0.0f32).to_bits());
        assert!(f[6].f64().unwrap().is_nan());
        assert_eq!(f[7].str(), Some("héllo"));
        assert_eq!(f[8].bytes(), Some(&[][..]));
        assert!(f[9].f32s().unwrap().eq([1.0, f32::INFINITY]));
        assert_eq!(f[10].vec3(), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(f[11].quat(), Some(Quat::from_rotation_y(0.5)));
        assert_eq!(f[12].name(), Some(name!("models/ship.gltf")));
        let outer = f[13];
        assert_eq!(outer.number, MAX_FIELD);
        let inner = outer.message().unwrap().next().unwrap().unwrap();
        let x = inner.message().unwrap().next().unwrap().unwrap();
        assert_eq!((x.number, x.u32()), (1, Some(5)));
        // Read as the wrong kind: None, never a wrong value.
        assert_eq!(f[5].u64(), None);
        assert_eq!(f[0].f32(), None);
        assert_eq!(f[0].u32(), None, "too big for 32 bits");
        assert_eq!(f[9].vec3(), None, "two floats, not three");
    }

    #[test]
    fn wrong_files_are_refused() {
        let mut w = SaveWriter::new(name!("g"), 1);
        w.u32(1, 1);
        let bytes = w.finish();
        assert_eq!(
            SaveFile::read(&bytes, name!("other")).unwrap_err(),
            SaveError::OtherGame
        );
        assert_eq!(
            SaveFile::read(b"KILNRPLY", name!("g")).unwrap_err(),
            SaveError::NotASave
        );
        for cut in [8, 20, bytes.len() - 1] {
            assert_eq!(
                SaveFile::read(&bytes[..cut], name!("g")).unwrap_err(),
                SaveError::Damaged
            );
        }
        let mut b = bytes.clone();
        b[HEADER] ^= 1;
        assert_eq!(
            SaveFile::read(&b, name!("g")).unwrap_err(),
            SaveError::Damaged
        );
    }

    #[test]
    fn write_file_replaces_whole() {
        let dir = std::env::temp_dir().join(format!("kiln-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("slot1.save");
        write_file(&path, b"first").unwrap();
        write_file(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        assert!(!dir.join("slot1.save.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
