//! [`StateHasher`]: the per-tick hash of a game's simulation state (D59).

use kiln_math::{Mat4, Quat, Vec2, Vec3, Vec4};
use xxhash_rust::xxh3::{Xxh3, xxh3_64};

/// Bytes gathered before they go to XXH3 in one call.
const BLOCK: usize = 512;

/// The one NaN every NaN is hashed as.
const CANONICAL_NAN: u32 = 0x7FC0_0000;

/// A float's bits for hashing: `-0.0` as `+0.0`, every NaN as one NaN.
///
/// Branch-free, so slices of floats vectorize: `x + 0.0` turns `-0.0`
/// into `+0.0` and leaves every other number alone (D59).
#[inline]
fn canonical(x: f32) -> u32 {
    let y = x + 0.0;
    if y.is_nan() {
        CANONICAL_NAN
    } else {
        y.to_bits()
    }
}

/// Hashes a game's simulation state, once a tick, so a replay can find
/// the first tick that played out differently (D59).
///
/// Like `std::hash::Hasher`, but with a fixed algorithm (XXH3-64) whose
/// results never change between Rust versions or platforms: recorded
/// hashes stay valid. Values go into a 512-byte buffer and full buffers
/// to XXH3, so writing costs a store, and slices are hashed in bulk.
///
/// The hash is of the bytes written, in order: writing a slice gives the
/// same hash as writing its values one by one. Integers are written
/// little-endian. Floats are written with `-0.0` as `+0.0` and every NaN
/// as one NaN: neither difference is a real divergence (Rust leaves NaN
/// bits unspecified, and `f32::min` / `max` may return either zero, D61).
///
/// ```
/// use kiln_replay::StateHasher;
/// use kiln_math::Vec3;
///
/// let mut h = StateHasher::new();
/// h.write_vec3(Vec3::new(1.0, 2.0, 3.0));
/// h.write_u32(7);
/// let a = h.finish();
///
/// h.reset();
/// h.write_f32s(&[1.0, 2.0, 3.0]);
/// h.write_u32(7);
/// assert_eq!(h.finish(), a);
/// ```
#[derive(Clone)]
pub struct StateHasher {
    xxh: Xxh3,
    buf: [u8; BLOCK],
    len: usize,
    /// Bytes already passed to XXH3.
    flushed: u64,
}

impl std::fmt::Debug for StateHasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateHasher")
            .field("written", &self.bytes_written())
            .finish_non_exhaustive()
    }
}

impl Default for StateHasher {
    fn default() -> StateHasher {
        StateHasher::new()
    }
}

impl StateHasher {
    /// An empty hasher.
    #[must_use]
    pub fn new() -> StateHasher {
        StateHasher {
            xxh: Xxh3::new(),
            buf: [0; BLOCK],
            len: 0,
            flushed: 0,
        }
    }

    /// Empties it, to hash something new.
    pub fn reset(&mut self) {
        if self.flushed != 0 {
            self.xxh.reset();
        }
        self.len = 0;
        self.flushed = 0;
    }

