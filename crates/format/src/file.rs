//! The file's frame: header, section table, checksum, [`BakedFile`] to
//! read one and [`Writer`] to make one.

use bytemuck::{Pod, Zeroable};
use kiln_core::Name;
use std::fmt;

/// The first 8 bytes of every baked file.
pub const MAGIC: [u8; 8] = *b"KILNBAKE";

/// The layout version. Bumped whenever any record or rule in this crate
/// changes; the loader refuses files of another version (D100).
pub const FORMAT_VERSION: u32 = 1;

/// Sections start at multiples of this many bytes: the GPU's alignment
/// for copies out of a buffer (wgpu's `COPY_BUFFER_ALIGNMENT` for
/// textures is 256 per row, and 256 covers every record's own alignment).
pub const SECTION_ALIGN: usize = 256;

/// [`FileHeader`]'s size; the section table follows it.
pub const FILE_HEADER_SIZE: usize = size_of::<FileHeader>();

/// The bytes the checksum skips: the magic and the checksum itself.
const CHECKSUM_START: usize = 16;

/// At most this many sections a file: a sanity limit for corrupt headers.
const MAX_SECTIONS: u32 = 64;

/// `n` rounded up to a multiple of `align` (a power of two).
#[must_use]
#[inline]
pub const fn align_up(n: usize, align: usize) -> usize {
    (n + align - 1) & !(align - 1)
}

/// What a baked file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u32)]
pub enum AssetKind {
    /// A texture with its mips ([`crate::texture`]).
    Texture = 1,
    /// One mesh: vertices and triangles ([`crate::mesh`]).
    Mesh = 2,
    /// A surface's look: colours, factors, textures ([`crate::material`]).
    Material = 3,
    /// A scene from one source file: meshes with materials, placed
    /// ([`crate::model`]).
    Model = 4,
    /// The game's own bytes, copied as they are (levels, tuning tables).
    /// One [`SectionKind::DATA`] section.
    Data = 5,
    /// Things to spawn: kinds, places and parameters, parents first
    /// ([`crate::scene`], D113).
    Scene = 6,
    /// A static level's collision: a tree of boxes over its triangles
    /// ([`crate::level`], D117).
    Level = 7,
    /// A sound at 48 kHz, as 16-bit PCM or QOA ([`crate::sound`], D126).
    Sound = 8,
}

impl AssetKind {
    /// The kind with this number, if there is one.
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<AssetKind> {
        match v {
            1 => Some(AssetKind::Texture),
            2 => Some(AssetKind::Mesh),
            3 => Some(AssetKind::Material),
            4 => Some(AssetKind::Model),
            5 => Some(AssetKind::Data),
            6 => Some(AssetKind::Scene),
            7 => Some(AssetKind::Level),
            8 => Some(AssetKind::Sound),
            _ => None,
        }
    }

    /// A short lower-case word for messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            AssetKind::Texture => "texture",
            AssetKind::Mesh => "mesh",
            AssetKind::Material => "material",
            AssetKind::Model => "model",
            AssetKind::Data => "data",
            AssetKind::Scene => "scene",
            AssetKind::Level => "level",
            AssetKind::Sound => "sound",
        }
    }
}

/// What a section holds. A number rather than an `enum`, so a loader
/// skips sections it doesn't know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SectionKind(pub u32);

