//! Block compression through `ctt` (D103, D104): BC7 by bc7e at its
//! "fast" setting (perceptual error for colour, plain RGB for data), BC5
//! and BC4 by Intel's ISPC encoders.

use crate::image::{Rgba8, Usage, mip_chain, pad_to_blocks};
use kiln_format::texture::TexelFormat;

/// The format a usage bakes to.
pub fn format_for(usage: Usage) -> TexelFormat {
    match usage {
        Usage::Color { .. } => TexelFormat::Bc7Srgb,
        Usage::Data => TexelFormat::Bc7,
        Usage::Normal => TexelFormat::Bc5,
        Usage::Single => TexelFormat::Bc4,
    }
}

/// Compresses one level (padded to whole blocks first).
///
/// # Errors
/// `ctt`'s message.
pub fn encode_level(img: &Rgba8, usage: Usage) -> Result<Vec<u8>, String> {
    use ctt::encoders::Encoder;
    use ctt::encoders::bc7enc::Bc7encSettings;
    use ctt::{
        AlphaMode, ColorSpace, Container, ConvertSettings, Format, FormatDesc, ImageRef,
        PipelineOutput, Quality, SurfaceRef, TargetFormat, TextureKind,
    };
    let img = pad_to_blocks(img);
    let srgb = matches!(usage, Usage::Color { .. });
    let (format, encoder) = match usage {
        Usage::Color { .. } => (
            Format::BC7_SRGB_BLOCK,
            Encoder::Bc7enc(Bc7encSettings {
                perceptual: true,
                ..Default::default()
            }),
        ),
        Usage::Data => (
            Format::BC7_UNORM_BLOCK,
            Encoder::Bc7enc(Bc7encSettings {
                perceptual: false,
                ..Default::default()
            }),
        ),
        Usage::Normal => (Format::BC5_UNORM_BLOCK, Encoder::Intel(Default::default())),
        Usage::Single => (Format::BC4_UNORM_BLOCK, Encoder::Intel(Default::default())),
    };
    let data: &[u8] = bytemuck::cast_slice(&img.px);
    let surface = SurfaceRef {
        data,
        width: img.w,
        height: img.h,
        depth: 1,
        stride: img.w * 4,
        slice_stride: 0,
    };
    let image = ImageRef {
        surfaces: vec![vec![surface]],
        kind: TextureKind::Texture2D,
        desc: FormatDesc {
            format: if srgb {
                Format::R8G8B8A8_SRGB
            } else {
                Format::R8G8B8A8_UNORM
            },
            color_space: if srgb {
                ColorSpace::Srgb
            } else {
                ColorSpace::Linear
            },
            alpha: AlphaMode::Straight,
        },
    };
    let out = ctt::convert(
        image,
        ConvertSettings {
            format: Some(TargetFormat::Compressed { format, encoder }),
            container: Container::Raw,
            quality: Quality::Fast,
            allow_discarding_alpha: true,
            ..Default::default()
        },
    )
    .map_err(|e| format!("ctt: {e:?}"))?;
    let PipelineOutput::Raw(raw) = out else {
        return Err("ctt: unexpected output".into());
    };
    let bytes = raw
        .surfaces
        .into_iter()
        .next()
        .and_then(|s| s.into_iter().next())
        .ok_or("ctt: no surface")?
        .data;
    let f = format_for(usage);
    let want = (img.w / 4) as usize * (img.h / 4) as usize * f.block_bytes() as usize;
    if bytes.len() != want {
        return Err(format!("ctt: {} bytes, expected {want}", bytes.len()));
    }
    Ok(bytes)
}

/// A texture compressed: its format, level 0's size, and each level's
/// blocks (largest first, no row padding).
pub struct Encoded {
    /// The format.
    pub format: TexelFormat,
    /// Level 0's width.
    pub width: u32,
    /// Level 0's height.
    pub height: u32,
    /// Each level's blocks.
    pub levels: Vec<Vec<u8>>,
}

/// A whole texture: mips made, each level compressed.
///
/// # Errors
/// The encoder's message.
pub fn encode_texture(img: &Rgba8, usage: Usage) -> Result<Encoded, String> {
    let chain = mip_chain(img, usage);
    let (width, height) = (chain[0].w, chain[0].h);
    let levels = chain
        .iter()
        .map(|l| encode_level(l, usage))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Encoded {
        format: format_for(usage),
        width,
        height,
        levels,
    })
}
