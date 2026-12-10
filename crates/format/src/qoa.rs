//! QOA, "the Quite OK Audio format" (<https://qoaformat.org>): kiln's
//! codec for long sounds (music, ambience loops; D126).
//!
//! Each channel is predicted by a 4-tap sign-sign LMS filter, and the
//! prediction's error is sent as 3 bits a sample with one of 16 scale
//! factors per *slice* of 20 samples: a slice is one `u64` (4 bits of
//! scale factor, 20 × 3 bits of residuals). 256 slices make a *frame*
//! (5,120 samples), and each frame starts with every channel's filter
//! state, so playback can jump to any frame. 3.2 bits a sample: a fifth
//! of 16-bit PCM.
//!
//! The decoding rules here are QOA's, bit for bit: the research checked
//! this code's files against the `qoaudio` crate, sample for sample
//! (D126). The container is kiln's own ([`crate::sound`]): slices and
//! filter states in their own sections, the states kept as `i32`s.
//!
//! - [`encode`] is the baker's (it tries all 16 scale factors for each
//!   slice; it allocates).
//! - [`decode_slice`] is the audio thread's: 2–3 ns a sample, no
//!   allocation, and wrapping arithmetic so a damaged file makes noise,
//!   never a panic.

use bytemuck::{Pod, Zeroable};

/// Samples in one slice.
pub const SLICE_LEN: usize = 20;
/// Slices in one frame.
pub const SLICES_PER_FRAME: usize = 256;
/// Samples (per channel) in one frame: 5,120.
pub const FRAME_LEN: usize = SLICE_LEN * SLICES_PER_FRAME;

/// Residual (scaled, clamped to -8..=8) → its 3-bit code.
const QUANT: [i32; 17] = [7, 7, 7, 5, 5, 3, 3, 1, 0, 0, 2, 2, 4, 4, 6, 6, 6];
/// The 16 scale factors: `round((sf + 1) ^ 2.75)`.
const SCALE: [i32; 16] = [
    1, 7, 21, 45, 84, 138, 211, 304, 421, 562, 731, 928, 1157, 1419, 1715, 2048,
];
/// `65536 / SCALE`, rounded: division by a scale factor as a multiply.
const RECIPROCAL: [i32; 16] = [
    65536, 9363, 3121, 1457, 781, 475, 311, 216, 156, 117, 90, 71, 57, 47, 39, 32,
];

/// Each scale factor's 8 residual values: `round(sf × {0.75, -0.75, 2.5,
/// -2.5, 4.5, -4.5, 7, -7})`, halves rounded away from zero, as QOA's
/// specification gives them.
pub static DEQUANT: [[i32; 8]; 16] = {
    let mut t = [[0; 8]; 16];
    let mut s = 0;
    while s < 16 {
        let sf = SCALE[s];
        let a = (sf * 3 + 2) / 4;
        let b = (sf * 5 + 1) / 2;
        let c = (sf * 9 + 1) / 2;
        let d = sf * 7;
        t[s] = [a, -a, b, -b, c, -c, d, -d];
        s += 1;
    }
    t
};

/// One channel's prediction filter: the last four samples and their
/// weights. A baked QOA sound stores one per channel at the start of each
/// frame.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct QoaState {
    /// The last four samples, oldest first.
    pub history: [i32; 4],
    /// Their weights, in 1/8192ths.
    pub weights: [i32; 4],
}

const _: () = assert!(size_of::<QoaState>() == 32);

impl Default for QoaState {
    /// QOA's starting state: no history, weights `[0, 0, -1/4, 1/2]`
    /// (in 1/8192ths).
    fn default() -> QoaState {
        QoaState {
            history: [0; 4],
            weights: [0, 0, -(1 << 13), 1 << 14],
        }
    }
}

impl QoaState {
    /// The filter's guess at the next sample.
    #[inline(always)]
    #[must_use]
    pub fn predict(&self) -> i32 {
        let (h, w) = (&self.history, &self.weights);
        w[0].wrapping_mul(h[0])
            .wrapping_add(w[1].wrapping_mul(h[1]))
            .wrapping_add(w[2].wrapping_mul(h[2]))
            .wrapping_add(w[3].wrapping_mul(h[3]))
            >> 13
    }

    /// Learns from a decoded `sample` whose residual was `residual`.
    #[inline(always)]
    pub fn update(&mut self, sample: i32, residual: i32) {
        let delta = residual >> 4;
        for (w, &h) in self.weights.iter_mut().zip(&self.history) {
            *w = w.wrapping_add(if h < 0 { -delta } else { delta });
        }
        self.history = [self.history[1], self.history[2], self.history[3], sample];
    }
}

/// `v / SCALE[sf]` rounded away from zero, as QOA's reference does it.
#[inline(always)]
fn divide(v: i32, sf: usize) -> i32 {
    let n = (v * RECIPROCAL[sf] + (1 << 15)) >> 16;
    n + (i32::from(v > 0) - i32::from(v < 0)) - (i32::from(n > 0) - i32::from(n < 0))
}

