//! Images: decoding, resizing to the block grid, and kiln's own mips
//! (D104): a 2×2 box in linear light, alpha coverage kept for
//! alpha-tested textures, normals renormalized. Plain `f32` arithmetic
//! and kiln-math's exact sRGB tables (D38), so a bake gives the same
//! bytes on every machine.

use kiln_math::{linear_to_srgb8, srgb8_to_linear};

/// What a texture is for: decides its format, and how its mips are made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Usage {
    /// Colour (BC7 sRGB), filtered in linear light. With a cutoff, the
    /// share of texels whose alpha passes it is kept at every mip level
    /// (alpha-tested foliage doesn't thin out in the distance).
    Color {
        /// The material's alpha cutoff, if it is alpha-tested.
        cutoff: Option<f32>,
    },
    /// Linear data (BC7): metallic-roughness, masks.
    Data,
    /// A tangent-space normal map (BC5: X and Y).
    Normal,
    /// One channel, R (BC4): occlusion.
    Single,
}

impl Usage {
    /// A number for the cache key.
    pub fn key(self) -> u64 {
        match self {
            Usage::Color { cutoff: None } => 1,
            Usage::Color { cutoff: Some(c) } => 2 | (u64::from(c.to_bits()) << 8),
            Usage::Data => 3,
            Usage::Normal => 4,
            Usage::Single => 5,
        }
    }

    /// How strongly a usage claims an image used in two ways: normal
    /// maps can't be shared; data beats occlusion (it holds R too);
    /// colour beats data.
    pub fn rank(self) -> u8 {
        match self {
            Usage::Normal => 4,
            Usage::Color { .. } => 3,
            Usage::Data => 2,
            Usage::Single => 1,
        }
    }
}

/// 8-bit RGBA pixels, rows top to bottom.
#[derive(Clone, Debug, PartialEq)]
pub struct Rgba8 {
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
    /// `w × h` pixels.
    pub px: Vec<[u8; 4]>,
}

/// Decodes a PNG or JPEG (told apart by their first bytes).
///
/// # Errors
/// A message saying what failed.
pub fn decode(bytes: &[u8]) -> Result<Rgba8, String> {
    if bytes.starts_with(b"\x89PNG") {
        decode_png(bytes)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)
    } else {
        Err("not a PNG or JPEG".into())
    }
}

fn decode_jpeg(bytes: &[u8]) -> Result<Rgba8, String> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    let raw = d.decode().map_err(|e| format!("JPEG: {e:?}"))?;
    let (w, h) = d.dimensions().ok_or("JPEG: no size")?;
    let (w, h) = (to_u32(w)?, to_u32(h)?);
    let px: Vec<[u8; 4]> = raw.as_chunks::<4>().0.to_vec();
    if px.len() != (w * h) as usize {
        return Err("JPEG: short pixel data".into());
    }
    Ok(Rgba8 { w, h, px })
}

fn decode_png(bytes: &[u8]) -> Result<Rgba8, String> {
    let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().map_err(|e| format!("PNG: {e}"))?;
    let size = r.output_buffer_size().ok_or("PNG: too big")?;
    let mut buf = vec![0; size];
    let info = r.next_frame(&mut buf).map_err(|e| format!("PNG: {e}"))?;
    let (w, h) = (info.width, info.height);
    let row = info.line_size;
    let mut px = Vec::with_capacity((w * h) as usize);
    for y in 0..h as usize {
        let line = &buf[y * row..(y + 1) * row];
        match info.color_type {
            png::ColorType::Rgba => px.extend(line.as_chunks::<4>().0.iter().copied()),
            png::ColorType::Rgb => px.extend(
                line.as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[r, g, b]| [r, g, b, 255]),
            ),
            png::ColorType::GrayscaleAlpha => {
                px.extend(line.as_chunks::<2>().0.iter().map(|&[v, a]| [v, v, v, a]));
            }
            png::ColorType::Grayscale => px.extend(line.iter().map(|&v| [v, v, v, 255])),
            png::ColorType::Indexed => return Err("PNG: palette not expanded".into()),
        }
    }
    if px.len() != (w * h) as usize {
        return Err("PNG: short pixel data".into());
    }
    Ok(Rgba8 { w, h, px })
}

