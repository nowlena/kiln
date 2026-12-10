//! The mixer and the game side together, with no device: plays, timing,
//! fades, limits, virtual voices, pitch, QOA, panning, buses, reloads.

use crate::resample::Resampler;
use crate::*;
use kiln_math::{Rng, Vec3};

/// Trace ticks are nanoseconds in these tests.
fn frame(audio: &mut Audio) {
    audio.begin_frame();
    audio.shared.set_ns_per_tick(1.0);
}

fn setup(config: &AudioConfig) -> (Audio, Mixer, Sounds) {
    let (audio, mixer) = Audio::headless(config);
    audio.shared.set_ns_per_tick(1.0);
    (audio, mixer, Sounds::new())
}

/// A mono ramp: sample i is `i * 7 % 20_000 - 10_000`.
fn ramp(frames: usize) -> Vec<i16> {
    #[allow(clippy::cast_possible_truncation, reason = "test signal")]
    (0..frames)
        .map(|i| ((i * 7) % 20_000) as i16 - 10_000)
        .collect()
}

fn mix(mixer: &mut Mixer, frames: usize, now: Option<u64>) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    mixer.mix(&mut out, now);
    out
}

const CENTRE: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[test]
fn a_sound_plays_its_samples_exactly() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let pcm = ramp(1_000);
    let s = sounds.add(SoundData::pcm(1, pcm.clone()));
    audio.sync(&mut sounds);
    let v = audio.play(s, Play::default());
    audio.flush();
    let out = mix(&mut mixer, 1_200, None);
    for (i, &x) in pcm.iter().enumerate() {
        let want = f32::from(x) / 32768.0 * CENTRE;
        assert!((out[i * 2] - want).abs() < 1e-6, "frame {i}");
        assert!((out[i * 2 + 1] - want).abs() < 1e-6, "frame {i}");
    }
    assert!(
        out[2_000..].iter().all(|&x| x == 0.0),
        "silence after the end"
    );
    // The end report frees the handle.
    assert!(audio.is_playing(v));
    frame(&mut audio);
    assert!(!audio.is_playing(v));
    assert_eq!(audio.stats().voices_in_use, 0);
}

#[test]
fn stereo_plays_left_and_right() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let pcm: Vec<i16> = (0..200).flat_map(|i| [i * 10, -i * 10]).collect();
    let s = sounds.add(SoundData::pcm(2, pcm.clone()));
    audio.sync(&mut sounds);
    audio.play(s, Play::default());
    audio.flush();
    let out = mix(&mut mixer, 200, None);
    for i in 0..200 {
        // Centred stereo: each side at its own level.
        assert!((out[i * 2] - f32::from(pcm[i * 2]) / 32768.0).abs() < 1e-5);
        assert!((out[i * 2 + 1] - f32::from(pcm[i * 2 + 1]) / 32768.0).abs() < 1e-5);
    }
}

#[test]
fn ticks_start_at_their_own_time_plus_one_delay() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let click = sounds.add(SoundData::pcm(1, vec![16_000; 4]));
    audio.sync(&mut sounds);
    // Callbacks every 10 ms (480 frames) from t = 0; ticks every 16.67 ms
    // sent in bursts, as frames run them.
    let mut starts = Vec::new();
    let tick = 16_666_667u64;
    let mut next = 1u64;
    for block in 0..300u64 {
        let now = block * 10_000_000 + 1;
        // Ticks whose time has passed run in this "frame" (just before the
        // callback).
        while next * tick < now {
            audio.set_time(Some(next * tick));
            audio.play(click, Play::default());
            audio.flush();
            next += 1;
        }
        audio.set_time(None);
        let out = mix(&mut mixer, 480, Some(now));
        for (i, f) in out.as_chunks::<2>().0.iter().enumerate() {
            if f[0] != 0.0 && (i == 0 || out[(i - 1) * 2] == 0.0) {
                starts.push(block * 480 + i as u64);
            }
        }
        frame(&mut audio);
    }
    // After the first second the delay has settled: every click starts
    // the same number of samples after its tick.
    let ticks: Vec<u64> = (1..next).map(|k| k * tick).collect();
    let mut delays = Vec::new();
    for (s, t) in starts.iter().zip(&ticks).skip(40) {
        #[allow(clippy::cast_possible_wrap, reason = "test numbers")]
        delays.push((*s as i64 * 1_000_000_000 / 48_000) - *t as i64);
    }
    let (lo, hi) = (delays.iter().min().unwrap(), delays.iter().max().unwrap());
    assert!(hi - lo <= 2 * 20_834, "start delays vary {lo}..{hi} ns");
    assert!(*lo > 0 && *hi < 20_000_000, "delay {lo} ns");
}

