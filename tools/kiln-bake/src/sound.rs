//! Sounds (D126, D130): `.wav`, `.flac`, `.ogg` (Vorbis) and `.mp3`,
//! decoded by symphonia, converted to 48 kHz (the mix rate) with a long
//! windowed sinc, and written as 16-bit PCM when 10 seconds or shorter
//! (effects: copied as they play), QOA when longer (music: a fifth of the
//! size, decoded as it plays).
//!
//! More than two channels are folded to stereo (front left and right,
//! plus the centre at -3 dB). The game never decodes or converts: what
//! the baker writes is what the mixer reads.

use kiln_core::Name;
use std::io::Cursor;

/// Longer than this (in seconds) is QOA (D126).
pub const PCM_SECONDS: u32 = 10;

/// The rate everything is converted to.
pub const RATE: u32 = kiln_format::sound::MIX_RATE;

/// File extensions baked as sounds.
pub const EXTENSIONS: [&str; 4] = ["wav", "flac", "ogg", "mp3"];

/// A decoded sound: interleaved samples in -1..1 at `rate`.
#[derive(Clone, Debug)]
pub struct Decoded {
    /// 1 or 2.
    pub channels: usize,
    /// Samples per second.
    pub rate: u32,
    /// Interleaved, `frames × channels`.
    pub samples: Vec<f32>,
}

/// Decodes a sound file's bytes; `ext` (lower case) helps find the
/// format.
///
/// # Errors
/// If symphonia can't read it, or it has no audio.
pub fn decode(bytes: &[u8], ext: &str) -> Result<Decoded, String> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::TrackType;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::io::MediaSourceStream;
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, Default::default(), Default::default())
        .map_err(|e| format!("not a sound symphonia reads: {e}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("no audio codec")?
        .clone();
    let id = track.id;
    let mut dec = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| format!("can't decode: {e}"))?;
    let mut all: Vec<f32> = Vec::new();
    let mut buf: Vec<f32> = Vec::new();
    let mut spec: Option<(usize, u32)> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => return Err(format!("damaged: {e}")),
        };
        if packet.track_id != id {
            continue;
        }
        let b = dec.decode(&packet).map_err(|e| format!("damaged: {e}"))?;
        let s = (b.spec().channels().count(), b.spec().rate());
        if *spec.get_or_insert(s) != s {
            return Err("its channels or rate change part-way".into());
        }
        buf.resize(b.samples_interleaved(), 0.0);
        b.copy_to_slice_interleaved(&mut buf);
        all.extend_from_slice(&buf);
    }
    let (channels, rate) = spec.ok_or("no audio in it")?;
    if channels == 0 || rate == 0 {
        return Err("no channels".into());
    }
    let samples = match channels {
        1 | 2 => all,
        // Front left, front right, centre (symphonia's order is WAV's).
        _ => {
            let c = std::f32::consts::FRAC_1_SQRT_2;
            all.chunks_exact(channels)
                .flat_map(|f| [f[0] + f[2] * c, f[1] + f[2] * c])
                .collect()
        }
    };
    Ok(Decoded {
        channels: channels.min(2),
        rate,
        samples,
    })
}

/// Zero crossings each side of the converter's centre tap.
const HALF: usize = 64;
/// Filter phases between two input samples (linearly interpolated).
const PHASES: usize = 1024;

