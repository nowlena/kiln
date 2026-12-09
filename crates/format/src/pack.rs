//! Packs (D99): many baked files in one, for a shipped game. A header, a
//! table of contents sorted by [`Name`], then each asset's baked file,
//! unchanged, at a 4 KiB boundary (ready for uncached reads).
//!
//! ```text
//! offset 0    PackHeader (64 bytes)
//! offset 64   TocEntry × count (32 bytes each), sorted by name
//! 4 KiB ...   baked files, each at a multiple of 4 KiB
//! ```
//!
//! The loader reads the header and table once when it opens the pack,
//! then each asset with one read at its offset; the asset's own checksum
//! guards it. Looking a name up is a binary search (D101).

use crate::{AssetKind, FORMAT_VERSION, FormatError, align_up};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;
use std::io;

/// The first 8 bytes of a pack.
pub const PACK_MAGIC: [u8; 8] = *b"KILNPACK";

/// Assets in a pack start at multiples of this.
pub const PACK_ALIGN: usize = 4096;

/// A pack's first 64 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct PackHeader {
    /// [`PACK_MAGIC`].
    pub magic: [u8; 8],
    /// XXH3-64 of the table of contents.
    pub toc_checksum: u64,
    /// [`FORMAT_VERSION`] when written.
    pub format_version: u32,
    /// Entries in the table.
    pub count: u32,
    /// The whole pack's length.
    pub file_size: u64,
    /// Zero.
    pub reserved: [u64; 4],
}

const _: () = assert!(size_of::<PackHeader>() == 64);

/// Where one asset lies in a pack.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct TocEntry {
    /// The asset's [`Name`] bits.
    pub name: u64,
    /// Its baked file's first byte; a multiple of [`PACK_ALIGN`].
    pub offset: u64,
    /// Its baked file's length.
    pub len: u64,
    /// Its [`AssetKind`] number.
    pub kind: u32,
    /// Zero.
    pub reserved: u32,
}

const _: () = assert!(size_of::<TocEntry>() == 32);

impl TocEntry {
    /// The asset's name.
    #[must_use]
    pub fn name(&self) -> Name {
        Name::from_bits(self.name)
    }
}

impl PackHeader {
    /// Reads and checks a pack's first 64 bytes.
    ///
    /// # Errors
    /// [`FormatError::TooShort`], [`FormatError::NotBaked`] (not a pack) or
    /// [`FormatError::Version`].
    pub fn read(bytes: &[u8]) -> Result<PackHeader, FormatError> {
        if bytes.len() < size_of::<PackHeader>() {
            return Err(FormatError::TooShort {
                needed: size_of::<PackHeader>() as u64,
                found: bytes.len() as u64,
            });
        }
        let h: PackHeader = bytemuck::pod_read_unaligned(&bytes[..size_of::<PackHeader>()]);
        if h.magic != PACK_MAGIC {
            return Err(FormatError::NotBaked);
        }
        if h.format_version != FORMAT_VERSION {
            return Err(FormatError::Version {
                found: h.format_version,
            });
        }
        Ok(h)
    }

    /// Bytes from the start of the pack to the end of its table: read
    /// these, then [`Toc::parse`] them.
    #[must_use]
    pub fn toc_end(&self) -> u64 {
        size_of::<PackHeader>() as u64 + u64::from(self.count) * size_of::<TocEntry>() as u64
    }
}

/// A pack's checked table of contents.
#[derive(Clone, Copy, Debug)]
pub struct Toc<'a> {
    header: PackHeader,
    entries: &'a [TocEntry],
}

impl<'a> Toc<'a> {
    /// Checks a pack's head (its first [`PackHeader::toc_end`] bytes):
    /// the table's checksum, sorted unique names, known kinds, and every
    /// asset inside the pack on the 4 KiB grid. `head` must be 8-byte
    /// aligned (read it into an [`AlignedBytes`](crate::AlignedBytes)).
    ///
    /// # Errors
    /// The first failing check's [`FormatError`].
    pub fn parse(head: &'a [u8]) -> Result<Toc<'a>, FormatError> {
        let header = PackHeader::read(head)?;
        let end = header.toc_end();
        if (head.len() as u64) < end {
            return Err(FormatError::TooShort {
                needed: end,
                found: head.len() as u64,
            });
        }
        #[allow(clippy::cast_possible_truncation, reason = "checked against the slice")]
        let table = &head[size_of::<PackHeader>()..end as usize];
        if xxhash_rust::xxh3::xxh3_64(table) != header.toc_checksum {
            return Err(FormatError::Checksum);
        }
        let entries: &[TocEntry] =
            bytemuck::try_cast_slice(table).map_err(|_| FormatError::Misaligned)?;
        for (i, e) in entries.iter().enumerate() {
            let placed = e.offset.is_multiple_of(PACK_ALIGN as u64)
                && e.offset >= end
                && e.offset
                    .checked_add(e.len)
                    .is_some_and(|x| x <= header.file_size);
            #[allow(clippy::cast_possible_truncation, reason = "count is a u32")]
            if !placed {
                return Err(FormatError::SectionBounds { index: i as u32 });
            }
            if AssetKind::from_u32(e.kind).is_none() {
                return Err(FormatError::UnknownKind(e.kind));
            }
            if i > 0 && entries[i - 1].name >= e.name {
                return Err(FormatError::Invalid("pack names not sorted and unique"));
            }
        }
        Ok(Toc { header, entries })
    }

    /// The header.
    #[must_use]
    pub fn header(&self) -> &PackHeader {
        &self.header
    }

    /// Every entry, sorted by name.
    #[must_use]
    pub fn entries(&self) -> &'a [TocEntry] {
        self.entries
    }

