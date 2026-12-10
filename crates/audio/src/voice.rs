//! One voice's playback: where it is in its sound, how loud, and the
//! loops that add its samples into the mix (D127).
//!
//! A voice at speed 1 copies its samples (0.6 ns a frame); any other
//! speed interpolates with cubic Hermite (2 ns). Positions are 32.32
//! fixed-point frames. QOA sounds are decoded slice by slice into a small
//! per-voice buffer as the voice reaches them (D126).

use crate::sound::{Samples, SoundData};
use kiln_format::qoa::{self, QoaState};

/// 1.0 in 32.32 fixed point.
pub(crate) const ONE: u64 = 1 << 32;
const FRAC: u64 = ONE - 1;
/// `1 / 32768`: 16-bit samples to −1..1.
const SCALE: f32 = 1.0 / 32768.0;
/// `2^-32`: a 32.32 position's fraction to `f32`.
const FRAC_SCALE: f32 = 1.0 / 4_294_967_296.0;

/// Frames a QOA voice keeps decoded: the slice it is in and the one
/// before (cubic interpolation reaches one frame back).
const QOA_KEEP: usize = 2 * qoa::SLICE_LEN;

/// Adds mono samples into a stereo block, gains ramping by `dg` a frame.
#[inline]
pub(crate) fn copy_mono(out: &mut [f32], src: &[i16], mut g: [f32; 2], dg: [f32; 2]) {
    for (o, &x) in out.as_chunks_mut::<2>().0.iter_mut().zip(src) {
        let x = f32::from(x) * SCALE;
        o[0] += x * g[0];
        o[1] += x * g[1];
        g[0] += dg[0];
        g[1] += dg[1];
    }
}

/// Adds stereo samples into a stereo block.
#[inline]
pub(crate) fn copy_stereo(out: &mut [f32], src: &[i16], mut g: [f32; 2], dg: [f32; 2]) {
    for (o, x) in out
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<2>().0)
    {
        o[0] += f32::from(x[0]) * SCALE * g[0];
        o[1] += f32::from(x[1]) * SCALE * g[1];
        g[0] += dg[0];
        g[1] += dg[1];
    }
}

/// Cubic Hermite through `x0..x1` at `t` (0–1), with neighbours `xm1`
/// and `x2`.
#[inline(always)]
pub(crate) fn hermite(xm1: f32, x0: f32, x1: f32, x2: f32, t: f32) -> f32 {
    let c = (x1 - xm1) * 0.5;
    let v = x0 - x1;
    let w = c + v;
    let a = w + v + (x2 - x0) * 0.5;
    let b = w + a;
    ((a * t - b) * t + c) * t + x0
}

/// Adds a pitched mono voice: `src[1 + (pos >> 32)]` is the sample at
/// `pos`'s whole part (`src[0]` the one before it).
#[inline]
pub(crate) fn hermite_mono(
    out: &mut [f32],
    src: &[i16],
    mut pos: u64,
    step: u64,
    mut g: [f32; 2],
    dg: [f32; 2],
) {
    for o in out.as_chunks_mut::<2>().0 {
        #[allow(clippy::cast_possible_truncation, reason = "inside src")]
        let i = (pos >> 32) as usize;
        #[allow(clippy::cast_precision_loss, reason = "a 32-bit fraction")]
        let t = (pos & FRAC) as f32 * FRAC_SCALE;
        let s = &src[i..i + 4];
        let x = hermite(
            f32::from(s[0]),
            f32::from(s[1]),
            f32::from(s[2]),
            f32::from(s[3]),
            t,
        ) * SCALE;
        o[0] += x * g[0];
        o[1] += x * g[1];
        g[0] += dg[0];
        g[1] += dg[1];
        pos += step;
    }
}