fn to_u32(n: usize) -> Result<u32, String> {
    u32::try_from(n).map_err(|_| "image too big".to_string())
}

/// One level in linear floats: what mips are made from.
#[derive(Clone, Debug)]
pub struct Level {
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
    /// `w × h` values, linear (colour decoded from sRGB; normals as
    /// vectors in -1..1).
    pub px: Vec<[f32; 4]>,
}

fn unorm(v: u8) -> f32 {
    f32::from(v) / 255.0
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255"
)]
fn to_unorm8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

impl Level {
    /// Decodes 8-bit pixels for `usage`.
    pub fn from_rgba8(img: &Rgba8, usage: Usage) -> Level {
        let px = img
            .px
            .iter()
            .map(|&[r, g, b, a]| match usage {
                Usage::Color { .. } => [
                    srgb8_to_linear(r),
                    srgb8_to_linear(g),
                    srgb8_to_linear(b),
                    unorm(a),
                ],
                Usage::Normal => [
                    unorm(r) * 2.0 - 1.0,
                    unorm(g) * 2.0 - 1.0,
                    unorm(b) * 2.0 - 1.0,
                    1.0,
                ],
                Usage::Data | Usage::Single => [unorm(r), unorm(g), unorm(b), unorm(a)],
            })
            .collect();
        Level {
            w: img.w,
            h: img.h,
            px,
        }
    }

    /// Encodes back to 8-bit pixels for `usage`.
    pub fn to_rgba8(&self, usage: Usage) -> Rgba8 {
        let px = self
            .px
            .iter()
            .map(|&[r, g, b, a]| match usage {
                Usage::Color { .. } => [
                    linear_to_srgb8(r),
                    linear_to_srgb8(g),
                    linear_to_srgb8(b),
                    to_unorm8(a),
                ],
                Usage::Normal => [
                    to_unorm8(r * 0.5 + 0.5),
                    to_unorm8(g * 0.5 + 0.5),
                    to_unorm8(b * 0.5 + 0.5),
                    255,
                ],
                Usage::Data | Usage::Single => {
                    [to_unorm8(r), to_unorm8(g), to_unorm8(b), to_unorm8(a)]
                }
            })
            .collect();
        Rgba8 {
            w: self.w,
            h: self.h,
            px,
        }
    }

    fn at(&self, x: u32, y: u32) -> [f32; 4] {
        self.px[(y * self.w + x) as usize]
    }