    /// Where `name` lies, by binary search.
    #[must_use]
    pub fn find(&self, name: Name) -> Option<TocEntry> {
        self.entries
            .binary_search_by_key(&name.to_bits(), |e| e.name)
            .ok()
            .map(|i| self.entries[i])
    }
}

/// Writes baked files as one pack, sorted by name.
///
/// # Errors
/// An `io::Error` from `out`; `InvalidInput` if a file isn't a baked file
/// or two have the same name.
pub fn write(out: &mut impl io::Write, files: &[&[u8]]) -> io::Result<()> {
    let bad = |why: String| io::Error::new(io::ErrorKind::InvalidInput, why);
    let mut order: Vec<(u64, u32, usize)> = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        let h = crate::BakedFile::header(f).map_err(|e| bad(format!("file {i}: {e}")))?;
        order.push((h.name, h.kind, i));
    }
    order.sort_unstable();
    if let Some(w) = order.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(bad(format!(
            "two files named {:?}",
            Name::from_bits(w[0].0)
        )));
    }
    let count = u32::try_from(files.len()).map_err(|_| bad("too many files".into()))?;
    let toc_end = size_of::<PackHeader>() + files.len() * size_of::<TocEntry>();
    let mut at = align_up(toc_end, PACK_ALIGN) as u64;
    let mut entries = Vec::with_capacity(files.len());
    for &(name, kind, i) in &order {
        entries.push(TocEntry {
            name,
            offset: at,
            len: files[i].len() as u64,
            kind,
            reserved: 0,
        });
        at = align_up((at as usize) + files[i].len(), PACK_ALIGN) as u64;
    }
    let file_size = entries.last().map_or(toc_end as u64, |e| e.offset + e.len);
    let table: &[u8] = bytemuck::cast_slice(&entries);
    let header = PackHeader {
        magic: PACK_MAGIC,
        toc_checksum: xxhash_rust::xxh3::xxh3_64(table),
        format_version: FORMAT_VERSION,
        count,
        file_size,
        reserved: [0; 4],
    };
    out.write_all(bytemuck::bytes_of(&header))?;
    out.write_all(table)?;
    let mut written = toc_end as u64;
    let zeros = [0u8; PACK_ALIGN];
    for (e, &(_, _, i)) in entries.iter().zip(&order) {
        #[allow(clippy::cast_possible_truncation, reason = "under 4 KiB")]
        out.write_all(&zeros[..(e.offset - written) as usize])?;
        out.write_all(files[i])?;
        written = e.offset + e.len;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AlignedBytes, BakedFile, SectionKind, Writer};
    use kiln_core::name;

    fn data(n: Name, bytes: &[u8]) -> Vec<u8> {
        let mut w = Writer::new(AssetKind::Data, n, 1);
        w.bytes(SectionKind::DATA, bytes);
        w.finish()
    }

    #[test]
    fn round_trip() {
        let files = [
            data(name!("c"), b"ccc"),
            data(name!("a"), b"a"),
            data(name!("b"), &[9; 5000]),
        ];
        let refs: Vec<&[u8]> = files.iter().map(Vec::as_slice).collect();
        let mut pack = Vec::new();
        write(&mut pack, &refs).unwrap();

        let mut head = AlignedBytes::new();
        let h = PackHeader::read(&pack).unwrap();
        assert_eq!(h.file_size, pack.len() as u64);
        let n = h.toc_end() as usize;
        head.resize(n).copy_from_slice(&pack[..n]);
        let toc = Toc::parse(head.as_bytes()).unwrap();
        assert_eq!(toc.entries().len(), 3);
        assert!(toc.find(name!("zzz")).is_none());
        let mut buf = AlignedBytes::new();
        for (n, want) in [(name!("a"), &b"a"[..]), (name!("c"), b"ccc")] {
            let e = toc.find(n).unwrap();
            assert_eq!(e.offset % PACK_ALIGN as u64, 0);
            let (s, l) = (e.offset as usize, e.len as usize);
            buf.resize(l).copy_from_slice(&pack[s..s + l]);
            let f = BakedFile::parse(buf.as_bytes()).unwrap();
            assert_eq!(f.name(), n);
            assert_eq!(f.section(SectionKind::DATA).unwrap(), want);
        }
    }

    #[test]
    fn refuses_duplicates_and_damage() {
        let a = data(name!("a"), b"1");
        let a2 = data(name!("A"), b"2");
        assert!(write(&mut Vec::new(), &[&a, &a2]).is_err());
        assert!(write(&mut Vec::new(), &[b"not baked"]).is_err());

        let b = data(name!("b"), b"2");
        let mut pack = Vec::new();
        write(&mut pack, &[&a, &b]).unwrap();
        let n = PackHeader::read(&pack).unwrap().toc_end() as usize;
        let mut head = AlignedBytes::new();
        head.resize(n).copy_from_slice(&pack[..n]);
        head.resize(n)[70] ^= 1;
        assert_eq!(
            Toc::parse(head.as_bytes()).map(|_| ()),
            Err(FormatError::Checksum)
        );
        head.resize(n).copy_from_slice(&pack[..n]);
        assert!(Toc::parse(&head.as_bytes()[..n - 1]).is_err());
    }
}