impl SectionKind {
    /// One [`TextureInfo`](crate::texture::TextureInfo).
    pub const TEXTURE_INFO: SectionKind = SectionKind(1);
    /// [`MipInfo`](crate::texture::MipInfo) per mip level, largest first.
    pub const MIPS: SectionKind = SectionKind(2);
    /// The texels of every mip, rows padded to 256 bytes.
    pub const TEXELS: SectionKind = SectionKind(3);
    /// One [`MeshInfo`](crate::mesh::MeshInfo).
    pub const MESH_INFO: SectionKind = SectionKind(4);
    /// [`Vertex`](crate::Vertex) records.
    pub const VERTICES: SectionKind = SectionKind(5);
    /// `u32` indices, three per triangle.
    pub const INDICES: SectionKind = SectionKind(6);
    /// One [`MaterialInfo`](crate::material::MaterialInfo).
    pub const MATERIAL: SectionKind = SectionKind(7);
    /// [`ModelPart`](crate::model::ModelPart) records.
    pub const MODEL_PARTS: SectionKind = SectionKind(8);
    /// An [`AssetKind::Data`] file's bytes.
    pub const DATA: SectionKind = SectionKind(9);
    /// `u64` [`Name`]s of the assets this one needs (a model's meshes and
    /// materials; a material's textures): requested with it (D106).
    pub const DEPENDENCIES: SectionKind = SectionKind(10);
    /// [`SceneNode`](crate::scene::SceneNode) records, parents first.
    pub const SCENE_NODES: SectionKind = SectionKind(11);
    /// [`SceneParam`](crate::scene::SceneParam) records.
    pub const SCENE_PARAMS: SectionKind = SectionKind(12);
    /// [`NameText`](crate::scene::NameText) records, sorted by name: the
    /// text of every name a scene uses, for messages.
    pub const NAME_TEXT: SectionKind = SectionKind(13);
    /// The UTF-8 those records point into.
    pub const TEXT: SectionKind = SectionKind(14);
    /// [`LevelNode`](crate::level::LevelNode) records, the root first.
    pub const LEVEL_NODES: SectionKind = SectionKind(15);
    /// [`LevelTriangle`](crate::level::LevelTriangle) records, in leaf
    /// order.
    pub const LEVEL_TRIANGLES: SectionKind = SectionKind(16);
    /// One [`SoundInfo`](crate::sound::SoundInfo).
    pub const SOUND_INFO: SectionKind = SectionKind(17);
    /// A PCM sound's interleaved `i16` samples.
    pub const SOUND_PCM: SectionKind = SectionKind(18);
    /// A QOA sound's [`QoaState`](crate::qoa::QoaState)s: one per channel
    /// per frame.
    pub const QOA_STATES: SectionKind = SectionKind(19);
    /// A QOA sound's `u64` slices.
    pub const QOA_SLICES: SectionKind = SectionKind(20);
}

/// The first 64 bytes of a baked file.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct FileHeader {
    /// [`MAGIC`].
    pub magic: [u8; 8],
    /// XXH3-64 of every byte from offset 16 to the end of the file.
    pub checksum: u64,
    /// [`FORMAT_VERSION`] when written.
    pub format_version: u32,
    /// The baker's own version when written (for messages; the cache key
    /// includes it).
    pub baker_version: u32,
    /// An [`AssetKind`] number.
    pub kind: u32,
    /// How many [`SectionEntry`]s follow the header.
    pub section_count: u32,
    /// The asset's [`Name`], as bits.
    pub name: u64,
    /// The whole file's length in bytes.
    pub file_size: u64,
    /// The baker's cache key (D100): XXH3 of the source bytes, import
    /// settings, baker and format versions. The loader ignores it.
    pub key: u64,
    /// Zero.
    pub reserved: u64,
}

const _: () = assert!(size_of::<FileHeader>() == 64);

/// Where one section lies.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SectionEntry {
    /// A [`SectionKind`] number.
    pub kind: u32,
    /// How many records it holds (bytes for byte sections).
    pub count: u32,
    /// Its first byte, from the start of the file; a multiple of
    /// [`SECTION_ALIGN`].
    pub offset: u64,
    /// Its length in bytes.
    pub len: u64,
    /// Zero.
    pub reserved: u64,
}

const _: () = assert!(size_of::<SectionEntry>() == 32);