/// Adds a pitched stereo voice (as [`hermite_mono`], frames of two).
#[inline]
pub(crate) fn hermite_stereo(
    out: &mut [f32],
    src: &[i16],
    mut pos: u64,
    step: u64,
    mut g: [f32; 2],
    dg: [f32; 2],
) {
    for o in out.as_chunks_mut::<2>().0 {
        #[allow(clippy::cast_possible_truncation, reason = "inside src")]
        let i = (pos >> 32) as usize * 2;
        #[allow(clippy::cast_precision_loss, reason = "a 32-bit fraction")]
        let t = (pos & FRAC) as f32 * FRAC_SCALE;
        let s = &src[i..i + 8];
        let l = hermite(
            f32::from(s[0]),
            f32::from(s[2]),
            f32::from(s[4]),
            f32::from(s[6]),
            t,
        );
        let r = hermite(
            f32::from(s[1]),
            f32::from(s[3]),
            f32::from(s[5]),
            f32::from(s[7]),
            t,
        );
        o[0] += l * SCALE * g[0];
        o[1] += r * SCALE * g[1];
        g[0] += dg[0];
        g[1] += dg[1];
        pos += step;
    }
}

/// A QOA voice's decoder: the filters, the next slice, and the last
/// [`QOA_KEEP`] frames decoded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QoaReader {
    /// Decoded frames, interleaved.
    buf: [i16; QOA_KEEP * 2],
    /// The sound frame `buf` starts at.
    start: u64,
    /// Frames in `buf`.
    len: usize,
    /// The next slice (per channel) to decode, counted from the sound's
    /// start; `u64::MAX` before the first.
    next: u64,
    lms: [QoaState; 2],
}

impl Default for QoaReader {
    fn default() -> QoaReader {
        QoaReader {
            buf: [0; QOA_KEEP * 2],
            start: 0,
            len: 0,
            next: u64::MAX,
            lms: [QoaState::default(); 2],
        }
    }
}

impl QoaReader {
    /// Writes frames `first..first + count` of the sound into `out`
    /// (interleaved), decoding what it doesn't have. Reading on from
    /// where the last read ended (or one frame before) only decodes new
    /// slices; anything else jumps to the QOA frame holding `first` and
    /// decodes from its start (up to 5,119 frames; D126).
    pub(crate) fn read(
        &mut self,
        states: &[QoaState],
        slices: &[u64],
        frames: u64,
        channels: usize,
        first: u64,
        out: &mut [i16],
    ) {
        let count = out.len() / channels;
        let mut done = 0;
        while done < count {
            let want = first + done as u64;
            if want >= self.start && want < self.start + self.len as u64 {
                #[allow(clippy::cast_possible_truncation, reason = "inside buf")]
                let at = (want - self.start) as usize;
                let n = (self.len - at).min(count - done);
                out[done * channels..(done + n) * channels]
                    .copy_from_slice(&self.buf[at * channels..(at + n) * channels]);
                done += n;
                continue;
            }
            if want >= frames {
                // Past the end: silence (callers don't ask, but a loop
                // here must always end).
                out[done * channels..].fill(0);
                return;
            }
            let slice = want / qoa::SLICE_LEN as u64;
            let per_frame = qoa::SLICES_PER_FRAME as u64;
            // Jump unless the slice is later in the QOA frame being read.
            if self.next == u64::MAX
                || slice < self.next
                || slice / per_frame != self.next / per_frame
            {
                self.next = slice / per_frame * per_frame;
                self.len = 0;
            }
            while self.next <= slice {
                self.decode_next(states, slices, frames, channels);
            }
        }
    }

    /// Decodes slice `next` into `buf`, dropping the oldest slice if full.
    fn decode_next(&mut self, states: &[QoaState], slices: &[u64], frames: u64, channels: usize) {
        let per_frame = qoa::SLICES_PER_FRAME as u64;
        #[allow(clippy::cast_possible_truncation, reason = "a slice index")]
        let s = self.next as usize;
        if self.next.is_multiple_of(per_frame) {
            #[allow(clippy::cast_possible_truncation, reason = "a frame index")]
            let f = (self.next / per_frame) as usize;
            self.lms[..channels].copy_from_slice(&states[f * channels..(f + 1) * channels]);
        }
        let first = self.next * qoa::SLICE_LEN as u64;
        #[allow(clippy::cast_possible_truncation, reason = "at most 20")]
        let n = (frames.saturating_sub(first) as usize).min(qoa::SLICE_LEN);
        if self.len + qoa::SLICE_LEN > QOA_KEEP {
            // Keep the newest slice before this one.
            let drop = self.len - (QOA_KEEP - qoa::SLICE_LEN);
            self.buf
                .copy_within(drop * channels..self.len * channels, 0);
            self.start += drop as u64;
            self.len -= drop;
        }
        if self.len == 0 {
            self.start = first;
        }
        let at = self.len * channels;
        for c in 0..channels {
            qoa::decode_slice(
                slices[s * channels + c],
                &mut self.lms[c],
                &mut self.buf[at + c..],
                channels,
                n,
            );
        }
        self.len += n;
        self.next += 1;
    }
}