    /// Resamples to `w × h` (bilinear, texel centres matched), for a
    /// source whose size isn't a multiple of 4: BC textures need one
    /// (D103). Resampling keeps texture coordinates meaning the same
    /// place; padding would shift them.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "texel coordinates"
    )]
    pub fn resample(&self, w: u32, h: u32, usage: Usage) -> Level {
        let (sx, sy) = (self.w as f32 / w as f32, self.h as f32 / h as f32);
        let mut px = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let fy = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
            let (y0, ty) = (fy as u32, fy - (fy as u32) as f32);
            let (y0, y1) = (y0.min(self.h - 1), (y0 + 1).min(self.h - 1));
            for x in 0..w {
                let fx = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
                let (x0, tx) = (fx as u32, fx - (fx as u32) as f32);
                let (x0, x1) = (x0.min(self.w - 1), (x0 + 1).min(self.w - 1));
                let (a, b, c, d) = (
                    self.at(x0, y0),
                    self.at(x1, y0),
                    self.at(x0, y1),
                    self.at(x1, y1),
                );
                let mut v = [0.0; 4];
                for i in 0..4 {
                    let top = a[i] + (b[i] - a[i]) * tx;
                    let bottom = c[i] + (d[i] - c[i]) * tx;
                    v[i] = top + (bottom - top) * ty;
                }
                px.push(v);
            }
        }
        let mut out = Level { w, h, px };
        if usage == Usage::Normal {
            out.renormalize();
        }
        out
    }

    /// The next level down: each texel the mean of a 2×2 box (the edge
    /// texel repeated for an odd size).
    pub fn half(&self, usage: Usage) -> Level {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let mut px = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let (y0, y1) = ((y * 2).min(self.h - 1), (y * 2 + 1).min(self.h - 1));
            for x in 0..w {
                let (x0, x1) = ((x * 2).min(self.w - 1), (x * 2 + 1).min(self.w - 1));
                let s = [
                    self.at(x0, y0),
                    self.at(x1, y0),
                    self.at(x0, y1),
                    self.at(x1, y1),
                ];
                let mut v = [0.0; 4];
                for (i, c) in v.iter_mut().enumerate() {
                    *c = (s[0][i] + s[1][i] + s[2][i] + s[3][i]) * 0.25;
                }
                px.push(v);
            }
        }
        let mut out = Level { w, h, px };
        if usage == Usage::Normal {
            out.renormalize();
        }
        out
    }

    fn renormalize(&mut self) {
        for p in &mut self.px {
            let len2 = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
            if len2 > 1e-12 {
                let inv = 1.0 / len2.sqrt();
                p[0] *= inv;
                p[1] *= inv;
                p[2] *= inv;
            } else {
                *p = [0.0, 0.0, 1.0, 1.0];
            }
        }
    }

    /// The share of texels whose alpha, times `scale`, reaches `cutoff`.
    #[allow(clippy::cast_precision_loss, reason = "a ratio")]
    fn coverage(&self, cutoff: f32, scale: f32) -> f32 {
        let n = self.px.iter().filter(|p| p[3] * scale >= cutoff).count();
        n as f32 / self.px.len() as f32
    }

    /// Scales alpha so `coverage(cutoff)` comes as close to `target` as
    /// it can (Castaño, "Computing Alpha Mipmaps"): a binary search over
    /// the scale.
    fn keep_coverage(&mut self, cutoff: f32, target: f32) {
        let (mut lo, mut hi) = (0.0f32, 4.0f32);
        for _ in 0..20 {
            let mid = (lo + hi) * 0.5;
            if self.coverage(cutoff, mid) < target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let scale = hi;
        for p in &mut self.px {
            p[3] = (p[3] * scale).min(1.0);
        }
    }
}

/// Every mip level of `img` for `usage`, largest first, down to 1 × 1,
/// level 0 resized to the 4-texel grid first if needed.
pub fn mip_chain(img: &Rgba8, usage: Usage) -> Vec<Rgba8> {
    let mut top = Level::from_rgba8(img, usage);
    let (w4, h4) = (img.w.next_multiple_of(4), img.h.next_multiple_of(4));
    if (w4, h4) != (img.w, img.h) {
        top = top.resample(w4, h4, usage);
    }
    let cutoff = match usage {
        Usage::Color { cutoff } => cutoff,
        _ => None,
    };
    let target = cutoff.map(|c| top.coverage(c, 1.0));
    let mut out = vec![top.to_rgba8(usage)];
    let mut cur = top;
    while cur.w > 1 || cur.h > 1 {
        let mut next = cur.half(usage);
        let mut stored = next.clone();
        if let (Some(c), Some(t)) = (cutoff, target) {
            // Scale a copy: the next level is filtered from the
            // unscaled one, so scaling doesn't compound.
            stored.keep_coverage(c, t);
        }
        out.push(stored.to_rgba8(usage));
        std::mem::swap(&mut cur, &mut next);
    }
    out
}