#[test]
fn render_commands_start_at_once() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![10_000; 100]));
    audio.sync(&mut sounds);
    mix(&mut mixer, 480, Some(1));
    audio.set_time(None);
    audio.play(s, Play::default());
    audio.flush();
    let out = mix(&mut mixer, 480, Some(10_000_000));
    assert!(out[0] > 0.2, "started at the block's first frame");
}

#[test]
fn stop_fades_over_five_ms() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![16_384; 48_000]));
    audio.sync(&mut sounds);
    let v = audio.play(s, Play::default());
    audio.flush();
    mix(&mut mixer, 100, None);
    audio.stop(v);
    audio.flush();
    let out = mix(&mut mixer, 480, None);
    let level = 0.5 * CENTRE;
    assert!(
        (out[0] - level).abs() < 0.01,
        "fade starts at the level: {}",
        out[0]
    );
    // Falls steadily, gone after 240 frames.
    assert!(out[120 * 2] < level * 0.6 && out[120 * 2] > level * 0.4);
    assert!(out[240 * 2..].iter().all(|&x| x.abs() < 1e-6));
    frame(&mut audio);
    assert!(!audio.is_playing(v));
}

#[test]
fn the_instance_limit_stops_the_oldest() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![1_000; 48_000]));
    sounds.set_settings(
        s,
        SoundSettings {
            max_instances: 2,
            ..SoundSettings::default()
        },
    );
    audio.sync(&mut sounds);
    let a = audio.play(s, Play::default());
    audio.flush();
    mix(&mut mixer, 480, None);
    let b = audio.play(s, Play::default());
    audio.flush();
    mix(&mut mixer, 480, None);
    let c = audio.play(s, Play::default());
    audio.flush();
    mix(&mut mixer, 480, None);
    frame(&mut audio);
    assert_eq!(audio.stats().stolen, 1);
    assert!(!audio.is_playing(a) && audio.is_playing(b) && audio.is_playing(c));
}

#[test]
fn past_the_mixed_limit_the_quietest_go_virtual_and_come_back() {
    let config = AudioConfig {
        voices: 4,
        ..AudioConfig::default()
    };
    let (mut audio, mut mixer, mut sounds) = setup(&config);
    let long = sounds.add(SoundData::pcm(1, vec![1_000; 48_000]));
    let short = sounds.add(SoundData::pcm(1, vec![1_000; 4_800]));
    audio.sync(&mut sounds);
    // Four loud short voices and four quiet long ones.
    for _ in 0..4 {
        audio.play(short, Play::default().volume(1.0).pan(0.01));
    }
    let quiet: Vec<Voice> = (0..4)
        .map(|i| {
            #[allow(clippy::cast_precision_loss, reason = "test numbers")]
            audio.play(long, Play::default().volume(0.1).pan(i as f32 * 0.1))
        })
        .collect();
    audio.flush();
    mix(&mut mixer, 480, None);
    frame(&mut audio);
    assert_eq!((audio.stats().mixed, audio.stats().virtual_voices), (4, 4));
    // The loud ones end; the quiet ones are heard, 100 ms further in.
    for _ in 0..12 {
        mix(&mut mixer, 480, None);
    }
    frame(&mut audio);
    assert_eq!((audio.stats().mixed, audio.stats().virtual_voices), (4, 0));
    assert!(quiet.iter().all(|&v| audio.is_playing(v)));
}

