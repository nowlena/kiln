//! Converting the whole mix to a device's rate, for a device that won't
//! take 48 kHz (D127): one 32-tap windowed sinc, 512 phases with linear
//! steps between them. 82 dB or better up to 12 kHz in the research, at
//! ~15 ns a sample whatever the voice count. Windows and ALSA's default
//! device convert for us, so this runs only where neither does.

use crate::Mixer;

const TAPS: usize = 32;
const PHASES: usize = 512;
/// Frames the mixer makes per pull.
const CHUNK: usize = 256;

#[derive(Debug)]
pub(crate) struct Resampler {
    /// `PHASES + 1` rows of `TAPS` coefficients.
    table: Vec<f32>,
    /// 32.32 input frames per output frame.
    step: u64,
    /// 32.32 position of the next output frame, from `fifo`'s first frame.
    pos: u64,
    /// Mixed 48 kHz stereo frames not yet used up.
    fifo: Vec<f32>,
    len: usize,
}

impl Resampler {
    /// A converter from 48 kHz to `rate`.
    pub(crate) fn new(rate: u32) -> Resampler {
        let from = f64::from(kiln_format::sound::MIX_RATE);
        let to = f64::from(rate.max(1));
        // Below both Nyquists, with room for the filter's slope.
        #[allow(clippy::cast_possible_truncation, reason = "a ratio")]
        let cutoff = (0.9 * (to / from).min(1.0)) as f32;
        let mut table = vec![0f32; (PHASES + 1) * TAPS];
        for p in 0..=PHASES {
            #[allow(clippy::cast_precision_loss, reason = "small numbers")]
            let frac = p as f32 / PHASES as f32;
            let row = &mut table[p * TAPS..(p + 1) * TAPS];
            let mut sum = 0.0;
            for (k, c) in row.iter_mut().enumerate() {
                #[allow(clippy::cast_precision_loss, reason = "small numbers")]
                let x = k as f32 - (TAPS / 2 - 1) as f32 - frac;
                let pi = std::f32::consts::PI;
                let sinc = if x.abs() < 1e-6 {
                    cutoff
                } else {
                    kiln_math::sin_cos(pi * cutoff * x).0 / (pi * x)
                };
                // Blackman over the taps.
                #[allow(clippy::cast_precision_loss, reason = "small numbers")]
                let n = (x + (TAPS / 2) as f32) / TAPS as f32;
                let w = 0.42 - 0.5 * kiln_math::sin_cos(2.0 * pi * n).1
                    + 0.08 * kiln_math::sin_cos(4.0 * pi * n).1;
                *c = sinc * w;
                sum += *c;
            }
            for c in row.iter_mut() {
                *c /= sum;
            }
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a ratio"
        )]
        let step = (from / to * 4_294_967_296.0) as u64;
        Resampler {
            table,
            step,
            pos: 0,
            fifo: vec![0.0; (CHUNK + 2 * TAPS) * 2],
            // Starts with the filter's history: silence.
            len: TAPS,
        }
    }

    /// Fills `out` (stereo frames at the device's rate), pulling mixed
    /// frames from `mixer` as needed; `now` goes with the first pull.
    pub(crate) fn process(&mut self, out: &mut [f32], mixer: &mut Mixer, mut now: Option<u64>) {
        for o in out.as_chunks_mut::<2>().0 {
            #[allow(clippy::cast_possible_truncation, reason = "inside the fifo")]
            let mut i = (self.pos >> 32) as usize;
            if i + TAPS > self.len {
                // Drop what is used up, then mix more.
                self.fifo.copy_within(i * 2..self.len * 2, 0);
                self.len -= i;
                self.pos -= (i as u64) << 32;
                i = 0;
                let len = self.len;
                mixer.mix(&mut self.fifo[len * 2..(len + CHUNK) * 2], now.take());
                self.len += CHUNK;
            }
            let ph = (self.pos & 0xffff_ffff) * PHASES as u64;
            #[allow(clippy::cast_possible_truncation, reason = "under PHASES")]
            let p = (ph >> 32) as usize;
            #[allow(clippy::cast_precision_loss, reason = "a fraction")]
            let f = (ph & 0xffff_ffff) as f32 / 4_294_967_296.0;
            let a = &self.table[p * TAPS..(p + 1) * TAPS];
            let b = &self.table[(p + 1) * TAPS..(p + 2) * TAPS];
            let s = &self.fifo[i * 2..(i + TAPS) * 2];
            let (mut la, mut lb, mut ra, mut rb) = (0.0, 0.0, 0.0, 0.0);
            for k in 0..TAPS {
                la += s[k * 2] * a[k];
                lb += s[k * 2] * b[k];
                ra += s[k * 2 + 1] * a[k];
                rb += s[k * 2 + 1] * b[k];
            }
            o[0] = la + (lb - la) * f;
            o[1] = ra + (rb - ra) * f;
            self.pos += self.step;
        }
    }
}
