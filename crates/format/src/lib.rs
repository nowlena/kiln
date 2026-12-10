//! # kiln-format (Phase 11: the baked asset format)
//!
//! The bytes `kiln-bake` writes and the game reads (D100). One definition
//! for both sides, so they can't drift apart.
//!
//! A baked file is like a memory snapshot rather than a document to
//! parse: fixed little-endian `#[repr(C)]` records that the loader uses
//! where they lie in the buffer it read into (through `bytemuck`, no
//! `unsafe`). Think of a `DataView` over an `ArrayBuffer` in JavaScript,
//! where the layout is agreed in advance, rather than `JSON.parse`.
//!
//! ## Layout
//! ```text
//! offset 0    FileHeader (64 bytes): magic, checksum, versions, kind, name
//! offset 64   SectionEntry × section_count (32 bytes each)
//! offset 256  first section (every section starts at a multiple of 256)
//! ...
//! ```
//! - The **checksum** is XXH3-64 of every byte after it (from offset 16
//!   to the end): a torn or corrupt file is an error, never a crash
//!   (D100). [`BakedFile::parse`] checks it and every section's bounds.
//! - Sections start at **256-byte offsets**, the GPU's copy alignment, and
//!   hold data exactly as the GPU copy wants it: a texture's rows are
//!   padded to 256 bytes ([`texture`]), a mesh's vertices are the
//!   renderer's 24-byte [`Vertex`] ([`mesh`]).
//! - [`FORMAT_VERSION`] changes whenever a layout does. The loader
//!   refuses other versions ("rebake").
//!
//! ## What is here
//! - [`BakedFile`]: a checked view of one file. [`Writer`]: builds one.
//! - The asset kinds' records: [`texture`], [`mesh`] (with [`Vertex`]),
//!   [`material`], [`model`], [`scene`] (things to spawn, D113), [`level`]
//!   (a static level's collision tree, D117), [`sound`] (48 kHz PCM or
//!   [`qoa`], D126), and plain
//!   [`AssetKind::Data`] for the simulation's own files.
//! - [`pack`]: many baked files in one, with a sorted table of contents,
//!   for shipping (D99).
//! - [`journal`]: the file `kiln-bake --watch` appends to, so a running
//!   game knows what was rebaked (D105).
//! - [`AlignedBytes`]: a reusable read buffer aligned for every record.
//!
//! ## Performance rules for this crate
//! - Reading is checking, never converting: a parse does the checksum
//!   (60–150 GB/s) and a few bounds checks, then hands out slices into
//!   the caller's buffer.
//! - Nothing here allocates while reading. [`Writer`] allocates (it is
//!   the baker's).

mod file;
pub mod journal;
pub mod level;
pub mod material;
pub mod mesh;
pub mod model;
pub mod pack;
pub mod qoa;
pub mod scene;
pub mod sound;
pub mod texture;

pub use file::{
    AlignedBytes, AssetKind, BakedFile, FILE_HEADER_SIZE, FORMAT_VERSION, FileHeader, FormatError,
    MAGIC, SECTION_ALIGN, SectionEntry, SectionKind, Writer, align_up,
};
pub use mesh::Vertex;

use kiln_core::Name;

/// A loose baked file's name: the asset's [`Name`] as 16 hex digits plus
/// `.kiln` (D99: one file per asset in development). Made without
/// allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LooseFileName([u8; 21]);

impl LooseFileName {
    /// The file name for `name`.
    #[must_use]
    pub fn new(name: Name) -> LooseFileName {
        let mut out = *b"0000000000000000.kiln";
        let bits = name.to_bits();
        for (i, o) in out[..16].iter_mut().enumerate() {
            let nibble = (bits >> ((15 - i) * 4)) & 0xf;
            *o = b"0123456789abcdef"[nibble as usize];
        }
        LooseFileName(out)
    }

    /// As text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }

    /// The name a file called `file` holds, if it is a loose baked file.
    #[must_use]
    pub fn parse(file: &str) -> Option<Name> {
        let hex = file.strip_suffix(".kiln")?;
        if hex.len() != 16 {
            return None;
        }
        u64::from_str_radix(hex, 16).ok().map(Name::from_bits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loose_file_names() {
        let n = Name::from_bits(0x0123_4567_89ab_cdef);
        assert_eq!(LooseFileName::new(n).as_str(), "0123456789abcdef.kiln");
        assert_eq!(LooseFileName::parse("0123456789abcdef.kiln"), Some(n));
        assert_eq!(LooseFileName::parse("names.txt"), None);
    }
}