/// Why a baked file can't be used. Every check a load makes has one; none
/// of them allocates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// Shorter than its header says, or than a header.
    TooShort {
        /// Bytes needed.
        needed: u64,
        /// Bytes there.
        found: u64,
    },
    /// Doesn't start with [`MAGIC`]: not a baked file.
    NotBaked,
    /// Baked by a format version this build can't read: rebake it.
    Version {
        /// The file's version.
        found: u32,
    },
    /// The header's file size differs from the bytes read (a torn write).
    SizeMismatch {
        /// What the header says.
        header: u64,
        /// What was read.
        found: u64,
    },
    /// The checksum doesn't match: the file is damaged.
    Checksum,
    /// An asset kind this build doesn't know.
    UnknownKind(u32),
    /// Another kind of asset than the caller wanted.
    WrongKind {
        /// The file's kind.
        found: AssetKind,
        /// What was asked for.
        wanted: AssetKind,
    },
    /// More sections than any valid file has.
    TooManySections(u32),
    /// A section lies outside the file or off the 256-byte grid.
    SectionBounds {
        /// Its position in the table.
        index: u32,
    },
    /// A section the asset needs is missing.
    MissingSection(SectionKind),
    /// A section's length doesn't fit its records.
    SectionSize(SectionKind),
    /// The buffer isn't aligned for the records: read into an
    /// [`AlignedBytes`].
    Misaligned,
    /// The records disagree with each other (a mip past the texels, an
    /// index past the vertices); the text says which.
    Invalid(&'static str),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            FormatError::TooShort { needed, found } => {
                write!(f, "file too short: {found} bytes, needs {needed}")
            }
            FormatError::NotBaked => write!(f, "not a kiln baked file (bad magic)"),
            FormatError::Version { found } => write!(
                f,
                "baked with format version {found}, this build reads {FORMAT_VERSION}: rebake"
            ),
            FormatError::SizeMismatch { header, found } => write!(
                f,
                "file is {found} bytes but its header says {header} (a torn write?)"
            ),
            FormatError::Checksum => write!(f, "checksum mismatch: the file is damaged"),
            FormatError::UnknownKind(k) => write!(f, "unknown asset kind {k}"),
            FormatError::WrongKind { found, wanted } => {
                write!(f, "is a {}, wanted a {}", found.label(), wanted.label())
            }
            FormatError::TooManySections(n) => write!(f, "{n} sections (corrupt header)"),
            FormatError::SectionBounds { index } => {
                write!(f, "section {index} lies outside the file")
            }
            FormatError::MissingSection(k) => write!(f, "section {} missing", k.0),
            FormatError::SectionSize(k) => write!(f, "section {} has the wrong length", k.0),
            FormatError::Misaligned => write!(f, "buffer not aligned for its records"),
            FormatError::Invalid(why) => write!(f, "invalid: {why}"),
        }
    }
}

impl std::error::Error for FormatError {}

/// A checked view of one baked file in memory. Every slice it hands out
/// points into the caller's buffer.
#[derive(Clone, Copy, Debug)]
pub struct BakedFile<'a> {
    header: FileHeader,
    kind: AssetKind,
    table: &'a [u8],
    bytes: &'a [u8],
}