/// Converts interleaved `samples` from `from` Hz to 48 kHz: a sinc
/// windowed by a Blackman window over 128 input samples, cut off at
/// 95% of the lower Nyquist frequency (over 70 dB of rejection;
/// [`tests`](self) measure it). Unchanged at 48 kHz.
#[must_use]
pub fn to_mix_rate(samples: &[f32], channels: usize, from: u32) -> Vec<f32> {
    if from == RATE {
        return samples.to_vec();
    }
    let frames = samples.len() / channels;
    // Cutoff, as a fraction of the input rate's Nyquist frequency.
    let cut = 0.95 * (f64::from(RATE) / f64::from(from)).min(1.0);
    // The filter over input-sample distance d in -HALF..HALF, scaled by
    // `cut` so a downsample widens it.
    let width = HALF as f64 / cut;
    let taps = 2 * (width as usize + 1);
    let mut table = vec![0.0f32; (PHASES + 1) * taps];
    let pi = std::f64::consts::PI;
    for p in 0..=PHASES {
        let frac = p as f64 / PHASES as f64;
        for k in 0..taps {
            // Input sample (floor(t) - taps/2 + 1 + k) is d from t.
            let d = (k as f64 - (taps / 2) as f64 + 1.0) - frac;
            let w = if d.abs() >= width {
                0.0
            } else {
                let x = (d / width + 1.0) * 0.5; // 0..1 across the window
                let (s1, c1) = sin_cos(2.0 * pi * x);
                let (_, c2) = sin_cos(4.0 * pi * x);
                let _ = s1;
                0.42 - 0.5 * c1 + 0.08 * c2
            };
            let sinc = if d.abs() < 1e-9 {
                1.0
            } else {
                sin_cos(pi * d * cut).0 / (pi * d * cut)
            };
            #[allow(clippy::cast_possible_truncation, reason = "a filter tap")]
            let v = (w * sinc * cut) as f32;
            table[p * taps + k] = v;
        }
    }
    let out_frames = (frames as u64 * u64::from(RATE)).div_ceil(u64::from(from)) as usize;
    let mut out = vec![0.0f32; out_frames * channels];
    let step = f64::from(from) / f64::from(RATE);
    let mut acc = vec![0.0f64; channels];
    for i in 0..out_frames {
        let t = i as f64 * step;
        let base = t as usize;
        let ph = (t - base as f64) * PHASES as f64;
        let p = ph as usize;
        let mix = ph - p as f64;
        let (a, b) = (&table[p * taps..][..taps], &table[(p + 1) * taps..][..taps]);
        acc.fill(0.0);
        let first = base as isize - (taps / 2) as isize + 1;
        for k in 0..taps {
            let j = first + k as isize;
            if j < 0 || j as usize >= frames {
                continue;
            }
            let h = f64::from(a[k]) + (f64::from(b[k]) - f64::from(a[k])) * mix;
            let at = j as usize * channels;
            for (c, s) in acc.iter_mut().enumerate() {
                *s += f64::from(samples[at + c]) * h;
            }
        }
        for (c, s) in acc.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation, reason = "a sample")]
            let s = *s as f32;
            out[i * channels + c] = s;
        }
    }
    out
}

fn sin_cos(x: f64) -> (f64, f64) {
    // The f32 functions are exact for every angle (D91); the window and
    // sinc need no more. Reduce first so the f32 argument stays precise.
    let tau = std::f64::consts::TAU;
    let r = x - (x / tau).floor() * tau;
    #[allow(clippy::cast_possible_truncation, reason = "reduced to 0..2π")]
    let (s, c) = kiln_math::sin_cos(r as f32);
    (f64::from(s), f64::from(c))
}

/// Rounds to 16 bits, clipping.
#[must_use]
pub fn to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| {
            let v = (s * 32768.0).round().clamp(-32768.0, 32767.0);
            #[allow(clippy::cast_possible_truncation, reason = "clamped")]
            let v = v as i16;
            v
        })
        .collect()
}

/// Bakes a sound file: decoded, at 48 kHz, PCM or QOA by its length.
///
/// # Errors
/// If it can't be decoded.
pub fn bake(
    name: Name,
    baker_version: u32,
    key: u64,
    bytes: &[u8],
    ext: &str,
) -> Result<Vec<u8>, String> {
    let d = decode(bytes, ext)?;
    let at48 = to_mix_rate(&d.samples, d.channels, d.rate);
    let pcm = to_i16(&at48);
    let frames = pcm.len() / d.channels;
    if frames == 0 {
        return Err("no samples".into());
    }
    #[allow(clippy::cast_possible_truncation, reason = "1 or 2")]
    let channels = d.channels as u32;
    Ok(if frames <= (PCM_SECONDS * RATE) as usize {
        kiln_format::sound::write_pcm(name, baker_version, key, channels, &pcm)
    } else {
        let enc = kiln_format::qoa::encode(&pcm, d.channels);
        kiln_format::sound::write_qoa(name, baker_version, key, channels, frames, &enc)
    })
}