#[test]
fn a_loop_wraps_without_a_gap() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let pcm = ramp(300);
    let s = sounds.add(SoundData::pcm(1, pcm.clone()));
    audio.sync(&mut sounds);
    let v = audio.play(s, Play::default().looping(true));
    audio.flush();
    let out = mix(&mut mixer, 1_000, None);
    for i in 0..1_000 {
        let want = f32::from(pcm[i % 300]) / 32768.0 * CENTRE;
        assert!((out[i * 2] - want).abs() < 1e-6, "frame {i}");
    }
    frame(&mut audio);
    assert!(audio.is_playing(v));
}

#[test]
fn pitch_changes_the_length() {
    for (pitch, frames) in [(2.0, 500), (0.5, 2_000)] {
        let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
        let s = sounds.add(SoundData::pcm(1, vec![8_000; 1_000]));
        audio.sync(&mut sounds);
        audio.play(s, Play::default().pitch(pitch));
        audio.flush();
        let out = mix(&mut mixer, 3_000, None);
        let heard = out
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|f| f[0].abs() > 0.01)
            .count();
        assert!(heard.abs_diff(frames) <= 2, "pitch {pitch}: {heard} frames");
    }
}

#[test]
fn pitched_voices_interpolate_smoothly() {
    // A slow sine played at 1.5×: the result is a sine of 1.5× the
    // frequency, without steps.
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "test signal"
    )]
    let pcm: Vec<i16> = (0..9_600)
        .map(|i| (kiln_math::sin_cos(i as f32 * 0.01).0 * 20_000.0) as i16)
        .collect();
    let s = sounds.add(SoundData::pcm(1, pcm));
    audio.sync(&mut sounds);
    audio.play(s, Play::default().pitch(1.5));
    audio.flush();
    let out = mix(&mut mixer, 4_000, None);
    for i in 10..4_000 {
        #[allow(clippy::cast_precision_loss, reason = "test signal")]
        let want = kiln_math::sin_cos(i as f32 * 0.015).0 * 20_000.0 / 32768.0 * CENTRE;
        assert!(
            (out[i * 2] - want).abs() < 2e-3,
            "frame {i}: {} vs {want}",
            out[i * 2]
        );
    }
}

#[test]
fn qoa_plays_what_it_decodes_to() {
    for channels in [1u8, 2] {
        let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
        let frames = 12_000;
        #[allow(clippy::cast_possible_truncation, reason = "test signal")]
        let pcm: Vec<i16> = (0..frames * usize::from(channels))
            .map(|i| ((i * 31) % 16_000) as i16 - 8_000)
            .collect();
        let data = SoundData::qoa(channels, &pcm);
        let Samples::Qoa { states, slices } = &data.samples else {
            unreachable!()
        };
        let enc = kiln_format::qoa::Encoded {
            states: states.to_vec(),
            slices: slices.to_vec(),
        };
        let decoded = kiln_format::qoa::decode(&enc, usize::from(channels), frames);
        let s = sounds.add(data);
        audio.sync(&mut sounds);
        audio.play(s, Play::default());
        audio.flush();
        // In uneven blocks, so reads straddle slices and QOA frames.
        let mut out = Vec::new();
        for n in [333, 480, 1_000, 7, 5_120, 6_000] {
            out.extend(mix(&mut mixer, n, None));
        }
        let g = if channels == 1 { CENTRE } else { 1.0 };
        for i in 0..frames {
            let (l, r) = if channels == 1 {
                (decoded[i], decoded[i])
            } else {
                (decoded[i * 2], decoded[i * 2 + 1])
            };
            assert!(
                (out[i * 2] - f32::from(l) / 32768.0 * g).abs() < 1e-5,
                "frame {i}"
            );
            assert!(
                (out[i * 2 + 1] - f32::from(r) / 32768.0 * g).abs() < 1e-5,
                "frame {i}"
            );
        }
    }
}

