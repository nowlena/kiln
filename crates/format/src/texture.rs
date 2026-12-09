//! Textures (D103): block-compressed texels with every mip baked, rows
//! padded to 256 bytes so the loader copies them to the GPU as they are.
//!
//! Sections: [`SectionKind::TEXTURE_INFO`] (one [`TextureInfo`]),
//! [`SectionKind::MIPS`] (one [`MipInfo`] per level, largest first) and
//! [`SectionKind::TEXELS`]. [`mip_layout`] is the one rule for where each
//! level lies; the loader checks a file against it.

use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer, align_up};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;

/// Rows of texels (or blocks) start at multiples of this many bytes
/// (wgpu's `COPY_BYTES_PER_ROW_ALIGNMENT`).
pub const ROW_ALIGN: usize = 256;

/// The largest side a baked texture may have (wgpu's default
/// `max_texture_dimension_2d`).
pub const MAX_SIDE: u32 = 8192;

/// How the texels are stored (D103).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum TexelFormat {
    /// BC7, sRGB: colour maps.
    Bc7Srgb = 1,
    /// BC7, linear: data maps (metallic-roughness, masks).
    Bc7 = 2,
    /// BC5: normal maps (X and Y; the shader rebuilds Z).
    Bc5 = 3,
    /// BC4: one channel (occlusion, height).
    Bc4 = 4,
    /// Uncompressed 8-bit RGBA, sRGB: tiny textures and tests.
    Rgba8Srgb = 5,
    /// Uncompressed 8-bit RGBA, linear.
    Rgba8 = 6,
}

impl TexelFormat {
    /// The format with this number, if there is one.
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<TexelFormat> {
        match v {
            1 => Some(TexelFormat::Bc7Srgb),
            2 => Some(TexelFormat::Bc7),
            3 => Some(TexelFormat::Bc5),
            4 => Some(TexelFormat::Bc4),
            5 => Some(TexelFormat::Rgba8Srgb),
            6 => Some(TexelFormat::Rgba8),
            _ => None,
        }
    }

    /// The side of one block in texels: 4 for BC formats, 1 otherwise.
    #[must_use]
    pub const fn block_side(self) -> u32 {
        match self {
            TexelFormat::Rgba8Srgb | TexelFormat::Rgba8 => 1,
            _ => 4,
        }
    }

    /// Bytes per block.
    #[must_use]
    pub const fn block_bytes(self) -> u32 {
        match self {
            TexelFormat::Bc4 => 8,
            TexelFormat::Rgba8Srgb | TexelFormat::Rgba8 => 4,
            _ => 16,
        }
    }

    /// Whether the GPU decodes it from sRGB to linear when sampling.
    #[must_use]
    pub const fn is_srgb(self) -> bool {
        matches!(self, TexelFormat::Bc7Srgb | TexelFormat::Rgba8Srgb)
    }
}

/// A texture's size and format.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct TextureInfo {
    /// A [`TexelFormat`] number.
    pub format: u32,
    /// Width of level 0 in texels; a multiple of the block side.
    pub width: u32,
    /// Height of level 0 in texels; a multiple of the block side.
    pub height: u32,
    /// Mip levels, level 0 included.
    pub mip_count: u32,
    /// Zero.
    pub reserved: [u32; 4],
}

/// Where one mip level lies in the texels section.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct MipInfo {
    /// Its first byte in the [`SectionKind::TEXELS`] section; a multiple
    /// of 256.
    pub offset: u64,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Bytes from one row of blocks to the next; a multiple of 256.
    pub bytes_per_row: u32,
    /// Rows of blocks.
    pub rows: u32,
    /// Zero.
    pub reserved: u64,
}

impl MipInfo {
    /// Bytes this level takes, padding included.
    #[must_use]
    pub fn size(&self) -> u64 {
        u64::from(self.bytes_per_row) * u64::from(self.rows)
    }

    /// Bytes of real data in each row (the rest is padding).
    #[must_use]
    pub fn row_bytes(&self, format: TexelFormat) -> u32 {
        self.width.div_ceil(format.block_side()) * format.block_bytes()
    }
}