#[inline(always)]
fn clamp16(v: i32) -> i32 {
    v.clamp(-32768, 32767)
}

/// Decodes one slice of one channel: `n` samples (20, fewer only in a
/// sound's last slice) written to `out[0]`, `out[stride]`, ... Advances
/// `state`.
///
/// # Panics
/// If `out` is shorter than `(n - 1) * stride + 1`.
#[inline(always)]
pub fn decode_slice(slice: u64, state: &mut QoaState, out: &mut [i16], stride: usize, n: usize) {
    #[allow(clippy::cast_possible_truncation, reason = "the top 4 bits")]
    let deq = &DEQUANT[(slice >> 60) as usize];
    let mut bits = slice << 4;
    for i in 0..n {
        let p = state.predict();
        #[allow(clippy::cast_possible_truncation, reason = "the top 3 bits")]
        let dq = deq[(bits >> 61) as usize];
        let s = clamp16(p.wrapping_add(dq));
        #[allow(clippy::cast_possible_truncation, reason = "clamped to 16 bits")]
        {
            out[i * stride] = s as i16;
        }
        bits <<= 3;
        state.update(s, dq);
    }
}

/// An encoded sound: [`QoaState`]s (one per channel per frame) and slices
/// (per frame, slice by slice, the channels' slices side by side).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Encoded {
    /// The filters at the start of each frame: `frame * channels + c`.
    pub states: Vec<QoaState>,
    /// Every slice: in frame `f`, slice `s` of channel `c` is at
    /// `f * 256 * channels + s * channels + c`.
    pub slices: Vec<u64>,
}

/// How many slices a sound of `frames` samples a channel has, per
/// channel.
#[must_use]
pub const fn slice_count(frames: usize) -> usize {
    frames.div_ceil(SLICE_LEN)
}

/// How many QOA frames a sound of `frames` samples a channel has.
#[must_use]
pub const fn frame_count(frames: usize) -> usize {
    frames.div_ceil(FRAME_LEN)
}

/// Encodes interleaved 16-bit samples (`channels` of them per frame).
/// Each slice tries all 16 scale factors and keeps the one with the
/// least error (starting from the last slice's, as QOA's reference does,
/// so that the search can stop early). Large filter weights are
/// penalized, as in the reference encoder, so they can't grow until
/// the prediction overflows.
///
/// # Panics
/// If `channels` is 0 or `pcm` isn't a whole number of frames.
#[must_use]
pub fn encode(pcm: &[i16], channels: usize) -> Encoded {
    assert!(channels > 0 && pcm.len().is_multiple_of(channels));
    let frames = pcm.len() / channels;
    let mut lms = vec![QoaState::default(); channels];
    let mut prev_sf = vec![0usize; channels];
    let mut out = Encoded {
        states: Vec::with_capacity(frame_count(frames) * channels),
        slices: Vec::with_capacity(slice_count(frames) * channels),
    };
    let mut f0 = 0;
    while f0 < frames {
        let len = FRAME_LEN.min(frames - f0);
        out.states.extend_from_slice(&lms);
        let mut s0 = f0;
        while s0 < f0 + len {
            let n = SLICE_LEN.min(f0 + len - s0);
            for c in 0..channels {
                let mut best_rank = u64::MAX;
                let mut best = (0u64, lms[c], 0usize);
                for k in 0..16 {
                    let sf = (k + prev_sf[c]) % 16;
                    let mut l = lms[c];
                    let mut slice = sf as u64;
                    let mut rank = 0u64;
                    for i in 0..n {
                        let sample = i32::from(pcm[(s0 + i) * channels + c]);
                        let p = l.predict();
                        let r = sample - p;
                        #[allow(clippy::cast_sign_loss, reason = "clamped to -8..=8 first")]
                        let q = QUANT[(divide(r, sf).clamp(-8, 8) + 8) as usize];
                        #[allow(clippy::cast_sign_loss, reason = "a 3-bit code")]
                        let dq = DEQUANT[sf][q as usize];
                        let rec = clamp16(p + dq);
                        let w = &l.weights;
                        let squares: i64 = w.iter().map(|&x| i64::from(x) * i64::from(x)).sum();
                        let penalty = ((squares >> 18) - 0x8ff).max(0);
                        let e = i64::from(sample - rec);
                        #[allow(clippy::cast_sign_loss, reason = "squares")]
                        {
                            rank = rank.saturating_add((e * e) as u64 + (penalty * penalty) as u64);
                        }
                        if rank > best_rank {
                            break;
                        }
                        l.update(rec, dq);
                        #[allow(clippy::cast_sign_loss, reason = "a 3-bit code")]
                        {
                            slice = (slice << 3) | q as u64;
                        }
                    }
                    if rank < best_rank {
                        best_rank = rank;
                        best = (slice, l, sf);
                    }
                }
                let (slice, l, sf) = best;
                prev_sf[c] = sf;
                lms[c] = l;
                // A short last slice is padded with zero codes.
                out.slices.push(slice << ((SLICE_LEN - n) * 3));
            }
            s0 += n;
        }
        f0 += len;
    }
    out
}