use crate::sound::Samples;

#[test]
fn placed_sounds_pan_and_fade_with_distance() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![16_384; 4_800]));
    audio.sync(&mut sounds);
    // The listener at the origin facing -Z: +X is to the right.
    audio.set_listener(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
    audio.play(s, Play::at(Vec3::new(1.0, 0.0, 0.0)));
    audio.flush();
    let right = mix(&mut mixer, 480, None);
    assert!(
        right[1] > 0.49 && right[0].abs() < 1e-3,
        "{:?}",
        &right[..2]
    );
    // Ahead at 4 m: centred, a quarter as loud (min 1, rolloff 1).
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![16_384; 4_800]));
    audio.sync(&mut sounds);
    audio.set_listener(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
    audio.play(s, Play::at(Vec3::new(0.0, 0.0, -4.0)));
    audio.flush();
    let ahead = mix(&mut mixer, 480, None);
    let want = 0.5 * CENTRE / 4.0;
    assert!(
        (ahead[0] - want).abs() < 1e-3 && (ahead[1] - want).abs() < 1e-3,
        "{:?}",
        &ahead[..2]
    );
}

#[test]
fn the_camera_is_the_listener_until_the_game_sets_one() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![16_384; 4_800]));
    audio.sync(&mut sounds);
    // A camera at x = 10 looking down -Z: a sound at x = 11 is to its right.
    let view = kiln_math::Mat4::look_at_rh(
        Vec3::new(10.0, 0.0, 0.0),
        Vec3::new(10.0, 0.0, -1.0),
        Vec3::Y,
    );
    audio.follow_camera(&view);
    audio.play(s, Play::at(Vec3::new(11.0, 0.0, 0.0)));
    audio.flush();
    let out = mix(&mut mixer, 480, None);
    assert!(out[1] > 0.49 && out[0].abs() < 1e-3, "{:?}", &out[..2]);
}

#[test]
fn pause_holds_the_ticks_sounds_and_not_the_music() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![16_384; 48_000]));
    audio.sync(&mut sounds);
    let fx = audio.play(s, Play::default().pan(-1.0));
    let music = audio.play(s, Play::music().pan(1.0));
    audio.flush();
    mix(&mut mixer, 480, None);
    audio.pause_ticks(true);
    audio.flush();
    let fading = mix(&mut mixer, 480, None);
    assert!(
        fading[0] > 0.4 && fading[958].abs() < 0.01,
        "fades out over the block"
    );
    let held = mix(&mut mixer, 480, None);
    assert!(
        held.as_chunks::<2>()
            .0
            .iter()
            .all(|f| f[0].abs() < 1e-6 && f[1] > 0.4)
    );
    audio.pause_ticks(false);
    audio.flush();
    let back = mix(&mut mixer, 480, None);
    assert!(back[958] > 0.4, "back after a block's fade in");
    // A reset stops the effects; the music plays on.
    audio.stop_ticks();
    for _ in 0..3 {
        mix(&mut mixer, 480, None);
    }
    frame(&mut audio);
    assert!(!audio.is_playing(fx) && audio.is_playing(music));
}

#[test]
fn the_same_sound_twice_in_a_tick_plays_once_louder() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![8_192; 480]));
    audio.sync(&mut sounds);
    mix(&mut mixer, 480, Some(1));
    audio.set_time(Some(1));
    let a = audio.play(s, Play::default());
    let b = audio.play(s, Play::default());
    let c = audio.play(s, Play::default().pitch(1.5));
    audio.flush();
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(audio.pending.len(), 0);
    audio.set_time(None);
    audio.stop(c);
    audio.flush();
    let out = mix(&mut mixer, 2_000, Some(20_000_000));
    let peak = out.iter().fold(0.0f32, |m, &x| m.max(x));
    let want = 0.25 * CENTRE * std::f32::consts::SQRT_2;
    assert!((peak - want).abs() < 0.01, "{peak} vs {want}");
}

