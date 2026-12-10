//! D138's budget: once warmed up, Strike Flight's frames allocate nothing
//! in kiln's or the game's own code (`Scope::Kiln`), through the screens
//! and a run: the title, Enter, flying and firing through waves, bombs, a
//! pause and back, and ending on the game-over screen and its replay.
//!
//! Runs the real `Runner` drawing offscreen (on a GPU when there is one,
//! llvmpipe in WSL). No test harness (`harness = false`): libtest's own
//! threads would allocate while it counts.

use kiln::alloc::{CountingAlloc, Scope};
use kiln::input::{InputState, Key};
use kiln::platform::{AllocCounters, Frame, FrameHandler, WindowState};
use kiln::render::{Gpu, Offscreen};
use kiln::runtime::Runner;
use std::time::Duration;
use strike_flight::{Screen, StrikeFlight};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Frames before counting: the first frames build GPU objects.
const WARM_UP: u64 = 10;

fn main() {
    let before = kiln::alloc::stats().allocs;
    std::hint::black_box(Box::new(1u8));
    assert!(
        kiln::alloc::stats().allocs > before,
        "nothing counted: is CountingAlloc installed?"
    );
    let gpu = match Gpu::headless() {
        Ok(g) => Some(g),
        Err(e) if std::env::var_os("KILN_REQUIRE_GPU").is_none() => {
            println!("zero_alloc: no GPU ({e}); checking the frames without drawing");
            None
        }
        Err(e) => panic!("KILN_REQUIRE_GPU is set, but {e}"),
    };
    let target = gpu.as_ref().map(|g| Offscreen::new(g, 960, 540));

    // 1. The real level: the title, Enter, waves, bombs, a pause (Esc)
    //    and back (Enter).
    let mut game = StrikeFlight::new();
    drive(
        gpu.as_ref(),
        target.as_ref(),
        &mut game,
        2_400,
        |i, _, input| {
            input.key_event(Key::Enter, i == 5 || i == 1_400);
            input.key_event(Key::Escape, i == 1_200);
            bot(i, input);
        },
    );
    println!(
        "zero_alloc: the level: score {}, {} kills, tick {}, screen {:?}",
        game.sim.score, game.sim.kills, game.sim.tick, game.screen
    );
    assert!(
        game.sim.kills > 20,
        "the run played: {} kills",
        game.sim.kills
    );
    if gpu.is_some() {
        assert_eq!(
            game.screen,
            Screen::Playing,
            "Enter started the run and resumed it"
        );
    }

    // 2. Straight to the boss (its densest patterns), on to game over,
    //    "watch" (R), skip it (Space), then back to the title (Esc). The
    //    keys follow the runner: paused means a menu is up.
    let mut game = StrikeFlight::new();
    let level = "speed 3\n10 boss 0 boss boss3 hold=-4.5\n";
    game.script = strike_flight::level::Script::parse(level, strike_flight::level::PATTERNS)
        .expect("the boss level parses");
    let (mut paused_for, mut watched, mut watching_for) = (0, false, 0);
    drive(
        gpu.as_ref(),
        target.as_ref(),
        &mut game,
        3_000,
        |i, runner, input| {
            input.key_event(Key::Enter, i == 5);
            let paused = runner.paused() && i > 5;
            paused_for = if paused { paused_for + 1 } else { 0 };
            watching_for = if runner.replay_progress().is_some() {
                watching_for + 1
            } else {
                0
            };
            input.key_event(Key::R, !watched && paused_for == 30);
            watched |= paused_for == 30;
            input.key_event(Key::Space, watching_for == 120);
            // Back on the game-over screen after the replay: to the title.
            let replayed = runner.last_replay().is_some();
            input.key_event(Key::Escape, replayed && paused_for == 30);
            if !paused && watching_for == 0 {
                bot(i, input);
            }
        },
    );
    println!(
        "zero_alloc: the boss: score {}, tick {}, screen {:?}, phase {:?}",
        game.sim.score, game.sim.tick, game.screen, game.sim.phase
    );
    if gpu.is_some() {
        assert!(watched, "the run ended and was watched");
        assert_eq!(game.screen, Screen::Title, "Esc went back to the title");
    }
}

/// Weaves low across the screen, firing, a bomb now and then.
fn bot(i: u64, input: &mut InputState) {
    input.key_event(Key::Z, i > 5);
    let lane = (i + 150) % 600;
    input.key_event(Key::ShiftLeft, true);
    input.key_event(Key::Left, lane >= 300);
    input.key_event(Key::Right, lane < 300);
    input.key_event(Key::X, i % 450 == 300);
}

/// Runs `frames` frames of `game` at 60 Hz (a tick a frame), the keys
/// from `keys`, and checks every frame after [`WARM_UP`] allocates
/// nothing in `Scope::Kiln`.
fn drive(
    gpu: Option<&Gpu>,
    target: Option<&Offscreen>,
    game: &mut StrikeFlight,
    frames: u64,
    mut keys: impl FnMut(u64, &Runner<'_>, &mut InputState),
) {
    let mut config = strike_flight::config();
    config.seed = Some(0x5EED);
    let mut runner = Runner::new(&config, game);
    runner.audio_mut().set_master_volume(0.0);
    if let (Some(g), Some(t)) = (gpu, target) {
        runner.start(g, t.format());
    }
    let mut input = InputState::default();
    let window = WindowState::new(960, 540);
    let dt = Duration::from_nanos(16_666_667);
    let mut counters = AllocCounters::new();
    let mut last = kiln::alloc::ScopedStats::default();
    for i in 0..frames {
        keys(i, &runner, &mut input);
        {
            let t = target.map(Offscreen::target);
            let mut frame = Frame::headless(&input, gpu, t, window, dt, i);
            frame.allocs = last;
            runner.frame(&mut frame);
        }
        input.end_tick();
        if let Some(g) = gpu {
            g.wait_idle();
        }
        let d = counters.end_frame();
        last = d;
        let kiln = d.scope(Scope::Kiln);
        assert!(
            i < WARM_UP || (kiln.heap_requests() == 0 && kiln.frees == 0),
            "frame {i}: kiln's or the game's code touched the heap: {kiln:?}\n\
             rerun the game with `--features backtraces` to see who"
        );
    }
}
