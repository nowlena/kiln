//! What kiln-audio costs: `cargo bench -p kiln-audio`. ROADMAP Phase 14's
//! "Measure it" list, on the code as built (D127 measured the research's
//! scratch mixer):
//! - a whole mix of 480 frames (one 10 ms callback) with 16, 64 and 256
//!   voices of each kind: 16-bit PCM at speed 1 (mono, stereo), pitched
//!   (cubic Hermite), QOA at speed 1 and pitched, placed (distance and pan
//!   per block); its allocations (0);
//! - past the mixed limit: 512 voices, 128 mixed, the rest virtual;
//! - QOA decoding alone, a sample at a time;
//! - converting the mix to 44.1 kHz (the 32-tap sinc), per block.
//!
//! Each case reports the best of several runs. CPU numbers decide on an
//! `x86-64-v3` build (D80); run it both ways:
//! `RUSTFLAGS="-C target-cpu=x86-64-v3" CARGO_TARGET_DIR=<scratch>/v3 cargo bench -p kiln-audio`.

use kiln_alloc::CountingAlloc;
use kiln_audio::{Audio, AudioConfig, Mixer, Play, SoundData, SoundSettings, Sounds};
use kiln_core::Handle;
use kiln_math::{Rng, Vec3};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Frames in one 10 ms callback at 48 kHz.
const BLOCK: usize = 480;
/// Blocks per timed run.
const BLOCKS: usize = 200;