#[test]
fn the_limiter_never_lets_the_mix_clip() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![30_000; 9_600]));
    sounds.set_settings(
        s,
        SoundSettings {
            max_instances: 0,
            ..SoundSettings::default()
        },
    );
    audio.sync(&mut sounds);
    for i in 0..40 {
        #[allow(clippy::cast_precision_loss, reason = "test numbers")]
        audio.play(s, Play::default().pitch(1.0 + i as f32 * 0.001));
    }
    audio.flush();
    let out = mix(&mut mixer, 4_800, None);
    assert!(out.iter().all(|x| x.abs() <= 0.98 + 1e-6));
    assert!(mixer.take_limiter_least() < 0.1);
}

#[test]
fn a_reload_cuts_old_voices_and_frees_the_old_samples() {
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    let s = sounds.add(SoundData::pcm(1, vec![1_000; 48_000]));
    audio.sync(&mut sounds);
    let v = audio.play(s, Play::default());
    audio.flush();
    mix(&mut mixer, 480, None);
    sounds.set_data(s, SoundData::pcm(1, vec![2_000; 100]));
    audio.sync(&mut sounds);
    mix(&mut mixer, 480, None);
    frame(&mut audio);
    assert!(!audio.is_playing(v));
    // The new samples play.
    audio.play(s, Play::default());
    audio.flush();
    let out = mix(&mut mixer, 480, None);
    assert!((out[0] - 2_000.0 / 32768.0 * CENTRE).abs() < 1e-6);
    // Removed: plays are silent, and counted.
    sounds.remove(s);
    audio.sync(&mut sounds);
    audio.play(s, Play::default());
    audio.flush();
    mix(&mut mixer, 480, None);
    frame(&mut audio);
    assert_eq!(audio.stats().silent_plays, 1);
    assert_eq!(audio.stats().voices_in_use, 0);
}

#[test]
fn no_device_still_takes_loads_and_ends_voices() {
    let config = AudioConfig {
        device: false,
        ..AudioConfig::default()
    };
    let mut audio = Audio::new(&config);
    let mut sounds = Sounds::new();
    let s = sounds.add(SoundData::pcm(1, vec![1; 100]));
    audio.sync(&mut sounds);
    let v = audio.play(s, Play::default());
    audio.flush();
    audio.begin_frame();
    audio.begin_frame();
    assert!(!audio.is_playing(v));
    assert_eq!(audio.stats().silent_plays, 0, "the load landed first");
}

#[test]
fn the_converter_keeps_a_tone() {
    // A 1 kHz tone mixed at 48 kHz, played on a 44.1 kHz device.
    let (mut audio, mut mixer, mut sounds) = setup(&AudioConfig::default());
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "test signal"
    )]
    let pcm: Vec<i16> = (0..48_000)
        .map(|i| {
            (kiln_math::sin_cos(i as f32 * std::f32::consts::TAU * 1_000.0 / 48_000.0).0 * 16_000.0)
                as i16
        })
        .collect();
    let s = sounds.add(SoundData::pcm(1, pcm));
    audio.sync(&mut sounds);
    audio.play(s, Play::default().pan(-1.0));
    audio.flush();
    let mut r = Resampler::new(44_100);
    let mut out = vec![0.0; 8_820 * 2];
    r.process(&mut out, &mut mixer, None);
    // Against the exact tone at 44.1 kHz, after the filter's delay: its
    // centre tap is 15 frames into a window that starts 32 frames of
    // silence early.
    let delay = 17.0 / 48_000.0;
    let mut err = 0.0f64;
    let mut sig = 0.0f64;
    for i in 200..8_000 {
        #[allow(clippy::cast_precision_loss, reason = "test signal")]
        let t = i as f32 / 44_100.0 - delay;
        let want = kiln_math::sin_cos(t * std::f32::consts::TAU * 1_000.0).0 * 16_000.0 / 32768.0;
        sig += f64::from(want * want);
        let d = f64::from(out[i * 2] - want);
        err += d * d;
    }
    // Better than 60 dB (a ratio of a million).
    assert!(sig / err > 1e6, "signal/error {}", sig / err);
}