    /// Bytes written since the last reset. 0 means the game hashed
    /// nothing, and a replay can't check for divergence.
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.flushed + self.len as u64
    }

    /// The hash of everything written since the last reset (XXH3-64 of
    /// the bytes). Writing more afterwards carries on from here.
    #[must_use]
    pub fn finish(&self) -> u64 {
        if self.flushed == 0 {
            // Up to 512 bytes, all still in the buffer: one call, no copy
            // of XXH3's streaming state (the same result, D59).
            return xxh3_64(&self.buf[..self.len]);
        }
        let mut x = self.xxh.clone();
        x.update(&self.buf[..self.len]);
        x.digest()
    }

    /// Passes the buffer to XXH3.
    /// Out of line: it runs once per 512 bytes, and keeping it out keeps
    /// each write a few instructions (7.3 against 7.6 µs for 16,000).
    #[inline(never)]
    fn flush(&mut self) {
        self.xxh.update(&self.buf[..self.len]);
        self.flushed += self.len as u64;
        self.len = 0;
    }

    #[inline(always)]
    fn put<const N: usize>(&mut self, bytes: [u8; N]) {
        if self.len > BLOCK - N {
            self.flush();
        }
        if let Some(dst) = self.buf.get_mut(self.len..self.len + N) {
            dst.copy_from_slice(&bytes);
            self.len += N;
        }
    }

    /// Hashes one byte.
    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.put([v]);
    }

    /// Hashes a `bool` as one byte, 0 or 1.
    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.put([u8::from(v)]);
    }

    /// Hashes a `u16`.
    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.put(v.to_le_bytes());
    }

    /// Hashes a `u32`.
    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.put(v.to_le_bytes());
    }

    /// Hashes an `i32`.
    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.put(v.to_le_bytes());
    }

    /// Hashes a `u64`.
    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.put(v.to_le_bytes());
    }

    /// Hashes an `i64`.
    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        self.put(v.to_le_bytes());
    }

    /// Hashes a `usize` as a `u64`, so 32- and 64-bit machines agree.
    #[inline]
    pub fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    /// Hashes an `f32` (`-0.0` as `+0.0`, every NaN as one NaN).
    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.put(canonical(v).to_le_bytes());
    }

    /// Hashes a [`Vec2`]'s two floats.
    #[inline]
    pub fn write_vec2(&mut self, v: Vec2) {
        self.write_f32s(&[v.x, v.y]);
    }

    /// Hashes a [`Vec3`]'s three floats.
    #[inline]
    pub fn write_vec3(&mut self, v: Vec3) {
        self.write_f32s(&[v.x, v.y, v.z]);
    }

    /// Hashes a [`Vec4`]'s four floats.
    #[inline]
    pub fn write_vec4(&mut self, v: Vec4) {
        self.write_f32s(&[v.x, v.y, v.z, v.w]);
    }

    /// Hashes a [`Quat`]'s four floats (x, y, z, w).
    #[inline]
    pub fn write_quat(&mut self, q: Quat) {
        self.write_f32s(&[q.x, q.y, q.z, q.w]);
    }

    /// Hashes a [`Mat4`]'s sixteen floats, column by column.
    pub fn write_mat4(&mut self, m: &Mat4) {
        for c in &m.cols {
            self.write_vec4(*c);
        }
    }

    /// Hashes a slice of floats, in bulk: the fast way to hash a column
    /// of a structure of arrays (1.7 µs for 64 KB, D59).
    pub fn write_f32s(&mut self, xs: &[f32]) {
        // A short slice that fits (a struct's fields): one straight copy,
        // no loop around it (D90, P1).
        if let Some(dst) = self.buf.get_mut(self.len..self.len + 4 * xs.len()) {
            for (d, &x) in dst.as_chunks_mut::<4>().0.iter_mut().zip(xs) {
                *d = canonical(x).to_le_bytes();
            }
            self.len += 4 * xs.len();
            return;
        }
        let mut xs = xs;
        while !xs.is_empty() {
            if self.len + 4 > BLOCK {
                self.flush();
            }
            let fit = ((BLOCK - self.len) / 4).min(xs.len());
            let (now, rest) = xs.split_at(fit);
            let dst = &mut self.buf[self.len..self.len + 4 * fit];
            for (d, &x) in dst.as_chunks_mut::<4>().0.iter_mut().zip(now) {
                *d = canonical(x).to_le_bytes();
            }
            self.len += 4 * fit;
            xs = rest;
        }
    }

    /// Hashes a slice of `u32`s, in bulk.
    pub fn write_u32s(&mut self, xs: &[u32]) {
        let mut xs = xs;
        while !xs.is_empty() {
            if self.len + 4 > BLOCK {
                self.flush();
            }
            let fit = ((BLOCK - self.len) / 4).min(xs.len());
            let (now, rest) = xs.split_at(fit);
            let dst = &mut self.buf[self.len..self.len + 4 * fit];
            for (d, &x) in dst.as_chunks_mut::<4>().0.iter_mut().zip(now) {
                *d = x.to_le_bytes();
            }
            self.len += 4 * fit;
            xs = rest;
        }
    }

    /// Hashes raw bytes, in bulk.
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        if self.len + bytes.len() <= BLOCK {
            self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
        } else {
            self.flush();
            self.xxh.update(bytes);
            self.flushed += bytes.len() as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    /// The hash is XXH3-64 of the bytes written, whatever the buffering.
    #[test]
    fn hash_is_xxh3_of_the_bytes() {
        let mut h = StateHasher::new();
        assert_eq!(h.finish(), xxh3_64(&[]));
        let mut bytes = Vec::new();
        for i in 0..1000u32 {
            h.write_u32(i * 7);
            bytes.extend_from_slice(&(i * 7).to_le_bytes());
            h.write_u8(3);
            bytes.push(3);
        }
        assert_eq!(h.bytes_written(), bytes.len() as u64);
        assert_eq!(h.finish(), xxh3_64(&bytes));
    }

    /// The output bits are fixed forever: recorded hashes depend on them.
    /// If this fails, the hash changed, and every recorded replay with it.
    #[test]
    fn golden_hashes() {
        let mut h = StateHasher::new();
        assert_eq!(h.finish(), 0x2d06_8005_38d3_94c2);
        h.write_u64(0x0123_4567_89ab_cdef);
        h.write_f32(1.5);
        h.write_bool(true);
        assert_eq!(h.finish(), GOLDEN_SMALL);
        let xs: Vec<f32> = (0..10_000u16)
            .map(|i| f32::from(i) * 0.25 - 100.0)
            .collect();
        h.reset();
        h.write_f32s(&xs);
        assert_eq!(h.finish(), GOLDEN_SLICE);
    }
    const GOLDEN_SMALL: u64 = 0x2330_f8cb_0149_200b;
    const GOLDEN_SLICE: u64 = 0xcbb8_9e6b_b831_767f;

    #[test]
    fn signed_zeros_and_nans_hash_alike() {
        let one = |x: f32| {
            let mut h = StateHasher::new();
            h.write_f32(x);
            h.finish()
        };
        assert_eq!(one(0.0), one(-0.0));
        assert_eq!(one(f32::NAN), one(-f32::NAN));
        assert_eq!(one(f32::NAN), one(f32::from_bits(0x7F80_0001)));
        assert_ne!(one(1.0), one(-1.0));
        assert_ne!(one(f32::INFINITY), one(f32::NEG_INFINITY));
        assert_ne!(one(f32::from_bits(1)), one(0.0), "denormals count");
    }

    /// Random values written as slices, singly, or as vectors, split at
    /// random points: always the same hash. 200 seeds.
    #[test]
    fn how_values_are_written_never_matters() {
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let n = rng.below(700) as usize;
            let xs: Vec<f32> = (0..n).map(|_| f32::from_bits(rng.next_u32())).collect();
            let us: Vec<u32> = xs.iter().map(|x| canonical(*x)).collect();
            let mut whole = StateHasher::new();
            whole.write_f32s(&xs);
            let mut single = StateHasher::new();
            for &x in &xs {
                single.write_f32(x);
            }
            let mut pieces = StateHasher::new();
            let mut rest = &xs[..];
            while !rest.is_empty() {
                let k = (rng.below(40) as usize).min(rest.len());
                pieces.write_f32s(&rest[..k]);
                rest = &rest[k..];
            }
            let mut ints = StateHasher::new();
            ints.write_u32s(&us);
            let mut bytes = StateHasher::new();
            let raw: Vec<u8> = us.iter().flat_map(|u| u.to_le_bytes()).collect();
            bytes.write_bytes(&raw);
            let want = xxh3_64(&raw);
            for h in [&whole, &single, &pieces, &ints, &bytes] {
                assert_eq!(h.finish(), want, "seed {seed}");
                assert_eq!(h.bytes_written(), raw.len() as u64);
            }
        }
    }

    #[test]
    fn finish_does_not_end_the_hash() {
        let mut h = StateHasher::new();
        h.write_u32(1);
        let _ = h.finish();
        h.write_u32(2);
        let mut g = StateHasher::new();
        g.write_u32(1);
        g.write_u32(2);
        assert_eq!(h.finish(), g.finish());
        h.reset();
        assert_eq!(h.finish(), StateHasher::new().finish());
        assert_eq!(h.bytes_written(), 0);
    }

    #[test]
    fn one_bit_anywhere_changes_the_hash() {
        let xs: Vec<f32> = (0..2000u16).map(|i| f32::from(i) + 0.5).collect();
        let hash = |xs: &[f32]| {
            let mut h = StateHasher::new();
            h.write_f32s(xs);
            h.finish()
        };
        let base = hash(&xs);
        for i in (0..xs.len()).step_by(13) {
            for bit in [0, 11, 22, 30] {
                let mut k = xs.clone();
                k[i] = f32::from_bits(k[i].to_bits() ^ (1 << bit));
                assert_ne!(hash(&k), base, "value {i} bit {bit}");
            }
        }
    }
}