fn best(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..runs {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    best
}

fn noise(frames: usize, channels: usize, seed: u64) -> Vec<i16> {
    let mut rng = Rng::new(seed);
    // Something like music: a random walk, so QOA predicts as it would.
    let mut x = 0i32;
    (0..frames * channels)
        .map(|_| {
            x = (x + rng.range_i32(-900, 900)).clamp(-20_000, 20_000);
            #[allow(clippy::cast_possible_truncation, reason = "clamped")]
            let s = x as i16;
            s
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Kind {
    Mono,
    Stereo,
    Pitched,
    Qoa,
    QoaPitched,
    Placed,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Mono => "PCM mono, speed 1",
            Kind::Stereo => "PCM stereo, speed 1",
            Kind::Pitched => "PCM mono, pitched (Hermite)",
            Kind::Qoa => "QOA mono, speed 1",
            Kind::QoaPitched => "QOA mono, pitched",
            Kind::Placed => "PCM mono, placed (distance + pan)",
        }
    }
}

/// A mixer playing `voices` looping voices of `kind`, `mixed` at most
/// mixed at once.
fn setup(kind: Kind, voices: usize, mixed: usize) -> (Audio, Mixer) {
    let config = AudioConfig {
        voices: mixed,
        max_voices: voices.max(64),
        ..AudioConfig::default()
    };
    let (mut audio, mixer) = Audio::headless(&config);
    let mut sounds = Sounds::new();
    let mut handles: Vec<Handle<_>> = Vec::new();
    for i in 0..8u64 {
        let data = match kind {
            Kind::Stereo => SoundData::pcm(2, noise(96_000, 2, i)),
            Kind::Qoa | Kind::QoaPitched => SoundData::qoa(1, &noise(96_000, 1, i)),
            _ => SoundData::pcm(1, noise(96_000, 1, i)),
        };
        let h = sounds.add(data);
        sounds.set_settings(
            h,
            SoundSettings {
                max_instances: 0,
                ..SoundSettings::default()
            },
        );
        handles.push(h);
    }
    audio.sync(&mut sounds);
    let mut rng = Rng::new(5);
    for i in 0..voices {
        let mut play = Play::default()
            .looping(true)
            .volume(rng.range_f32(0.05, 0.3));
        if matches!(kind, Kind::Pitched | Kind::QoaPitched) {
            play = play.pitch(rng.range_f32(0.8, 1.25));
        }
        if matches!(kind, Kind::Placed) {
            play.position = Some(Vec3::new(
                rng.range_f32(-40.0, 40.0),
                0.0,
                rng.range_f32(-40.0, 40.0),
            ));
        }
        audio.play(handles[i % 8], play);
    }
    audio.flush();
    // Keep `sounds` alive for the mixer: its samples live there now.
    std::mem::forget(sounds);
    (audio, mixer)
}

#[allow(clippy::cast_precision_loss, reason = "counts")]
fn mix_case(kind: Kind, voices: usize) {
    let (_audio, mut mixer) = setup(kind, voices, voices.max(1));
    let mut out = vec![0.0f32; BLOCK * 2];
    mixer.mix(&mut out, Some(1));
    let before = kiln_alloc::thread_stats().heap_requests();
    let secs = best(7, || {
        for _ in 0..BLOCKS {
            mixer.mix(black_box(&mut out), None);
        }
    });
    let allocs = kiln_alloc::thread_stats().heap_requests() - before;
    let block = secs / BLOCKS as f64;
    let per = block * 1e9 / (voices * BLOCK) as f64;
    println!(
        "  {:<36} {voices:>4} voices: {:>7.1} µs a block ({:>5.2}% of 10 ms), {per:>5.2} ns a voice-frame, {allocs} allocations",
        kind.name(),
        block * 1e6,
        block * 1e6 / 100.0,
    );
}

#[allow(clippy::cast_precision_loss, reason = "counts")]
fn main() {
    println!("A mix of {BLOCK} frames (one 10 ms callback):");
    for kind in [
        Kind::Mono,
        Kind::Stereo,
        Kind::Pitched,
        Kind::Qoa,
        Kind::QoaPitched,
        Kind::Placed,
    ] {
        for voices in [16, 64, 256] {
            mix_case(kind, voices);
        }
    }

    println!("Past the mixed limit (D127):");
    {
        let (_audio, mut mixer) = setup(Kind::Mono, 512, 128);
        let mut out = vec![0.0f32; BLOCK * 2];
        mixer.mix(&mut out, Some(1));
        let secs = best(7, || {
            for _ in 0..BLOCKS {
                mixer.mix(black_box(&mut out), None);
            }
        });
        println!(
            "  512 voices, 128 mixed: {:>7.1} µs a block (choosing + 384 virtual)",
            secs / BLOCKS as f64 * 1e6
        );
    }

    println!("QOA decoding alone (D126):");
    {
        let frames = 480_000;
        let pcm = noise(frames, 1, 1);
        let enc = kiln_format::qoa::encode(&pcm, 1);
        let secs = best(7, || {
            black_box(kiln_format::qoa::decode(black_box(&enc), 1, frames));
        });
        println!(
            "  mono, 10 s: {:.2} ns a sample",
            secs * 1e9 / frames as f64
        );
        let pcm = noise(frames, 2, 2);
        let enc = kiln_format::qoa::encode(&pcm, 2);
        let secs = best(7, || {
            black_box(kiln_format::qoa::decode(black_box(&enc), 2, frames));
        });
        println!(
            "  stereo, 10 s: {:.2} ns a sample",
            secs * 1e9 / (2 * frames) as f64
        );
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        black_box(kiln_format::qoa::encode(black_box(&pcm), 2));
        println!(
            "  encoding (the baker's), stereo 10 s: {:.0} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
    }

    println!("A whole callback on a 44.1 kHz device (64 voices + the 32-tap sinc, D127):");
    {
        let (_audio, mut mixer) = setup(Kind::Mono, 64, 128);
        let (_a2, mut plain) = setup(Kind::Mono, 64, 128);
        let mut out = vec![0.0f32; 441 * 2];
        let mut out48 = vec![0.0f32; 480 * 2];
        let mut r = kiln_audio::bench_resampler(44_100);
        let with = best(7, || {
            for _ in 0..BLOCKS {
                kiln_audio::bench_resample(&mut r, black_box(&mut out), &mut mixer);
            }
        });
        let without = best(7, || {
            for _ in 0..BLOCKS {
                plain.mix(black_box(&mut out48), None);
            }
        });
        println!(
            "  {:.1} µs a block, of which the conversion {:.1} µs",
            with / BLOCKS as f64 * 1e6,
            (with - without) / BLOCKS as f64 * 1e6
        );
    }
}