/// How many levels a full chain from `width` × `height` down to 1 × 1
/// has.
#[must_use]
pub fn full_mip_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// Where each level of a texture lies: the one rule baker and loader
/// share. Levels follow each other with no gaps; each row is padded to
/// [`ROW_ALIGN`]. Returns the levels and the texels section's length.
pub fn mip_layout(
    format: TexelFormat,
    width: u32,
    height: u32,
    mip_count: u32,
    out: &mut Vec<MipInfo>,
) -> u64 {
    out.clear();
    let mut offset = 0u64;
    for level in 0..mip_count {
        let (w, h) = ((width >> level).max(1), (height >> level).max(1));
        let blocks_wide = w.div_ceil(format.block_side());
        let row = align_up((blocks_wide * format.block_bytes()) as usize, ROW_ALIGN);
        let mip = MipInfo {
            offset,
            width: w,
            height: h,
            #[allow(clippy::cast_possible_truncation, reason = "under MAX_SIDE × 16")]
            bytes_per_row: row as u32,
            rows: h.div_ceil(format.block_side()),
            reserved: 0,
        };
        offset += mip.size();
        out.push(mip);
    }
    offset
}

/// A texture file, checked, pointing into the file's buffer.
#[derive(Clone, Copy, Debug)]
pub struct Texture<'a> {
    /// Size and format.
    pub info: TextureInfo,
    /// The format, decoded from `info`.
    pub format: TexelFormat,
    /// Each level, largest first.
    pub mips: &'a [MipInfo],
    /// Every level's texels, as the GPU copy wants them.
    pub texels: &'a [u8],
}

impl<'a> Texture<'a> {
    /// Reads and checks a texture: a known format, a size within
    /// [`MAX_SIDE`] and a multiple of the block side, a level count no
    /// more than a full chain, and every level exactly where
    /// [`mip_layout`] puts it, inside the texels.
    ///
    /// # Errors
    /// The first failing check's [`FormatError`].
    pub fn read(file: &BakedFile<'a>) -> Result<Texture<'a>, FormatError> {
        file.expect(AssetKind::Texture)?;
        let info: TextureInfo = file.record(SectionKind::TEXTURE_INFO)?;
        let format = TexelFormat::from_u32(info.format)
            .ok_or(FormatError::Invalid("unknown texel format"))?;
        let side = format.block_side();
        if info.width == 0
            || info.height == 0
            || info.width > MAX_SIDE
            || info.height > MAX_SIDE
            || !info.width.is_multiple_of(side)
            || !info.height.is_multiple_of(side)
        {
            return Err(FormatError::Invalid("texture size"));
        }
        if info.mip_count == 0 || info.mip_count > full_mip_count(info.width, info.height) {
            return Err(FormatError::Invalid("mip count"));
        }
        let mips: &[MipInfo] = file.records(SectionKind::MIPS)?;
        let texels = file.section(SectionKind::TEXELS)?;
        if mips.len() != info.mip_count as usize {
            return Err(FormatError::Invalid("mip table length"));
        }
        let mut offset = 0u64;
        for (level, m) in mips.iter().enumerate() {
            let (w, h) = ((info.width >> level).max(1), (info.height >> level).max(1));
            let row = align_up(
                (w.div_ceil(side) * format.block_bytes()) as usize,
                ROW_ALIGN,
            );
            if m.offset != offset
                || m.width != w
                || m.height != h
                || m.bytes_per_row as usize != row
                || m.rows != h.div_ceil(side)
            {
                return Err(FormatError::Invalid("mip layout"));
            }
            offset += m.size();
        }
        if offset != texels.len() as u64 {
            return Err(FormatError::Invalid("texels length"));
        }
        Ok(Texture {
            info,
            format,
            mips,
            texels,
        })
    }

    /// One level's bytes, padding included.
    #[must_use]
    pub fn level(&self, level: usize) -> &'a [u8] {
        let m = self.mips[level];
        #[allow(clippy::cast_possible_truncation, reason = "checked by read")]
        let (start, len) = (m.offset as usize, m.size() as usize);
        &self.texels[start..start + len]
    }
}