/// Where a voice is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Not playing: the slot is free.
    Free,
    /// Started by a command, waiting for its start sample (D128).
    Waiting,
    /// Playing.
    Playing,
    /// Fading out over its last few ms, then ends.
    Stopping,
}

/// Frames a stopped voice fades over: 5 ms (D127).
pub(crate) const FADE: u32 = 240;

/// One voice on the audio thread.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VoiceState {
    pub generation: u16,
    pub state: State,
    pub sound: u32,
    /// The mix sample it starts at, and stops at (`u64::MAX`: no stop
    /// asked for).
    pub start_at: u64,
    pub stop_at: u64,
    /// 32.32 frames into its sound.
    pub pos: u64,
    /// 32.32 frames a mix frame: [`ONE`] at speed 1.
    pub step: u64,
    pub play: crate::Play,
    /// The gains the last block ended at, left and right.
    pub gain: [f32; 2],
    /// Frames of fade left while [`State::Stopping`].
    pub fade_left: u32,
    /// Mixed in the last block (or virtual: time passes, nothing heard).
    pub was_mixed: bool,
    /// Mixed in this block.
    pub mixed: bool,
    /// The order voices started in, for stealing the oldest.
    pub serial: u64,
    pub qoa: QoaReader,
}

impl Default for VoiceState {
    fn default() -> VoiceState {
        VoiceState {
            generation: 0,
            state: State::Free,
            sound: 0,
            start_at: 0,
            stop_at: u64::MAX,
            pos: 0,
            step: ONE,
            play: crate::Play::default(),
            gain: [0.0; 2],
            fade_left: 0,
            was_mixed: false,
            mixed: false,
            serial: 0,
            qoa: QoaReader::default(),
        }
    }
}

/// The speed (pitch) as a 32.32 step, clamped to 1/8–4.
pub(crate) fn step_of(pitch: f32) -> u64 {
    let p = if pitch.is_finite() {
        pitch.clamp(0.125, 4.0)
    } else {
        1.0
    };
    if p == 1.0 {
        ONE
    } else {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "0.125..=4"
        )]
        let s = (f64::from(p) * ONE as f64) as u64;
        s
    }
}

/// The most frames one call to [`render`] mixes; the scratch buffer is
/// sized for it at the highest pitch.
pub(crate) const MAX_RUN: usize = 1024;
/// Scratch frames a run can need: `MAX_RUN` at speed 4, plus the
/// interpolation's neighbours.
pub(crate) const SCRATCH_FRAMES: usize = MAX_RUN * 4 + 8;