impl<'a> BakedFile<'a> {
    /// Checks `bytes` as a whole baked file: magic, version, size,
    /// checksum and every section's bounds. The checksum reads every byte
    /// once (60–150 GB/s, D100); the rest is a few compares.
    ///
    /// # Errors
    /// Whichever [`FormatError`] the first failing check names.
    pub fn parse(bytes: &'a [u8]) -> Result<BakedFile<'a>, FormatError> {
        let header = Self::header(bytes)?;
        let found = bytes.len() as u64;
        if header.file_size != found {
            return Err(FormatError::SizeMismatch {
                header: header.file_size,
                found,
            });
        }
        if xxhash_rust::xxh3::xxh3_64(&bytes[CHECKSUM_START..]) != header.checksum {
            return Err(FormatError::Checksum);
        }
        let kind = AssetKind::from_u32(header.kind).ok_or(FormatError::UnknownKind(header.kind))?;
        if header.section_count > MAX_SECTIONS {
            return Err(FormatError::TooManySections(header.section_count));
        }
        let table_end =
            FILE_HEADER_SIZE + header.section_count as usize * size_of::<SectionEntry>();
        if table_end > bytes.len() {
            return Err(FormatError::TooShort {
                needed: table_end as u64,
                found,
            });
        }
        let table = &bytes[FILE_HEADER_SIZE..table_end];
        let file = BakedFile {
            header,
            kind,
            table,
            bytes,
        };
        for index in 0..header.section_count {
            let e = file.entry(index as usize);
            let ok = e.offset.is_multiple_of(SECTION_ALIGN as u64)
                && e.offset >= table_end as u64
                && e.offset.checked_add(e.len).is_some_and(|end| end <= found);
            if !ok {
                return Err(FormatError::SectionBounds { index });
            }
        }
        Ok(file)
    }

    /// Reads and checks only the header: magic and version. For a quick
    /// look (the baker reads the cache key this way) or to learn a file's
    /// size before reading the rest.
    ///
    /// # Errors
    /// [`FormatError::TooShort`], [`FormatError::NotBaked`] or
    /// [`FormatError::Version`].
    pub fn header(bytes: &[u8]) -> Result<FileHeader, FormatError> {
        if bytes.len() < FILE_HEADER_SIZE {
            return Err(FormatError::TooShort {
                needed: FILE_HEADER_SIZE as u64,
                found: bytes.len() as u64,
            });
        }
        let header: FileHeader = bytemuck::pod_read_unaligned(&bytes[..FILE_HEADER_SIZE]);
        if header.magic != MAGIC {
            return Err(FormatError::NotBaked);
        }
        if header.format_version != FORMAT_VERSION {
            return Err(FormatError::Version {
                found: header.format_version,
            });
        }
        Ok(header)
    }

    fn entry(&self, index: usize) -> SectionEntry {
        let at = index * size_of::<SectionEntry>();
        bytemuck::pod_read_unaligned(&self.table[at..at + size_of::<SectionEntry>()])
    }

    /// The header.
    #[must_use]
    pub fn file_header(&self) -> &FileHeader {
        &self.header
    }

    /// What it holds.
    #[must_use]
    pub fn kind(&self) -> AssetKind {
        self.kind
    }

    /// The asset's name.
    #[must_use]
    pub fn name(&self) -> Name {
        Name::from_bits(self.header.name)
    }

    /// The whole file.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Fails unless the file holds a `wanted`.
    ///
    /// # Errors
    /// [`FormatError::WrongKind`].
    pub fn expect(&self, wanted: AssetKind) -> Result<(), FormatError> {
        if self.kind == wanted {
            Ok(())
        } else {
            Err(FormatError::WrongKind {
                found: self.kind,
                wanted,
            })
        }
    }

    /// The first section of `kind`: its entry and bytes, or `None`.
    #[must_use]
    pub fn find(&self, kind: SectionKind) -> Option<(SectionEntry, &'a [u8])> {
        (0..self.header.section_count as usize)
            .map(|i| self.entry(i))
            .find(|e| e.kind == kind.0)
            .map(|e| {
                // Bounds were checked by `parse`.
                #[allow(clippy::cast_possible_truncation, reason = "checked against the slice")]
                let (start, len) = (e.offset as usize, e.len as usize);
                (e, &self.bytes[start..start + len])
            })
    }

    /// The bytes of the first section of `kind`.
    ///
    /// # Errors
    /// [`FormatError::MissingSection`].
    pub fn section(&self, kind: SectionKind) -> Result<&'a [u8], FormatError> {
        self.find(kind)
            .map(|(_, b)| b)
            .ok_or(FormatError::MissingSection(kind))
    }

