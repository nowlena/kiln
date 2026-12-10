//! The real sound device (D124, D128, D130), for measurements on the
//! machine: opens the default output, plays a click on every tick and a
//! few long voices, **with the master volume at 0** (nothing is heard),
//! while "frames" run ticks the way the runtime does, at 144 Hz, 60 Hz,
//! uncapped and swinging between 4 and 40 ms. Prints, per pacing: the
//! callbacks' period and mix time, the start delay the audio thread
//! chose, commands that came late, and heap allocations outside the
//! device thread (its own are `Scope::Audio`): the callback must make 0.
//!
//! Skipped unless `KILN_AUDIO_DEVICE=1` (it needs a sound device and
//! takes ~25 s):
//! `KILN_AUDIO_DEVICE=1 cargo wtest -p kiln-audio --test device`.

use kiln_alloc::{CountingAlloc, Scope};
use kiln_audio::{Audio, AudioConfig, Play, SoundData, Sounds};
use kiln_math::Rng;
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Frame pacings: a name and each frame's length.
fn pacing(name: &str, rng: &mut Rng) -> Duration {
    let ms = match name {
        "144 Hz" => 1_000.0 / 144.0,
        "60 Hz" => 1_000.0 / 60.0,
        "uncapped" => 2.5,
        _ => rng.range_f32(4.0, 40.0),
    };
    Duration::from_secs_f32(ms / 1_000.0)
}

#[allow(clippy::disallowed_methods, reason = "a measurement paces itself")]
fn now() -> Instant {
    Instant::now()
}

fn main() {
    if std::env::var_os("KILN_AUDIO_DEVICE").is_none() {
        println!("device: skipped (set KILN_AUDIO_DEVICE=1; it needs a sound device)");
        return;
    }
    let mut audio = Audio::new(&AudioConfig::default());
    audio.set_master_volume(0.0);
    let mut sounds = Sounds::new();
    let click = sounds.add(SoundData::from_f32(1, &[0.5; 480]));
    let long = sounds.add(SoundData::qoa(2, &vec![1_000i16; 48_000 * 4]));
    audio.sync(&mut sounds);
    audio.flush();
    // Wait for the device.
    let start = now();
    while audio.stats().device.is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "no sound device opened"
        );
        std::thread::sleep(Duration::from_millis(10));
        audio.begin_frame();
    }
    println!("device: {:?} (rate, channels)", audio.stats().device);
    std::thread::sleep(Duration::from_millis(300));
    audio.begin_frame();

    let tick_ns = 1e9 / 60.0;
    let mut rng = Rng::new(3);
    for name in ["144 Hz", "60 Hz", "uncapped", "swinging"] {
        // Fresh measures for this pacing.
        let mut delays: Vec<f32> = Vec::with_capacity(4_000);
        let late_before = audio.stats().late;
        let before = kiln_alloc::scoped_stats();
        let main_before = kiln_alloc::thread_stats().heap_requests();
        let mut settled_late = None;
        let (mut mix_max, mut mix_sum, mut blocks) = (0.0f32, 0.0f64, 0u64);
        let mut owed = 0.0f64;
        let mut last = now();
        let mut ticks = 0u64;
        let began = now();
        // Long voices underneath, as a game would have.
        for _ in 0..16 {
            audio.play(
                long,
                Play::default().looping(true).pitch(rng.range_f32(0.9, 1.1)),
            );
        }
        audio.flush();
        while began.elapsed() < Duration::from_secs(5) {
            // The first second: the delay adapts to the new pacing.
            if settled_late.is_none() && began.elapsed() > Duration::from_secs(1) {
                settled_late = Some(audio.stats().late);
            }
            let frame_start = kiln_trace::now();
            let t = now();
            owed += t.duration_since(last).as_secs_f64() * 60.0;
            last = t;
            audio.begin_frame();
            let st = audio.stats();
            mix_max = mix_max.max(st.mix_us);
            if st.blocks > 0 {
                mix_sum += f64::from(st.mix_us) * f64::from(st.blocks);
                blocks += u64::from(st.blocks);
                delays.push(st.delay_ms);
            }
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "ticks owed"
            )]
            let n = (owed as u32).min(8);
            owed -= f64::from(n);
            let alpha = owed.min(1.0);
            let per_tick = tick_ns / kiln_trace::ns_per_tick();
            for i in 0..n {
                let back = (alpha + f64::from(n - 1 - i)) * per_tick;
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "trace ticks"
                )]
                let at = frame_start.saturating_sub(back as u64).max(1);
                audio.set_time(Some(at));
                audio.play(click, Play::default());
                audio.flush();
                ticks += 1;
            }
            audio.set_time(None);
            // The frame's own work, then the wait for the next.
            let len = pacing(name, &mut rng);
            while t.elapsed() < len {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        audio.stop_ticks();
        std::thread::sleep(Duration::from_millis(50));
        audio.begin_frame();
        let after = kiln_alloc::scoped_stats();
        let main = kiln_alloc::thread_stats().heap_requests() - main_before;
        let kiln =
            after.scope(Scope::Kiln).heap_requests() - before.scope(Scope::Kiln).heap_requests();
        let dev =
            after.scope(Scope::Audio).heap_requests() - before.scope(Scope::Audio).heap_requests();
        delays.sort_by(f32::total_cmp);
        let pick = |q: f64| {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss,
                reason = "an index"
            )]
            let i = ((delays.len().max(1) - 1) as f64 * q) as usize;
            delays.get(i).copied().unwrap_or(0.0)
        };
        let late = audio.stats().late - late_before;
        let late_after_1s = audio.stats().late - settled_late.unwrap_or(late_before);
        #[allow(clippy::cast_precision_loss, reason = "counts")]
        let (mean, per_s) = (mix_sum / blocks.max(1) as f64, blocks as f64 / 5.0);
        println!(
            "device: {name:<9} {ticks} ticks; {per_s:.0} callbacks/s, mix {mean:.1} µs mean, {mix_max:.1} worst; \
             delay ms p1 {:.2} p50 {:.2} p99 {:.2}; late {late} ({:.2}%), {late_after_1s} after the first second; \
             allocations: main thread {main}, other threads (the callback) {}, device thread {dev}",
            pick(0.01),
            pick(0.5),
            pick(0.99),
            {
                #[allow(clippy::cast_precision_loss, reason = "counts")]
                let p = late as f64 * 100.0 / ticks.max(1) as f64;
                p
            },
            kiln - main,
        );
        assert_eq!(kiln - main, 0, "{name}: the callback allocated");
        assert_eq!(main, 0, "{name}: a frame allocated");
    }
    println!("device: ok");
}