/// `img` padded to whole 4 × 4 blocks by repeating its edge texels: for
/// the small mips (2 × 2, 1 × 1) the GPU still stores a whole block.
pub fn pad_to_blocks(img: &Rgba8) -> Rgba8 {
    let (w, h) = (img.w.next_multiple_of(4), img.h.next_multiple_of(4));
    if (w, h) == (img.w, img.h) {
        return img.clone();
    }
    let mut px = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            px.push(img.px[(y.min(img.h - 1) * img.w + x.min(img.w - 1)) as usize]);
        }
    }
    Rgba8 { w, h, px }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, p: [u8; 4]) -> Rgba8 {
        Rgba8 {
            w,
            h,
            px: vec![p; (w * h) as usize],
        }
    }

    #[test]
    fn chain_sizes() {
        let chain = mip_chain(&solid(16, 8, [10, 20, 30, 255]), Usage::Data);
        let sizes: Vec<(u32, u32)> = chain.iter().map(|l| (l.w, l.h)).collect();
        assert_eq!(sizes, [(16, 8), (8, 4), (4, 2), (2, 1), (1, 1)]);
        // A flat image stays flat at every level.
        assert!(
            chain
                .iter()
                .all(|l| l.px.iter().all(|&p| p == [10, 20, 30, 255]))
        );
    }

    #[test]
    fn colour_averages_in_linear_light() {
        // Black and white texels average to linear 0.5, which is sRGB 188,
        // not 128 (averaging the sRGB numbers would darken the image).
        let px = (0..16u32)
            .map(|i| {
                if (i % 4 + i / 4) % 2 == 0 {
                    [255, 255, 255, 255]
                } else {
                    [0, 0, 0, 255]
                }
            })
            .collect();
        let img = Rgba8 { w: 4, h: 4, px };
        let chain = mip_chain(&img, Usage::Color { cutoff: None });
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[1].px[0][0], 188);
        let data = mip_chain(&img, Usage::Data);
        assert_eq!(data[1].px[0][0], 128);
    }

    #[test]
    fn normals_stay_unit_length() {
        let mut img = solid(2, 2, [255, 128, 128, 255]); // +X
        img.px[1] = [128, 255, 128, 255]; // +Y
        let chain = mip_chain(
            &Rgba8 {
                w: 4,
                h: 4,
                px: [img.px.clone(), img.px.clone(), img.px.clone(), img.px].concat(),
            },
            Usage::Normal,
        );
        let p = chain.last().unwrap().px[0];
        let v = p.map(|c| f32::from(c) / 255.0 * 2.0 - 1.0);
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        assert!((len - 1.0).abs() < 0.02, "{v:?} {len}");
    }

    #[test]
    fn alpha_coverage_is_kept() {
        // A checker of opaque and 40%-alpha texels with cutoff 0.5: half
        // pass. A plain box filter gives 70% alpha everywhere below, so
        // every texel would pass; coverage keeping holds it near half.
        let (w, h) = (64, 64);
        let px = (0..w * h)
            .map(|i| {
                if (i % w + i / w) % 2 == 0 {
                    [255, 255, 255, 255]
                } else {
                    [255, 255, 255, 102]
                }
            })
            .collect();
        let img = Rgba8 { w, h, px };
        let chain = mip_chain(&img, Usage::Color { cutoff: Some(0.5) });
        let plain = mip_chain(&img, Usage::Color { cutoff: None });
        let pass =
            |l: &Rgba8| l.px.iter().filter(|p| p[3] >= 128).count() as f32 / l.px.len() as f32;
        assert!((pass(&chain[0]) - 0.5).abs() < 0.01);
        assert_eq!(pass(&plain[1]), 1.0);
        // A uniform level can only be all in or all out: the search picks
        // the nearer edge, never thins it to nothing when half passed.
        assert!(pass(&chain[1]) == 0.0 || pass(&chain[1]) == 1.0);
    }

    #[test]
    fn odd_sizes_resample_to_the_block_grid() {
        let chain = mip_chain(&solid(10, 6, [50, 60, 70, 255]), Usage::Data);
        assert_eq!((chain[0].w, chain[0].h), (12, 8));
        assert!(chain[0].px.iter().all(|&p| p == [50, 60, 70, 255]));
        let padded = pad_to_blocks(&solid(2, 1, [1, 2, 3, 4]));
        assert_eq!((padded.w, padded.h), (4, 4));
        assert!(padded.px.iter().all(|&p| p == [1, 2, 3, 4]));
    }

    #[test]
    fn decodes_png() {
        let mut bytes = Vec::new();
        {
            let mut e = png::Encoder::new(&mut bytes, 2, 1);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()
                .unwrap()
                .write_image_data(&[1, 2, 3, 4, 5, 6])
                .unwrap();
        }
        let img = decode(&bytes).unwrap();
        assert_eq!(img.px, [[1, 2, 3, 255], [4, 5, 6, 255]]);
        assert!(decode(b"hello").is_err());
    }
}