/// Writes a 16-bit PCM WAV file: for tests, and for a game's own
/// generated source sounds.
#[must_use]
pub fn wav16(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).expect("under 4 GB");
    let mut w = Vec::with_capacity(44 + samples.len() * 2);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&channels.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    w.extend_from_slice(&(channels * 2).to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, seconds: f64, amp: f64) -> Vec<f32> {
        let n = (f64::from(rate) * seconds) as usize;
        (0..n)
            .map(|i| {
                (sin_cos(std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).0 * amp) as f32
            })
            .collect()
    }

    /// Signal over error against the exact tone at 48 kHz, in the middle
    /// (the ends ramp in and out).
    fn ratio(out: &[f32], hz: f64, amp: f64) -> f64 {
        let (mut sig, mut err) = (0.0, 0.0);
        for (i, &o) in out.iter().enumerate().skip(2_000).take(out.len() - 4_000) {
            let want = sin_cos(std::f64::consts::TAU * hz * i as f64 / 48_000.0).0 * amp;
            sig += want * want;
            err += (f64::from(o) - want) * (f64::from(o) - want);
        }
        sig / err
    }

    #[test]
    fn conversion_keeps_tones_and_removes_what_cannot_be_kept() {
        for from in [44_100, 22_050, 32_000, 96_000] {
            for hz in [100.0, 1_000.0, 8_000.0] {
                let out = to_mix_rate(&tone(from, hz, 0.5, 0.5), 1, from);
                assert_eq!(
                    out.len(),
                    (from as usize / 2 * 48_000).div_ceil(from as usize)
                );
                // Better than 80 dB (signal/error 1e8) where it fits.
                let r = ratio(&out, hz, 0.5);
                assert!(r > 1e8, "{from} Hz, {hz} Hz tone: {r:e}");
            }
        }
        // 30 kHz in a 96 kHz file can't exist at 48 kHz: filtered out
        // (no alias folds back to 18 kHz).
        let out = to_mix_rate(&tone(96_000, 30_000.0, 0.5, 0.5), 1, 96_000);
        let peak = out[2_000..out.len() - 2_000]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak < 0.5 * 3e-4, "alias at {peak} (needs > 70 dB down)");
    }

    #[test]
    fn wav_files_decode_and_bake_to_pcm_or_qoa() {
        let name = Name::new("sounds/t.wav");
        // Stereo, 44.1 kHz, 1 s: PCM at 48 kHz.
        let left = tone(44_100, 440.0, 1.0, 0.4);
        let pcm: Vec<i16> = left
            .iter()
            .flat_map(|&l| [l, -l])
            .map(|s| (s * 32767.0) as i16)
            .collect();
        let file = bake(name, 1, 7, &wav16(2, 44_100, &pcm), "wav").unwrap();
        let mut buf = kiln_format::AlignedBytes::new();
        buf.resize(file.len()).copy_from_slice(&file);
        let parsed = kiln_format::BakedFile::parse(buf.as_bytes()).unwrap();
        let r = kiln_format::sound::read(&parsed).unwrap();
        assert_eq!(
            (r.info.channels, r.info.frames, r.encoding),
            (2, 48_000, kiln_format::sound::Encoding::Pcm16)
        );
        let pcm = r.pcm;
        assert!(
            pcm.as_chunks::<2>()
                .0
                .iter()
                .all(|f| (i32::from(f[0]) + i32::from(f[1])).abs() <= 2)
        );
        // Mono, 12 s: QOA.
        let long: Vec<i16> = tone(48_000, 220.0, 12.0, 0.3)
            .iter()
            .map(|&s| (s * 32767.0) as i16)
            .collect();
        let file = bake(name, 1, 7, &wav16(1, 48_000, &long), "wav").unwrap();
        let mut buf = kiln_format::AlignedBytes::new();
        buf.resize(file.len()).copy_from_slice(&file);
        let parsed = kiln_format::BakedFile::parse(buf.as_bytes()).unwrap();
        let r = kiln_format::sound::read(&parsed).unwrap();
        assert_eq!(
            (r.info.channels, r.info.frames, r.encoding),
            (1, 576_000, kiln_format::sound::Encoding::Qoa)
        );
        assert!(
            file.len() < long.len() * 2 / 4,
            "QOA is about a fifth: {} of {}",
            file.len(),
            long.len() * 2
        );
        // Not a sound.
        assert!(bake(name, 1, 7, b"hello", "wav").is_err());
    }
}