/// Plays (or, if `v.mixed` is false, only advances) `v` over one block
/// `out` (stereo, at most [`MAX_RUN`] frames) that starts at mix sample
/// `block_start`, its gains ramping to `target`. Returns whether the voice
/// ended in this block.
pub(crate) fn render(
    v: &mut VoiceState,
    data: &SoundData,
    out: &mut [f32],
    block_start: u64,
    target: [f32; 2],
    scratch: &mut [i16],
) -> bool {
    let n = out.len() / 2;
    let end = block_start + n as u64;
    let mut o = 0usize;
    if v.state == State::Waiting {
        if v.start_at >= end {
            return false;
        }
        #[allow(clippy::cast_possible_truncation, reason = "inside the block")]
        {
            o = v.start_at.saturating_sub(block_start) as usize;
        }
        v.state = State::Playing;
        // A sound starts at its full level: a fade-in would blunt it.
        v.gain = if v.mixed { target } else { [0.0; 2] };
        v.was_mixed = v.mixed;
    }
    // Into or out of the mixed set: fade from or to silence over the block.
    let target = if v.mixed { target } else { [0.0; 2] };
    if v.mixed && !v.was_mixed {
        v.gain = [0.0; 2];
    }
    let audible = v.mixed || v.was_mixed;
    v.was_mixed = v.mixed;
    if v.state == State::Playing {
        #[allow(clippy::cast_possible_truncation, reason = "inside the block")]
        let stop = if v.stop_at < end {
            (v.stop_at.saturating_sub(block_start) as usize).max(o)
        } else {
            n
        };
        let len = stop - o;
        if len > 0 {
            let g0 = v.gain;
            #[allow(clippy::cast_precision_loss, reason = "a block length")]
            let inv = 1.0 / len as f32;
            let dg = [(target[0] - g0[0]) * inv, (target[1] - g0[1]) * inv];
            let ended = advance(v, data, &mut out[o * 2..stop * 2], g0, dg, audible, scratch);
            v.gain = target;
            if ended {
                return true;
            }
        }
        if stop < n || v.stop_at < end {
            v.state = State::Stopping;
            v.fade_left = FADE;
        }
        o = stop;
    }
    if v.state == State::Stopping {
        let len = (n - o).min(v.fade_left as usize);
        if len > 0 {
            #[allow(clippy::cast_precision_loss, reason = "at most 240")]
            let inv = 1.0 / v.fade_left as f32;
            let g0 = v.gain;
            let dg = [-g0[0] * inv, -g0[1] * inv];
            let ended = advance(
                v,
                data,
                &mut out[o * 2..(o + len) * 2],
                g0,
                dg,
                audible,
                scratch,
            );
            #[allow(clippy::cast_precision_loss, reason = "at most 240")]
            let k = len as f32;
            v.gain = [g0[0] + dg[0] * k, g0[1] + dg[1] * k];
            #[allow(clippy::cast_possible_truncation, reason = "at most 240")]
            {
                v.fade_left -= len as u32;
            }
            if ended {
                return true;
            }
        }
        return v.fade_left == 0;
    }
    false
}

/// Moves `v` through `out.len() / 2` frames, adding its samples if
/// `audible`; loops wrap, and a sound that runs out ends the voice
/// (returns `true`).
fn advance(
    v: &mut VoiceState,
    data: &SoundData,
    out: &mut [f32],
    g0: [f32; 2],
    dg: [f32; 2],
    audible: bool,
    scratch: &mut [i16],
) -> bool {
    let frames = out.len() / 2;
    let len = u64::from(data.frames);
    if len == 0 {
        return true;
    }
    let end = len << 32;
    let mut done = 0;
    while done < frames {
        if v.pos >= end {
            if v.play.looping {
                v.pos %= end;
            } else {
                return true;
            }
        }
        // Output frames before the position passes the sound's end.
        let left = (end - v.pos).div_ceil(v.step);
        #[allow(clippy::cast_possible_truncation, reason = "at most a block")]
        let k = (left.min((frames - done) as u64)) as usize;
        if audible {
            #[allow(clippy::cast_precision_loss, reason = "a block length")]
            let d = done as f32;
            let g = [g0[0] + dg[0] * d, g0[1] + dg[1] * d];
            run(v, data, &mut out[done * 2..(done + k) * 2], g, dg, scratch);
        }
        v.pos += v.step * k as u64;
        done += k;
    }
    v.pos >= end && !v.play.looping
}

/// Adds `out.len() / 2` frames of `v` from its position (which doesn't
/// pass the sound's end during them, at speed 1).
fn run(
    v: &mut VoiceState,
    data: &SoundData,
    out: &mut [f32],
    g: [f32; 2],
    dg: [f32; 2],
    scratch: &mut [i16],
) {
    let k = out.len() / 2;
    let ch = usize::from(data.channels);
    let len = u64::from(data.frames);
    if v.step == ONE && v.pos & FRAC == 0 {
        let i0 = v.pos >> 32;
        #[allow(clippy::cast_possible_truncation, reason = "inside the sound")]
        let src: &[i16] = match &data.samples {
            Samples::Pcm(s) => &s[i0 as usize * ch..(i0 as usize + k) * ch],
            Samples::Qoa { states, slices } => {
                let buf = &mut scratch[..k * ch];
                v.qoa.read(states, slices, len, ch, i0, buf);
                buf
            }
        };
        if ch == 1 {
            copy_mono(out, src, g, dg);
        } else {
            copy_stereo(out, src, g, dg);
        }
        return;
    }
    // Pitched: the frames from one before the position to two after the
    // last one reached.
    #[allow(clippy::cast_possible_wrap, reason = "a frame index")]
    let first = (v.pos >> 32) as i64 - 1;
    #[allow(clippy::cast_possible_wrap, reason = "a frame index")]
    let last = ((v.pos + v.step * (k as u64 - 1)) >> 32) as i64 + 2;
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_possible_truncation,
        reason = "last > first"
    )]
    let count = (last - first + 1) as usize;
    #[allow(clippy::cast_possible_wrap, reason = "a frame count")]
    let interior = first >= 0 && last < len as i64;
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_possible_truncation,
        reason = "checked interior"
    )]
    let src: &[i16] = match &data.samples {
        Samples::Pcm(s) if interior => &s[first as usize * ch..(first as usize + count) * ch],
        _ => {
            let buf = &mut scratch[..count * ch];
            gather(v, data, first, buf);
            buf
        }
    };
    let pos = v.pos & FRAC;
    if ch == 1 {
        hermite_mono(out, src, pos, v.step, g, dg);
    } else {
        hermite_stereo(out, src, pos, v.step, g, dg);
    }
}

