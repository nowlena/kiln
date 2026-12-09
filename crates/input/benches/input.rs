//! What a tick's input work costs. Run with `cargo bench -p kiln-input`.
//!
//! Each case runs many times and reports the best time per operation, in
//! nanoseconds. D47 promised "a few dozen bindings cost well under a
//! microsecond a tick": the evaluate rows check it.

use kiln_input::{Action, ActionMap, ActionState, Axis, InputState, Key, MouseButton};
use kiln_math::{Rng, Vec2};
use std::hint::black_box;
use std::time::Instant;

fn bench(name: &str, ops: usize, mut f: impl FnMut()) {
    let mut best = f64::MAX;
    for _ in 0..25 {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / ops as f64;
    println!("  {name:<52} {ns:>8.2} ns/op");
}

/// `n` bindings: three in four are buttons (keys, then mouse buttons), the
/// rest key-pair axes.
fn map(n: usize) -> ActionMap {
    let mut m = ActionMap::new();
    for i in 0..n {
        let k = Key::ALL[i % Key::ALL.len()];
        if i % 4 == 3 {
            let k2 = Key::ALL[(i + 40) % Key::ALL.len()];
            m.bind_axis(Axis((i % 8) as u8), k, k2);
        } else if i % 8 == 6 {
            m.bind(Action((i % 64) as u8), MouseButton::ALL[i % 5]);
        } else {
            m.bind(Action((i % 64) as u8), k);
        }
    }
    m
}

fn main() {
    const N: usize = 10_000;
    let mut rng = Rng::new(7);
    // A few keys held, as in play.
    let mut input = InputState::default();
    for _ in 0..6 {
        input.key_event(Key::ALL[rng.below(Key::ALL.len() as u32) as usize], true);
    }
    input.button_event(MouseButton::Left, true);

    println!("kiln-input benchmarks (release, this machine's CPU)");
    println!("actions (one evaluate per tick):");
    for n in [8, 32, 64, 128] {
        let m = map(n);
        let mut state = ActionState::default();
        bench(&format!("ActionMap::evaluate, {n} bindings"), N, || {
            for _ in 0..N {
                m.evaluate(black_box(&input), &mut state);
            }
            black_box(&state);
        });
    }

    println!("input state:");
    let keys: Vec<(Key, bool)> = (0..N)
        .map(|_| {
            (
                Key::ALL[rng.below(Key::ALL.len() as u32) as usize],
                rng.chance(0.5),
            )
        })
        .collect();
    let mut s = InputState::default();
    bench("InputState::key_event", N, || {
        for &(k, d) in black_box(&keys) {
            s.key_event(k, d);
        }
        black_box(&s);
    });
    let frame = input;
    let mut tick = InputState::default();
    bench(
        "InputState::accumulate (one frame into the tick)",
        N,
        || {
            for _ in 0..N {
                tick.accumulate(black_box(&frame));
            }
            black_box(&tick);
        },
    );
    let moves: Vec<Vec2> = (0..N)
        .map(|_| Vec2::new(rng.range_f32(0.0, 1920.0), rng.range_f32(0.0, 1080.0)))
        .collect();
    bench("InputState::cursor_moved", N, || {
        for &p in black_box(&moves) {
            s.cursor_moved(p, true);
        }
        black_box(&s);
    });
    bench("InputState::end_tick", N, || {
        for _ in 0..N {
            black_box(&mut s).end_tick();
        }
    });
}
