//! What recording, replaying and hashing cost. Run with
//! `cargo bench -p kiln-replay`.
//!
//! Each case runs many times and reports the best time per operation.
//! The input streams are D57's: idle, walking with mouse-look, and an
//! ARPG's cursor and clicks, an hour each (216,000 ticks).

use kiln_input::{Action, ActionMap, InputState, Key, MouseButton};
use kiln_math::{Rng, Vec2};
use kiln_replay::{Header, Recording, ReplayCursor, StateHasher, TickInput, TickWindow};
use std::hint::black_box;
use std::time::Instant;

fn bench(name: &str, ops: usize, reps: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..reps {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / ops as f64;
    if ns >= 10_000.0 {
        println!("  {name:<52} {:>9.2} us/op", ns / 1e3);
    } else {
        println!("  {name:<52} {ns:>9.2} ns/op");
    }
    ns
}

const TICKS: usize = 216_000;

fn header() -> Header {
    let mut actions = ActionMap::new();
    actions.bind(Action(0), Key::Space);
    Header {
        game: "bench".into(),
        build_id: String::new(),
        kiln_version: "0".into(),
        ticks_per_second: 60,
        seed: 1,
        actions,
    }
}

/// An hour of one kind of input.
#[allow(clippy::cast_precision_loss, reason = "small whole numbers")]
fn stream(kind: &str) -> Vec<TickInput> {
    let mut rng = Rng::new(7);
    let mut s = InputState::default();
    let mut cursor = Vec2::new(960.0, 540.0);
    let window = TickWindow {
        size: (1920, 1080),
        scale_factor: 1.0,
        focused: true,
        minimized: false,
        mouse_captured: kind == "look",
    };
    let keys = [Key::W, Key::A, Key::S, Key::D, Key::ShiftLeft];
    (0..TICKS)
        .map(|_| {
            s.end_tick();
            match kind {
                "look" => {
                    if rng.chance(1.0 / 60.0) {
                        let k = keys[rng.below(5) as usize];
                        let d = !s.is_down(k);
                        s.key_event(k, d);
                    }
                    if rng.chance(0.85) {
                        let x = rng.below(21) as f32 - 10.0;
                        let y = rng.below(9) as f32 - 4.0;
                        s.add_motion(Vec2::new(x, y));
                    }
                }
                "arpg" => {
                    if rng.chance(0.7) {
                        let x = rng.below(31) as f32 - 15.0;
                        let y = rng.below(31) as f32 - 15.0;
                        cursor += Vec2::new(x, y);
                        s.cursor_moved(cursor, true);
                    }
                    if rng.chance(1.0 / 40.0) {
                        let d = !s.is_mouse_down(MouseButton::Left);
                        s.button_event(MouseButton::Left, d);
                    }
                    if rng.chance(1.0 / 60.0) {
                        let k = [Key::Digit1, Key::Digit2, Key::Digit3][rng.below(3) as usize];
                        s.key_event(k, true);
                        s.key_event(k, false);
                    }
                }
                _ => {}
            }
            TickInput { input: s, window }
        })
        .collect()
}

fn main() {
    println!("kiln-replay benchmarks (release, this machine's CPU)");

    println!("recording (Recording::push, 216,000 ticks: an hour):");
    for kind in ["idle", "look", "arpg"] {
        let ticks = stream(kind);
        let mut rec = Recording::new(header());
        bench(&format!("push a tick: {kind}"), TICKS, 10, || {
            rec.restart(1);
            for (i, t) in ticks.iter().enumerate() {
                rec.push(t, i as u64);
            }
        });
        #[allow(clippy::cast_precision_loss, reason = "sizes")]
        let per_tick = rec.input_bytes() as f64 / TICKS as f64;
        println!(
            "  {:<52} {per_tick:>9.2} B/tick ({:.2} MB an hour with hashes)",
            format!("  size: {kind}"),
            (rec.input_bytes() + 8 * TICKS) as f64 / 1e6
        );
        bench(&format!("read a tick back: {kind}"), TICKS, 10, || {
            let mut c = ReplayCursor::new();
            while let Some(t) = c.next(&rec) {
                black_box(t);
            }
        });
        if kind == "look" {
            // P3 (D90): a push that starts a new block allocates 1 MB and
            // copies nothing; with doubling it copied the whole buffer.
            let mut worst = [0.0f64; 2];
            for _ in 0..5 {
                let mut fresh = Recording::new(header());
                let (mut slowest, mut typical) = (0.0f64, f64::MAX);
                for (i, t) in ticks.iter().enumerate() {
                    #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
                    let at = Instant::now();
                    fresh.push(t, i as u64);
                    let ns = at.elapsed().as_secs_f64() * 1e9;
                    slowest = slowest.max(ns);
                    typical = typical.min(ns);
                }
                black_box(&fresh);
                worst[0] = worst[0].max(slowest);
                worst[1] = typical;
            }
            println!(
                "  {:<52} {:>9.2} us (fastest {:.0} ns, timer included)",
                "slowest single push in an hour (a new block)",
                worst[0] / 1e3,
                worst[1]
            );
            let mut file = Vec::new();
            bench("write an hour's replay file", 1, 10, || {
                file.clear();
                rec.write(&mut file);
            });
            println!(
                "  {:<52} {:>9.2} MB",
                "  file size",
                file.len() as f64 / 1e6
            );
            bench("read an hour's replay file (and check it)", 1, 10, || {
                black_box(Recording::read(&file).expect("reads"));
            });
        }
    }

    println!("state hash (StateHasher):");
    // 1,000 monsters × 16 fields: 64 KB.
    let cols: Vec<Vec<f32>> = (0..16)
        .map(|c| {
            (0..1000u16)
                .map(|i| f32::from(i) * 0.25 + f32::from(c as u16))
                .collect()
        })
        .collect();
    let mut h = StateHasher::new();
    bench("64 KB as 16 f32 slices", 1, 2000, || {
        h.reset();
        for c in &cols {
            h.write_f32s(black_box(c));
        }
        black_box(h.finish());
    });
    // The same state as 1,000 structs, written field by field.
    let monsters: Vec<[f32; 16]> = (0..1000)
        .map(|i| std::array::from_fn(|c| cols[c][i]))
        .collect();
    bench("64 KB field by field (16,000 write_f32)", 1, 2000, || {
        h.reset();
        for m in black_box(&monsters) {
            for &x in m {
                h.write_f32(x);
            }
        }
        black_box(h.finish());
    });
    let big: Vec<f32> = (0..262_144u32).map(|i| i as f32).collect();
    bench("1 MB as one slice", 1, 200, || {
        h.reset();
        h.write_f32s(black_box(&big));
        black_box(h.finish());
    });
    // P1 (D90): a chunk of the sandbox's crowd, 2,048 monsters of nine
    // floats, hashed three ways. ns per monster.
    let crowd: Vec<[f32; 9]> = (0..2048u16)
        .map(|i| std::array::from_fn(|c| f32::from(i) * 0.5 + c as f32))
        .collect();
    bench(
        "2,048 × [f32; 9], write_f32s per monster",
        2048,
        2000,
        || {
            h.reset();
            for m in black_box(&crowd) {
                h.write_f32s(m);
            }
            black_box(h.finish());
        },
    );
    bench(
        "2,048 × [f32; 9], staged by 56 monsters",
        2048,
        2000,
        || {
            h.reset();
            for group in black_box(&crowd).chunks(56) {
                let mut stage = [0.0f32; 9 * 56];
                for (d, m) in stage.as_chunks_mut::<9>().0.iter_mut().zip(group) {
                    *d = *m;
                }
                h.write_f32s(&stage[..9 * group.len()]);
            }
            black_box(h.finish());
        },
    );
    bench("2,048 × [f32; 9], one slice", 2048, 2000, || {
        h.reset();
        h.write_f32s(black_box(crowd.as_flattened()));
        black_box(h.finish());
    });
    bench(
        "the sandbox's state (a few dozen bytes)",
        1,
        100_000,
        || {
            h.reset();
            for _ in 0..2 {
                h.write_vec3(black_box(Vec3::ONE));
                h.write_f32s(black_box(&[0.1, 0.2, 0.3, 0.4]));
            }
            h.write_f32s(black_box(&[1.0, 1.0]));
            h.write_usize(black_box(4096));
            h.write_bool(black_box(true));
            black_box(h.finish());
        },
    );
}

use kiln_math::Vec3;
