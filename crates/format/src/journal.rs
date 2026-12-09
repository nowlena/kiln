//! The rebake journal (D105): how `kiln-bake --watch` tells a running
//! game which assets it just rewrote.
//!
//! A 32-byte header, then 16-byte entries `(sequence, name)` appended one
//! per rebaked asset, after the asset's file is in place. The game polls
//! the journal's size and time (one `metadata()` every 250 ms on its
//! file-watch thread), reads it when they change, and reloads every name
//! whose sequence number is past the last one it saw. A new baker run
//! starts a new journal with a new session number: the game then treats
//! every entry as new.
//!
//! A half-written last entry (read while the baker appends) is ignored
//! until the next read.

use crate::{FORMAT_VERSION, FormatError};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;

/// The first 8 bytes of a journal.
pub const JOURNAL_MAGIC: [u8; 8] = *b"KILNJRNL";

/// The journal's file name, in the baked folder.
pub const JOURNAL_FILE: &str = "journal.kiln";

/// A journal's first 32 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct JournalHeader {
    /// [`JOURNAL_MAGIC`].
    pub magic: [u8; 8],
    /// Differs for every baker run.
    pub session: u64,
    /// [`FORMAT_VERSION`].
    pub format_version: u32,
    /// Zero.
    pub reserved: [u32; 3],
}

const _: () = assert!(size_of::<JournalHeader>() == 32);

/// One rebaked asset: 16 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct JournalEntry {
    /// Counts up from 1 within a session.
    pub seq: u64,
    /// The asset's [`Name`] bits.
    pub name: u64,
}

const _: () = assert!(size_of::<JournalEntry>() == 16);

/// A new journal's bytes, for session `session`.
#[must_use]
pub fn header(session: u64) -> [u8; 32] {
    bytemuck::cast(JournalHeader {
        magic: JOURNAL_MAGIC,
        session,
        format_version: FORMAT_VERSION,
        reserved: [0; 3],
    })
}

/// One entry's bytes, to append.
#[must_use]
pub fn entry(seq: u64, name: Name) -> [u8; 16] {
    bytemuck::cast(JournalEntry {
        seq,
        name: name.to_bits(),
    })
}

/// Reads a journal: its session and its complete entries.
///
/// # Errors
/// [`FormatError::TooShort`], [`FormatError::NotBaked`] (not a journal)
/// or [`FormatError::Version`].
pub fn read(bytes: &[u8]) -> Result<(u64, impl Iterator<Item = JournalEntry> + '_), FormatError> {
    if bytes.len() < size_of::<JournalHeader>() {
        return Err(FormatError::TooShort {
            needed: size_of::<JournalHeader>() as u64,
            found: bytes.len() as u64,
        });
    }
    let h: JournalHeader = bytemuck::pod_read_unaligned(&bytes[..size_of::<JournalHeader>()]);
    if h.magic != JOURNAL_MAGIC {
        return Err(FormatError::NotBaked);
    }
    if h.format_version != FORMAT_VERSION {
        return Err(FormatError::Version {
            found: h.format_version,
        });
    }
    let (entries, _torn) = bytes[size_of::<JournalHeader>()..].as_chunks::<16>();
    let entries = entries
        .iter()
        .map(|e| bytemuck::pod_read_unaligned::<JournalEntry>(e));
    Ok((h.session, entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::name;

    #[test]
    fn round_trip_and_torn_tail() {
        let mut j = header(77).to_vec();
        j.extend_from_slice(&entry(1, name!("a")));
        j.extend_from_slice(&entry(2, name!("b")));
        j.extend_from_slice(&entry(3, name!("c"))[..9]); // still being written
        let (session, entries) = read(&j).unwrap();
        assert_eq!(session, 77);
        let names: Vec<Name> = entries.map(|e| Name::from_bits(e.name)).collect();
        assert_eq!(names, [name!("a"), name!("b")]);
        assert!(read(&j[..10]).is_err());
        assert!(read(&[0; 32]).is_err());
    }
}