    /// The first section of `kind` as records, in place. Its length must
    /// be a whole number of records, matching the entry's count.
    ///
    /// # Errors
    /// [`FormatError::MissingSection`], [`FormatError::SectionSize`], or
    /// [`FormatError::Misaligned`] when the file wasn't read into an
    /// aligned buffer.
    pub fn records<T: Pod>(&self, kind: SectionKind) -> Result<&'a [T], FormatError> {
        let (entry, bytes) = self.find(kind).ok_or(FormatError::MissingSection(kind))?;
        if bytes.len() % size_of::<T>() != 0 || bytes.len() / size_of::<T>() != entry.count as usize
        {
            return Err(FormatError::SectionSize(kind));
        }
        bytemuck::try_cast_slice(bytes).map_err(|_| FormatError::Misaligned)
    }

    /// The first section of `kind` as exactly one record, copied out
    /// (alignment doesn't matter).
    ///
    /// # Errors
    /// [`FormatError::MissingSection`] or [`FormatError::SectionSize`].
    pub fn record<T: Pod>(&self, kind: SectionKind) -> Result<T, FormatError> {
        let bytes = self.section(kind)?;
        if bytes.len() != size_of::<T>() {
            return Err(FormatError::SectionSize(kind));
        }
        Ok(bytemuck::pod_read_unaligned(bytes))
    }

    /// The names of the assets this one needs (D106): empty if it has no
    /// [`SectionKind::DEPENDENCIES`] section.
    ///
    /// # Errors
    /// As [`records`](BakedFile::records).
    pub fn dependencies(&self) -> Result<&'a [u64], FormatError> {
        match self.find(SectionKind::DEPENDENCIES) {
            None => Ok(&[]),
            Some(_) => self.records(SectionKind::DEPENDENCIES),
        }
    }
}

/// Builds one baked file. The baker's side: it allocates freely.
///
/// ```
/// use kiln_core::name;
/// use kiln_format::{AssetKind, BakedFile, SectionKind, Writer, AlignedBytes};
/// let mut w = Writer::new(AssetKind::Data, name!("levels/one.txt"), 7);
/// w.bytes(SectionKind::DATA, b"hello");
/// let file = w.finish();
///
/// let mut buf = AlignedBytes::new();
/// buf.resize(file.len()).copy_from_slice(&file);
/// let baked = BakedFile::parse(buf.as_bytes())?;
/// assert_eq!(baked.section(SectionKind::DATA)?, b"hello");
/// # Ok::<(), kiln_format::FormatError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Writer {
    kind: AssetKind,
    name: Name,
    baker_version: u32,
    key: u64,
    sections: Vec<(SectionKind, u32, Vec<u8>)>,
}

impl Writer {
    /// A file for the asset `name` of `kind`, written by baker version
    /// `baker_version`.
    #[must_use]
    pub fn new(kind: AssetKind, name: Name, baker_version: u32) -> Writer {
        Writer {
            kind,
            name,
            baker_version,
            key: 0,
            sections: Vec::new(),
        }
    }

    /// Stores the baker's cache key in the header (D100).
    pub fn set_key(&mut self, key: u64) -> &mut Writer {
        self.key = key;
        self
    }

    /// Adds a section of records.
    ///
    /// # Panics
    /// With 4 billion records or more.
    pub fn records<T: Pod>(&mut self, kind: SectionKind, records: &[T]) -> &mut Writer {
        let count = u32::try_from(records.len()).expect("under 2^32 records a section");
        self.sections
            .push((kind, count, bytemuck::cast_slice(records).to_vec()));
        self
    }

    /// Adds a section of plain bytes (its count is its length).
    ///
    /// # Panics
    /// With 4 GiB or more.
    pub fn bytes(&mut self, kind: SectionKind, bytes: &[u8]) -> &mut Writer {
        let count = u32::try_from(bytes.len()).expect("under 4 GiB a section");
        self.sections.push((kind, count, bytes.to_vec()));
        self
    }