/// Copies frames `first..` (as many as fit `out`) of the sound, past its
/// ends wrapped (looping) or silent.
fn gather(v: &mut VoiceState, data: &SoundData, first: i64, out: &mut [i16]) {
    let ch = usize::from(data.channels);
    let count = out.len() / ch;
    #[allow(clippy::cast_possible_wrap, reason = "a frame count")]
    let len = i64::from(data.frames);
    let looping = v.play.looping;
    let mut j = 0;
    while j < count {
        #[allow(clippy::cast_possible_wrap, reason = "a frame count")]
        let mut idx = first + j as i64;
        if idx >= len && looping {
            idx %= len;
        }
        if idx < 0 || idx >= len {
            // Before the start, or past a sound that doesn't loop.
            out[j * ch..(j + 1) * ch].fill(0);
            j += 1;
            continue;
        }
        // A run of frames inside the sound.
        #[allow(
            clippy::cast_sign_loss,
            clippy::cast_possible_truncation,
            reason = "0 <= idx < len"
        )]
        let (i, n) = (idx as usize, ((len - idx) as usize).min(count - j));
        match &data.samples {
            Samples::Pcm(s) => out[j * ch..(j + n) * ch].copy_from_slice(&s[i * ch..(i + n) * ch]),
            Samples::Qoa { states, slices } => {
                v.qoa.read(
                    states,
                    slices,
                    len as u64,
                    ch,
                    i as u64,
                    &mut out[j * ch..(j + n) * ch],
                );
            }
        }
        j += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermite_passes_through_its_points() {
        assert_eq!(hermite(1.0, 2.0, 3.0, 4.0, 0.0), 2.0);
        assert!((hermite(1.0, 2.0, 3.0, 4.0, 1.0) - 3.0).abs() < 1e-6);
        // A straight line stays straight.
        assert!((hermite(1.0, 2.0, 3.0, 4.0, 0.25) - 2.25).abs() < 1e-6);
    }

    #[test]
    fn qoa_reader_matches_a_whole_decode() {
        let frames = qoa::FRAME_LEN * 2 + 333;
        for ch in [1usize, 2] {
            #[allow(clippy::cast_possible_truncation, reason = "test signal")]
            let pcm: Vec<i16> = (0..frames * ch)
                .map(|i| ((i * 7919) % 20_000) as i16 - 10_000)
                .collect();
            let enc = qoa::encode(&pcm, ch);
            let whole = qoa::decode(&enc, ch, frames);
            let mut r = QoaReader::default();
            let mut out = vec![0i16; 600 * ch];
            // In order, overlapping by one (as pitched voices read), then
            // jumps back and forward.
            let mut at = 0u64;
            let mut starts = Vec::new();
            while at + 600 < frames as u64 {
                starts.push(at);
                at += 599;
            }
            starts.extend([7, 5_200, 0, frames as u64 - 600, 5_119, 5_120, 9_973]);
            for s in starts {
                r.read(&enc.states, &enc.slices, frames as u64, ch, s, &mut out);
                let s = s as usize;
                assert_eq!(
                    out[..],
                    whole[s * ch..(s + 600) * ch],
                    "from {s}, {ch} channels"
                );
            }
            // Past the end reads as silence.
            r.read(
                &enc.states,
                &enc.slices,
                frames as u64,
                ch,
                frames as u64 - 300,
                &mut out,
            );
            assert!(out[300 * ch..].iter().all(|&x| x == 0));
        }
    }
}
