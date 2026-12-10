//! The audio thread allocates nothing (D125, D129): a mixer on its own
//! thread, as cpal's callback would run it, takes every kind of command
//! (plays of PCM and QOA, mono and stereo, pitched, placed, looping;
//! stops, volume, pitch, position, listener, buses, master, pause, stop
//! ticks, settings, reloads, removals) while mixing, and its thread
//! makes no heap allocation after the first block. The game's side makes
//! none either, outside the reloads that give it new samples.
//!
//! Its own program: libtest's threads allocate.

use kiln_alloc::CountingAlloc;
use kiln_audio::{Audio, AudioConfig, Bus, Play, SoundData, SoundSettings, Sounds, Voice};
use kiln_math::{Rng, Vec3};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn tone(frames: usize, channels: usize, seed: u64) -> Vec<i16> {
    let mut rng = Rng::new(seed);
    (0..frames * channels)
        .map(|_| rng.range_i32(-12_000, 12_000) as i16)
        .collect()
}

fn main() {
    let config = AudioConfig {
        voices: 16,
        max_voices: 64,
        ..AudioConfig::default()
    };
    let (mut audio, mut mixer) = Audio::headless(&config);
    let mut sounds = Sounds::new();
    let handles = [
        sounds.add(SoundData::pcm(1, tone(4_800, 1, 1))),
        sounds.add(SoundData::pcm(2, tone(9_600, 2, 2))),
        sounds.add(SoundData::qoa(1, &tone(30_000, 1, 3))),
        sounds.add(SoundData::qoa(2, &tone(20_000, 2, 4))),
    ];
    audio.sync(&mut sounds);

    let stop = Arc::new(AtomicBool::new(false));
    let blocks = Arc::new(AtomicU64::new(0));
    let (s, b) = (stop.clone(), blocks.clone());
    let audio_thread = std::thread::spawn(move || {
        let mut out = vec![0.0f32; 1_024 * 2];
        let mut now = 1u64;
        // The first block: anything lazily made on first use.
        mixer.mix(&mut out[..960], Some(now));
        let before = kiln_alloc::thread_stats();
        let mut n = 0usize;
        while !s.load(Relaxed) {
            now += 10_000_000;
            // Device-like block sizes, and a second call in a callback.
            let len = [441, 480, 512, 1_024, 128][n % 5];
            mixer.mix(&mut out[..len * 2], Some(now));
            if n.is_multiple_of(7) {
                mixer.mix(&mut out[..256], None);
            }
            n += 1;
            b.fetch_add(1, Relaxed);
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        let after = kiln_alloc::thread_stats();
        (after.heap_requests() - before.heap_requests(), mixer)
    });

    let mut rng = Rng::new(9);
    let mut voices: Vec<Voice> = Vec::with_capacity(256);
    let mut game_allocs = 0u64;
    let mut reloads = 0;
    let mut now = 1u64;
    // Warm up: the first frame's end reports and trace names.
    audio.begin_frame();
    for round in 0..3_000u32 {
        let reload = round % 250 == 249;
        let before = kiln_alloc::thread_stats().heap_requests();
        now += 7_000_000;
        audio.set_time(Some(now));
        for _ in 0..rng.below(4) {
            let h = handles[rng.below(4) as usize];
            let mut play = Play {
                volume: rng.range_f32(0.1, 1.0),
                pitch: if rng.chance(0.5) {
                    1.0
                } else {
                    rng.range_f32(0.5, 2.0)
                },
                pan: rng.range_f32(-1.0, 1.0),
                position: None,
                looping: rng.chance(0.1),
                bus: Bus::ALL[rng.below(4) as usize],
            };
            if rng.chance(0.4) {
                play.position = Some(Vec3::new(
                    rng.range_f32(-30.0, 30.0),
                    0.0,
                    rng.range_f32(-30.0, 30.0),
                ));
            }
            let v = audio.play(h, play);
            if !v.is_none() && voices.len() < voices.capacity() {
                voices.push(v);
            }
        }
        if !voices.is_empty() {
            let v = voices[rng.below(voices.len() as u32) as usize];
            match rng.below(5) {
                0 => audio.stop(v),
                1 => audio.set_volume(v, rng.range_f32(0.0, 1.0)),
                2 => audio.set_pitch(v, rng.range_f32(0.5, 2.0)),
                3 => audio.set_position(v, Vec3::new(rng.range_f32(-9.0, 9.0), 0.0, 0.0)),
                _ => {}
            }
        }
        audio.flush();
        audio.set_time(None);
        match round % 50 {
            10 => audio.pause_ticks(true),
            20 => audio.pause_ticks(false),
            30 => audio.set_bus_volume(Bus::Effects, rng.range_f32(0.2, 1.0)),
            40 => audio.set_master_volume(rng.range_f32(0.5, 1.0)),
            45 => audio.stop_ticks(),
            _ => {}
        }
        audio.set_listener(
            Vec3::new(rng.range_f32(-5.0, 5.0), 0.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::Y,
        );
        if round % 100 == 5 {
            let h = handles[rng.below(4) as usize];
            sounds.set_settings(
                h,
                SoundSettings {
                    max_instances: 1 + rng.below(4) as u16,
                    ..SoundSettings::default()
                },
            );
            audio.sync(&mut sounds);
        }
        audio.flush();
        audio.begin_frame();
        voices.retain(|&v| audio.is_playing(v));
        if reload {
            // New samples are a load: they allocate on the game's side
            // (not counted), never on the audio thread.
            let i = rng.below(4) as usize;
            sounds.set_data(
                handles[i],
                SoundData::pcm(1, tone(2_000, 1, u64::from(round))),
            );
            audio.sync(&mut sounds);
            reloads += 1;
        } else {
            game_allocs += kiln_alloc::thread_stats().heap_requests() - before;
        }
        std::thread::sleep(std::time::Duration::from_micros(300));
    }
    stop.store(true, Relaxed);
    let (audio_allocs, mixer) = audio_thread.join().expect("the audio thread");
    let blocks = blocks.load(Relaxed);
    println!(
        "{blocks} blocks mixed, {reloads} reloads: {audio_allocs} allocations on the audio thread, \
         {game_allocs} on the game's side; voices in use at the end {}",
        mixer.active_voices()
    );
    assert!(blocks > 1_000, "the audio thread ran ({blocks} blocks)");
    assert_eq!(audio_allocs, 0, "the audio thread allocated");
    assert_eq!(game_allocs, 0, "the game's side allocated");
    println!("ok");
}
