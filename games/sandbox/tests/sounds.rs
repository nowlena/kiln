//! The sandbox's music source, `assets/sounds/music.wav`, is made by
//! [`music`] here (self-made, like the rest of its assets): four bars of
//! arpeggios at 80 beats a minute (A minor, F, C, G), 12 seconds that
//! loop without a seam, 16 kHz mono so the file stays small (the baker
//! converts it to 48 kHz and, being over 10 s, to QOA: D126).
//!
//! After changing [`music`]: `cargo test -p sandbox --test sounds --
//! --ignored write_the_music` rewrites the file.

use kiln::math::sin_cos;
use std::f32::consts::TAU;
use std::path::PathBuf;

const RATE: u32 = 16_000;
/// One beat at 80 a minute, in samples.
const BEAT: usize = RATE as usize * 3 / 4;

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/sounds/music.wav")
}

/// Adds a note: `hz` from sample `start` for `len` samples, a soft
/// tone (a sine and a little of its third harmonic) that dies away.
fn note(out: &mut [f32], start: usize, len: usize, hz: f32, level: f32) {
    let mut phase = 0.0f32;
    #[allow(clippy::cast_precision_loss, reason = "sample counts")]
    for i in 0..len {
        let t = i as f32 / len as f32;
        let env = (1.0 - t) * (1.0 - t) * (i as f32 / 80.0).min(1.0);
        let s = sin_cos(phase).0 + 0.3 * sin_cos(3.0 * phase).0;
        out[(start + i) % out.len()] += s * env * level;
        phase += TAU * hz / RATE as f32;
        if phase > TAU {
            phase -= TAU;
        }
    }
}

/// The 12 seconds, as 16-bit samples.
fn music() -> Vec<i16> {
    let mut out = vec![0.0f32; BEAT * 16];
    // Each bar: a bass note, and its chord's notes up and down in eighths.
    let bars: [(f32, [f32; 4]); 4] = [
        (110.0, [220.0, 261.63, 329.63, 440.0]),   // A minor
        (87.31, [174.61, 220.0, 261.63, 349.23]),  // F
        (130.81, [261.63, 329.63, 392.0, 523.25]), // C
        (98.0, [196.0, 246.94, 293.66, 392.0]),    // G
    ];
    let order = [0, 1, 2, 3, 2, 1, 2, 3];
    for (b, (bass, chord)) in bars.iter().enumerate() {
        let bar = b * BEAT * 4;
        note(&mut out, bar, BEAT * 4, *bass, 0.35);
        for (k, &n) in order.iter().enumerate() {
            note(&mut out, bar + k * BEAT / 2, BEAT, chord[n], 0.18);
        }
    }
    out.iter()
        .map(|&s| {
            #[allow(clippy::cast_possible_truncation, reason = "clamped")]
            let v = (s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
            v
        })
        .collect()
}

/// A 16-bit mono WAV file.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).expect("small");
    let mut w = Vec::with_capacity(44 + samples.len() * 2);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 1 | (1 << 16), RATE, RATE * 2, 2 | (16 << 16)] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

#[test]
fn the_music_file_is_what_the_generator_makes() {
    let file = std::fs::read(path()).expect("assets/sounds/music.wav: run write_the_music");
    assert!(
        file == wav(&music()),
        "music.wav differs from `music()`: run write_the_music"
    );
}

#[test]
#[ignore = "rewrites assets/sounds/music.wav"]
fn write_the_music() {
    std::fs::create_dir_all(path().parent().unwrap()).unwrap();
    std::fs::write(path(), wav(&music())).unwrap();
}