/// Decodes a whole [`Encoded`] sound of `frames` samples a channel into
/// interleaved samples (for tests and tools; the audio thread decodes
/// slice by slice).
///
/// # Panics
/// If the states or slices are fewer than `frames` needs.
#[must_use]
pub fn decode(enc: &Encoded, channels: usize, frames: usize) -> Vec<i16> {
    let mut out = vec![0i16; frames * channels];
    let mut slice = 0;
    for f in 0..frame_count(frames) {
        let mut lms: Vec<QoaState> = enc.states[f * channels..(f + 1) * channels].to_vec();
        let start = f * FRAME_LEN;
        let end = (start + FRAME_LEN).min(frames);
        let mut s0 = start;
        while s0 < end {
            let n = SLICE_LEN.min(end - s0);
            for (c, l) in lms.iter_mut().enumerate() {
                decode_slice(
                    enc.slices[slice],
                    l,
                    &mut out[s0 * channels + c..],
                    channels,
                    n,
                );
                slice += 1;
            }
            s0 += n;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    fn tone(frames: usize, channels: usize, seed: u64) -> Vec<i16> {
        let mut rng = Rng::new(seed);
        let mut v = Vec::with_capacity(frames * channels);
        let (mut a, mut b) = (0.0f32, 0.0f32);
        for i in 0..frames {
            // A chirp plus noise: something with both tone and texture.
            #[allow(clippy::cast_precision_loss, reason = "test signal")]
            let t = i as f32 / 48_000.0;
            let (s, _) = kiln_math::sin_cos(t * (400.0 + 2_000.0 * t) * std::f32::consts::TAU);
            a = 0.9 * a + 0.1 * (rng.next_f32() - 0.5);
            b = 0.5 * b + 0.5 * a;
            for c in 0..channels {
                let x = if c == 0 { s * 0.6 + a } else { s * 0.3 - b };
                #[allow(clippy::cast_possible_truncation, reason = "in range")]
                v.push((x.clamp(-1.0, 1.0) * 30_000.0) as i16);
            }
        }
        v
    }

    /// Signal power over error power (25 dB is a ratio of 316).
    fn snr(a: &[i16], b: &[i16]) -> f64 {
        let (mut s, mut e) = (0f64, 0f64);
        for (&x, &y) in a.iter().zip(b) {
            s += f64::from(x) * f64::from(x);
            let d = f64::from(x) - f64::from(y);
            e += d * d;
        }
        s / e.max(1.0)
    }

    #[test]
    fn dequant_table_matches_the_specification() {
        assert_eq!(DEQUANT[0], [1, -1, 3, -3, 5, -5, 7, -7]);
        assert_eq!(
            DEQUANT[15],
            [1536, -1536, 5120, -5120, 9216, -9216, 14336, -14336]
        );
        assert_eq!(DEQUANT[1], [5, -5, 18, -18, 32, -32, 49, -49]);
    }

    #[test]
    fn round_trip_is_close_mono_and_stereo() {
        for channels in [1, 2] {
            // Not a whole number of frames or slices: the short tails.
            let frames = FRAME_LEN * 2 + 1_013;
            let pcm = tone(frames, channels, 7);
            let enc = encode(&pcm, channels);
            assert_eq!(enc.states.len(), 3 * channels);
            assert_eq!(enc.slices.len(), slice_count(frames) * channels);
            let back = decode(&enc, channels, frames);
            let snr = snr(&pcm, &back);
            assert!(snr > 316.0, "{channels} channels: signal/error {snr:.0}");
        }
    }

    #[test]
    fn silence_stays_nearly_silent() {
        // QOA's smallest step is ±1 (0.75 rounded), so silence comes back
        // as a 1-bit dither, never louder.
        let pcm = vec![0i16; 3_000];
        let enc = encode(&pcm, 1);
        let worst = decode(&enc, 1, 3_000)
            .iter()
            .map(|s| s.unsigned_abs())
            .max();
        assert!(worst <= Some(2), "{worst:?}");
    }

    #[test]
    fn garbage_slices_decode_without_panicking() {
        let mut rng = Rng::new(3);
        let mut state = QoaState {
            history: [i32::MAX, i32::MIN, 7, -7],
            weights: [i32::MAX, i32::MIN, i32::MAX, 1],
        };
        let mut out = [0i16; 20];
        for _ in 0..1_000 {
            decode_slice(rng.next_u64(), &mut state, &mut out, 1, 20);
        }
    }
}