#[test]
fn random_commands_end_every_voice_exactly_once() {
    for seed in 0..20 {
        let config = AudioConfig {
            voices: 8,
            max_voices: 32,
            commands: 64,
            ..AudioConfig::default()
        };
        let (mut audio, mut mixer, mut sounds) = setup(&config);
        let mut rng = Rng::new(seed);
        let mut handles = Vec::new();
        for i in 0..4 {
            let n = 100 + rng.below(3_000) as usize;
            let data = if i % 2 == 0 {
                SoundData::pcm(1 + (i / 2) as u8, ramp(n * (1 + i / 2)))
            } else {
                SoundData::qoa(1 + (i / 3) as u8, &ramp(n * (1 + i / 3)))
            };
            handles.push(sounds.add(data));
        }
        audio.sync(&mut sounds);
        let mut voices = Vec::new();
        let mut now = 1u64;
        for _ in 0..400 {
            if rng.chance(0.5) {
                audio.set_time(Some(
                    now.saturating_sub(rng.below(30_000_000).into()).max(1),
                ));
            } else {
                audio.set_time(None);
            }
            for _ in 0..rng.below(6) {
                let h = handles[rng.below(4) as usize];
                let play = Play {
                    volume: rng.range_f32(0.0, 1.5),
                    pitch: if rng.chance(0.5) {
                        1.0
                    } else {
                        rng.range_f32(0.1, 5.0)
                    },
                    pan: rng.range_f32(-1.0, 1.0),
                    position: rng.chance(0.3).then(|| {
                        Vec3::new(rng.range_f32(-50.0, 50.0), 0.0, rng.range_f32(-50.0, 50.0))
                    }),
                    looping: rng.chance(0.2),
                    bus: Bus::ALL[rng.below(4) as usize],
                };
                let v = audio.play(h, play);
                if !v.is_none() {
                    voices.push(v);
                }
            }
            if !voices.is_empty() {
                let v = voices[rng.below(voices.len() as u32) as usize];
                match rng.below(6) {
                    0 => audio.stop(v),
                    1 => audio.set_volume(v, rng.range_f32(0.0, 2.0)),
                    2 => audio.set_pitch(v, rng.range_f32(0.0, 6.0)),
                    3 => audio.set_position(v, Vec3::new(rng.range_f32(-9.0, 9.0), 0.0, 0.0)),
                    4 => audio.pause_ticks(rng.chance(0.5)),
                    _ => {}
                }
            }
            if rng.chance(0.02) {
                audio.stop_ticks();
            }
            if rng.chance(0.02) {
                let h = handles[rng.below(4) as usize];
                sounds.set_data(h, SoundData::pcm(1, ramp(50 + rng.below(500) as usize)));
                audio.sync(&mut sounds);
            }
            audio.flush();
            let n = 1 + rng.below(1_500) as usize;
            let out = mix(&mut mixer, n, Some(now));
            assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
            now += 10_000_000;
            frame(&mut audio);
            voices.retain(|&v| audio.is_playing(v));
        }
        // Everything stopped and played out: every handle comes back.
        audio.pause_ticks(false);
        for &v in &voices {
            audio.stop(v);
        }
        audio.set_time(None);
        audio.flush();
        for _ in 0..4 {
            mix(&mut mixer, 1_000, Some(now));
            now += 10_000_000;
        }
        frame(&mut audio);
        assert_eq!(audio.stats().voices_in_use, 0, "seed {seed}");
        assert_eq!(mixer.active_voices(), 0, "seed {seed}");
        assert_eq!(audio.free.len(), 32, "seed {seed}");
    }
}