    /// Adds a section of bytes owned already (no copy), counting `count`
    /// records.
    pub fn owned(&mut self, kind: SectionKind, count: u32, bytes: Vec<u8>) -> &mut Writer {
        self.sections.push((kind, count, bytes));
        self
    }

    /// Adds the names of the assets this one needs (D106).
    pub fn dependencies(&mut self, names: &[Name]) -> &mut Writer {
        let bits: Vec<u64> = names.iter().map(|n| n.to_bits()).collect();
        self.records(SectionKind::DEPENDENCIES, &bits)
    }

    /// The finished file.
    ///
    /// # Panics
    /// With more than 64 sections.
    #[must_use]
    pub fn finish(&self) -> Vec<u8> {
        let count = u32::try_from(self.sections.len()).unwrap_or(u32::MAX);
        assert!(count <= MAX_SECTIONS, "at most {MAX_SECTIONS} sections");
        let table_end = FILE_HEADER_SIZE + self.sections.len() * size_of::<SectionEntry>();
        let mut at = align_up(table_end, SECTION_ALIGN);
        let mut entries = Vec::with_capacity(self.sections.len());
        for (kind, n, bytes) in &self.sections {
            entries.push(SectionEntry {
                kind: kind.0,
                count: *n,
                offset: at as u64,
                len: bytes.len() as u64,
                reserved: 0,
            });
            at = align_up(at + bytes.len(), SECTION_ALIGN);
        }
        let end = entries
            .last()
            .map_or(table_end, |e| (e.offset + e.len) as usize);
        let mut out = vec![0u8; end];
        out[FILE_HEADER_SIZE..table_end].copy_from_slice(bytemuck::cast_slice(&entries));
        for (e, (_, _, bytes)) in entries.iter().zip(&self.sections) {
            let start = e.offset as usize;
            out[start..start + bytes.len()].copy_from_slice(bytes);
        }
        let mut header = FileHeader {
            magic: MAGIC,
            checksum: 0,
            format_version: FORMAT_VERSION,
            baker_version: self.baker_version,
            kind: self.kind as u32,
            section_count: count,
            name: self.name.to_bits(),
            file_size: end as u64,
            key: self.key,
            reserved: 0,
        };
        out[..FILE_HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
        header.checksum = xxhash_rust::xxh3::xxh3_64(&out[CHECKSUM_START..]);
        out[..FILE_HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
        out
    }
}

/// 16 bytes, aligned to 16: [`AlignedBytes`]'s unit.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct Block([u8; 16]);

/// A byte buffer whose start is aligned to 16 bytes, so every record in a
/// file read into it can be used in place. Reuse one across loads: it
/// keeps its memory (D99: memory already touched is 5× faster to fill on
/// Windows than fresh).
#[derive(Clone, Debug, Default)]
pub struct AlignedBytes {
    blocks: Vec<Block>,
    len: usize,
}

impl AlignedBytes {
    /// An empty buffer.
    #[must_use]
    pub fn new() -> AlignedBytes {
        AlignedBytes::default()
    }

    /// Makes it `len` bytes long and returns them to be filled (by a
    /// `read_exact`). Grows only when `len` exceeds every earlier length;
    /// the contents are whatever was there before.
    pub fn resize(&mut self, len: usize) -> &mut [u8] {
        let blocks = len.div_ceil(size_of::<Block>());
        if blocks > self.blocks.len() {
            self.blocks.resize(blocks, Block::default());
        }
        self.len = len;
        &mut bytemuck::cast_slice_mut(&mut self.blocks)[..len]
    }

    /// The bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &bytemuck::cast_slice(&self.blocks)[..self.len]
    }

    /// Its length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bytes of memory it holds.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.blocks.capacity() * size_of::<Block>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::name;

    fn sample() -> Vec<u8> {
        let mut w = Writer::new(AssetKind::Data, name!("a/b.bin"), 3);
        w.set_key(42)
            .bytes(SectionKind::DATA, &[1, 2, 3, 4, 5])
            .records(SectionKind::INDICES, &[7u32, 8, 9])
            .dependencies(&[name!("x"), name!("y")]);
        w.finish()
    }

    fn load(bytes: &[u8]) -> AlignedBytes {
        let mut b = AlignedBytes::new();
        b.resize(bytes.len()).copy_from_slice(bytes);
        b
    }

    #[test]
    fn round_trip() {
        let buf = load(&sample());
        let f = BakedFile::parse(buf.as_bytes()).unwrap();
        assert_eq!(f.kind(), AssetKind::Data);
        assert_eq!(f.name(), name!("a/b.bin"));
        assert_eq!(f.file_header().key, 42);
        assert_eq!(f.file_header().baker_version, 3);
        assert_eq!(f.section(SectionKind::DATA).unwrap(), &[1, 2, 3, 4, 5]);
        assert_eq!(f.records::<u32>(SectionKind::INDICES).unwrap(), &[7, 8, 9]);
        assert_eq!(
            f.dependencies().unwrap(),
            &[name!("x").to_bits(), name!("y").to_bits()]
        );
        assert_eq!(
            f.section(SectionKind::VERTICES),
            Err(FormatError::MissingSection(SectionKind::VERTICES))
        );
        assert_eq!(
            f.record::<u64>(SectionKind::INDICES),
            Err(FormatError::SectionSize(SectionKind::INDICES))
        );
        assert!(f.expect(AssetKind::Data).is_ok());
        assert_eq!(
            f.expect(AssetKind::Mesh),
            Err(FormatError::WrongKind {
                found: AssetKind::Data,
                wanted: AssetKind::Mesh
            })
        );
    }

    #[test]
    fn sections_sit_on_the_grid() {
        let buf = load(&sample());
        let f = BakedFile::parse(buf.as_bytes()).unwrap();
        for i in 0..f.file_header().section_count as usize {
            assert_eq!(f.entry(i).offset % SECTION_ALIGN as u64, 0);
        }
    }

    /// The layout is the format: these bytes must never change while
    /// FORMAT_VERSION stays 1. A change here means bumping the version.
    #[test]
    fn golden() {
        let bytes = sample();
        assert_eq!(bytes.len(), 256 * 3 + 16);
        assert_eq!(&bytes[..8], b"KILNBAKE");
        assert_eq!(
            xxhash_rust::xxh3::xxh3_64(&bytes),
            0x271f_79bf_baa6_0397,
            "the baked layout changed: bump FORMAT_VERSION and update this"
        );
    }

    #[test]
    fn rejects_damage() {
        let good = sample();
        let parse = |b: &[u8]| {
            let buf = load(b);
            BakedFile::parse(buf.as_bytes()).map(|_| ())
        };
        assert_eq!(parse(&good), Ok(()));
        assert!(matches!(
            parse(&good[..10]),
            Err(FormatError::TooShort { .. })
        ));
        assert!(matches!(
            parse(&good[..good.len() - 1]),
            Err(FormatError::SizeMismatch { .. })
        ));
        let mut bad = good.clone();
        bad[0] = b'X';
        assert_eq!(parse(&bad), Err(FormatError::NotBaked));
        let mut bad = good.clone();
        bad[16] = 2; // format version
        assert_eq!(parse(&bad), Err(FormatError::Version { found: 2 }));
        let mut bad = good.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert_eq!(parse(&bad), Err(FormatError::Checksum));
        // A misaligned buffer parses but can't hand out records.
        let mut shifted = AlignedBytes::new();
        shifted.resize(good.len() + 1)[1..].copy_from_slice(&good);
        let f = BakedFile::parse(&shifted.as_bytes()[1..]).unwrap();
        assert_eq!(
            f.records::<u32>(SectionKind::INDICES),
            Err(FormatError::Misaligned)
        );
    }

    /// Damage that keeps the checksum right (a baker bug, not a disk
    /// fault) is still caught by the bounds checks.
    #[test]
    fn rejects_bad_tables_with_good_checksums() {
        let rewrite = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = sample();
            f(&mut b);
            let sum = xxhash_rust::xxh3::xxh3_64(&b[CHECKSUM_START..]);
            b[8..16].copy_from_slice(&sum.to_le_bytes());
            let buf = load(&b);
            BakedFile::parse(buf.as_bytes()).map(|_| ())
        };
        let entry0 = FILE_HEADER_SIZE;
        // Offset off the grid.
        assert_eq!(
            rewrite(&|b| b[entry0 + 8] = 1),
            Err(FormatError::SectionBounds { index: 0 })
        );
        // Length past the end.
        assert_eq!(
            rewrite(&|b| b[entry0 + 16..entry0 + 24].copy_from_slice(&u64::MAX.to_le_bytes())),
            Err(FormatError::SectionBounds { index: 0 })
        );
        // Too many sections.
        assert_eq!(
            rewrite(&|b| b[28..32].copy_from_slice(&1000u32.to_le_bytes())),
            Err(FormatError::TooManySections(1000))
        );
        // Unknown kind.
        assert_eq!(
            rewrite(&|b| b[24..28].copy_from_slice(&99u32.to_le_bytes())),
            Err(FormatError::UnknownKind(99))
        );
        // A count that disagrees with the length.
        let mut b = sample();
        b[FILE_HEADER_SIZE + 32 + 4] = 9; // INDICES count 3 → 9
        let sum = xxhash_rust::xxh3::xxh3_64(&b[CHECKSUM_START..]);
        b[8..16].copy_from_slice(&sum.to_le_bytes());
        let buf = load(&b);
        let f = BakedFile::parse(buf.as_bytes()).unwrap();
        assert_eq!(
            f.records::<u32>(SectionKind::INDICES),
            Err(FormatError::SectionSize(SectionKind::INDICES))
        );
    }