/// Writes a texture file from tightly packed levels (each level's block
/// rows with no padding, largest first), padding each row to 256 bytes.
///
/// # Panics
/// If a level's length doesn't match its size in `format`.
#[must_use]
pub fn write(
    name: Name,
    baker_version: u32,
    key: u64,
    format: TexelFormat,
    width: u32,
    height: u32,
    levels: &[&[u8]],
) -> Vec<u8> {
    let mip_count = u32::try_from(levels.len()).expect("few levels");
    let mut mips = Vec::new();
    let len = mip_layout(format, width, height, mip_count, &mut mips);
    #[allow(clippy::cast_possible_truncation, reason = "a texture under 4 GiB")]
    let mut texels = vec![0u8; len as usize];
    for (m, src) in mips.iter().zip(levels) {
        let row = m.row_bytes(format) as usize;
        assert_eq!(
            src.len(),
            row * m.rows as usize,
            "level {}×{} size",
            m.width,
            m.height
        );
        for (r, chunk) in src.chunks_exact(row).enumerate() {
            let at = m.offset as usize + r * m.bytes_per_row as usize;
            texels[at..at + row].copy_from_slice(chunk);
        }
    }
    let info = TextureInfo {
        format: format as u32,
        width,
        height,
        mip_count,
        reserved: [0; 4],
    };
    let mut w = Writer::new(AssetKind::Texture, name, baker_version);
    w.set_key(key)
        .records(SectionKind::TEXTURE_INFO, &[info])
        .records(SectionKind::MIPS, &mips)
        .owned(
            SectionKind::TEXELS,
            u32::try_from(texels.len()).unwrap_or(u32::MAX),
            texels,
        );
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    fn parse(bytes: &[u8], buf: &mut AlignedBytes) {
        buf.resize(bytes.len()).copy_from_slice(bytes);
    }

    #[test]
    fn layout_pads_rows_and_small_levels() {
        let mut mips = Vec::new();
        let len = mip_layout(
            TexelFormat::Bc7Srgb,
            64,
            16,
            full_mip_count(64, 16),
            &mut mips,
        );
        assert_eq!(mips.len(), 7); // 64, 32, 16, 8, 4, 2, 1
        // 64 wide = 16 blocks × 16 bytes = 256 bytes a row, 4 rows.
        assert_eq!((mips[0].bytes_per_row, mips[0].rows), (256, 4));
        // 2×1 is still one 4×4 block, in a 256-byte row.
        assert_eq!((mips[5].width, mips[5].height, mips[5].rows), (2, 1, 1));
        assert_eq!(mips[5].bytes_per_row, 256);
        assert!(mips.iter().all(|m| m.offset % 256 == 0));
        assert_eq!(len, mips.iter().map(MipInfo::size).sum::<u64>());
        assert_eq!(full_mip_count(1024, 1024), 11);
        assert_eq!(full_mip_count(1, 1), 1);
    }

    #[test]
    fn round_trip() {
        let fmt = TexelFormat::Rgba8;
        // 8×4: level 0 is 32 bytes a row, 4 rows; then 4×2, 2×1, 1×1.
        let l0: Vec<u8> = (0..8 * 4 * 4).map(|i| i as u8).collect();
        let l1 = vec![1u8; 4 * 2 * 4];
        let l2 = vec![2u8; 2 * 4];
        let l3 = vec![3u8; 4];
        let bytes = write(name!("t.png"), 1, 9, fmt, 8, 4, &[&l0, &l1, &l2, &l3]);
        let mut buf = AlignedBytes::new();
        parse(&bytes, &mut buf);
        let file = BakedFile::parse(buf.as_bytes()).unwrap();
        let t = Texture::read(&file).unwrap();
        assert_eq!(t.format, fmt);
        assert_eq!(t.mips.len(), 4);
        assert_eq!(&t.level(0)[..32], &l0[..32]);
        assert_eq!(&t.level(0)[256..256 + 32], &l0[32..64]);
        assert_eq!(&t.level(3)[..4], &[3, 3, 3, 3]);
    }

    #[test]
    fn rejects_bad_layouts() {
        let check = |info: TextureInfo, mips: &[MipInfo], texels: usize| {
            let mut w = Writer::new(AssetKind::Texture, name!("t"), 1);
            w.records(SectionKind::TEXTURE_INFO, &[info])
                .records(SectionKind::MIPS, mips)
                .bytes(SectionKind::TEXELS, &vec![0; texels]);
            let bytes = w.finish();
            let mut buf = AlignedBytes::new();
            parse(&bytes, &mut buf);
            let file = BakedFile::parse(buf.as_bytes()).unwrap();
            Texture::read(&file).map(|_| ())
        };
        let good = TextureInfo {
            format: TexelFormat::Bc7.into_u32(),
            width: 8,
            height: 8,
            mip_count: 2,
            reserved: [0; 4],
        };
        let mut mips = Vec::new();
        let len = mip_layout(TexelFormat::Bc7, 8, 8, 2, &mut mips) as usize;
        assert_eq!(check(good, &mips, len), Ok(()));
        assert!(check(good, &mips, len - 1).is_err());
        assert!(check(good, &mips[..1], len).is_err());
        assert!(check(TextureInfo { width: 6, ..good }, &mips, len).is_err());
        assert!(check(TextureInfo { format: 77, ..good }, &mips, len).is_err());
        assert!(
            check(
                TextureInfo {
                    mip_count: 9,
                    ..good
                },
                &mips,
                len
            )
            .is_err()
        );
        let mut shifted = mips.clone();
        shifted[1].offset += 256;
        assert!(check(good, &shifted, len + 256).is_err());
    }

    impl TexelFormat {
        fn into_u32(self) -> u32 {
            self as u32
        }
    }
}