    /// Randomly damaged files never panic: every one is an error (or,
    /// rarely, a flip in padding the checksum still catches).
    #[test]
    fn random_damage_never_panics() {
        let good = sample();
        let mut rng = kiln_math::Rng::new(11);
        for _ in 0..5_000 {
            let mut b = good.clone();
            match rng.below(3) {
                0 => {
                    let i = rng.below(b.len() as u32) as usize;
                    b[i] ^= 1 << rng.below(8);
                }
                1 => b.truncate(rng.below(b.len() as u32) as usize),
                _ => {
                    // Damage with a fixed-up checksum: only bounds checks
                    // stand between it and a panic.
                    let i = 16 + rng.below((b.len() - 16) as u32) as usize;
                    b[i] = rng.next_u32() as u8;
                    if b.len() >= 16 {
                        let sum = xxhash_rust::xxh3::xxh3_64(&b[CHECKSUM_START..]);
                        b[8..16].copy_from_slice(&sum.to_le_bytes());
                    }
                }
            }
            let buf = load(&b);
            if let Ok(f) = BakedFile::parse(buf.as_bytes()) {
                let _ = f.section(SectionKind::DATA);
                let _ = f.records::<u32>(SectionKind::INDICES);
                let _ = f.dependencies();
            }
        }
    }

    #[test]
    fn aligned_bytes_reuse_memory() {
        let mut b = AlignedBytes::new();
        b.resize(1000).fill(7);
        let cap = b.capacity();
        assert_eq!(b.len(), 1000);
        b.resize(10);
        assert_eq!(b.as_bytes(), &[7; 10]);
        b.resize(900);
        assert_eq!(b.capacity(), cap);
        assert_eq!(b.as_bytes().as_ptr() as usize % 16, 0);
    }
}
