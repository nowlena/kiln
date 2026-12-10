//! End-to-end, Phase 8's "done when": a session of the sandbox recorded on
//! one OS replays bit-identically on another (D57–D61).
//!
//! `data/flight.replay` is a scripted flight (flying, mouse-look, the
//! swarm switched on, turning, the mouse freed, the run restarted with
//! R, then a walk on the course among the crowd: V, W, A with Shift and
//! a jump; Phase 13), recorded on Windows by
//! `record_the_flight` below. CI replays it on Linux and on Windows and
//! checks every tick's state hash against the recorded one, then records
//! the same script afresh and checks that it records the same hashes.
//! The sandbox's crowd runs on the job pool (Phase 9), so the flight is
//! also replayed on pools of 1, 2, 4 and 8 threads: chunks and totals
//! don't depend on the thread count (D69).
//!
//! **If you change the sandbox's simulation** (what `update` does, or what
//! `hash_state` hashes), the recording no longer matches: record it again
//! on Windows and copy it here:
//!
//! ```text
//! cargo wtest -p sandbox --test replay -- --ignored record_the_flight --nocapture
//! cp "$(wslpath 'C:\Users\<you>\AppData\Local\Temp\sandbox-flight.replay')" games/sandbox/tests/data/flight.replay
//! ```
//! (The test prints the path it wrote.)

use kiln::input::{InputState, Key, MouseButton};
use kiln::math::Vec2;
use kiln::platform::{Frame, FrameHandler, WindowState};
use kiln::replay::Recording;
use kiln::runtime::Runner;
use sandbox::Sandbox;
use std::time::Duration;

/// The recorded flight.
const FLIGHT: &[u8] = include_bytes!("data/flight.replay");

/// Frames in the script: about 15 s of play.
const FRAMES: u64 = 1_500;

/// Frame times that cycle through 60, 144, 30, 250 and 120 Hz, so frames
/// run 0, 1 or 2 ticks.
const DTS: [u64; 5] = [16_666_667, 6_944_444, 33_333_334, 4_000_000, 8_333_333];

/// The script's input for frame `i`, applied to `input` (already ended
/// from the previous frame).
fn script(i: u64, input: &mut InputState) {
    let tap = |input: &mut InputState, k: Key| {
        input.key_event(k, true);
        input.key_event(k, false);
    };
    match i {
        0 => input.key_event(Key::W, true),
        100 => {
            input.button_event(MouseButton::Left, true); // capture the mouse
            input.key_event(Key::ShiftLeft, true);
        }
        101 => input.button_event(MouseButton::Left, false),
        250 => tap(input, Key::T),
        260 | 270 => tap(input, Key::Equal),
        400 => {
            input.key_event(Key::ShiftLeft, false);
            input.key_event(Key::Left, true);
            input.key_event(Key::Q, true);
        }
        600 => {
            input.key_event(Key::Left, false);
            input.key_event(Key::Q, false);
            input.key_event(Key::W, false);
            tap(input, Key::Escape); // free the mouse
        }
        650 => {
            input.key_event(Key::D, true);
            input.key_event(Key::E, true);
            input.key_event(Key::Up, true);
        }
        800 => tap(input, Key::R), // restart the run (Phase 12)
        900 => tap(input, Key::Minus),
        1000 => {
            input.key_event(Key::D, false);
            input.key_event(Key::Up, false);
            input.key_event(Key::E, false);
        }
        1010 => tap(input, Key::V), // walk (Phase 13)
        1020 => input.key_event(Key::W, true),
        1100 => {
            input.key_event(Key::W, false);
            input.key_event(Key::A, true);
            input.key_event(Key::ShiftLeft, true);
        }
        1200 => tap(input, Key::Space), // jump
        1400 => {
            input.key_event(Key::A, false);
            input.key_event(Key::ShiftLeft, false);
        }
        _ => {}
    }
    // Mouse-look while captured: whole pixels, from integer arithmetic.
    if (100..600).contains(&i) {
        #[allow(clippy::cast_precision_loss, reason = "small whole numbers")]
        let (x, y) = ((i % 23) as f32 - 11.0, (i % 7) as f32 - 3.0);
        input.add_motion(Vec2::new(x, y));
    }
}

/// Runs the script through `runner`, with the window doing what the game
/// asks (capturing and freeing the mouse) as the platform would.
fn run_script(runner: &mut Runner<'_>) {
    let mut input = InputState::default();
    let mut window = WindowState::new(1280, 720);
    for i in 0..FRAMES {
        script(i, &mut input);
        let dt = Duration::from_nanos(DTS[(i % 5) as usize]);
        let mut f = Frame::headless(&input, None, None, window, dt, i);
        runner.frame(&mut f);
        if let Some(c) = f.capture_requested() {
            window.mouse_captured = c;
        }
        input.end_tick();
    }
}

/// Plays `rec` to its end with steady 60 Hz frames and no input of the
/// player's: the replay alone drives the game.
fn replay(
    rec: &Recording,
    workers: Option<usize>,
) -> (Vec<u64>, kiln::runtime::ReplayReport, kiln::render::Camera) {
    let mut game = Sandbox::new();
    let mut config = sandbox::config();
    config.jobs.workers = workers;
    let mut runner = Runner::new(&config, &mut game);
    runner.play(rec.clone()).expect("plays");
    let input = InputState::default();
    let dt = Duration::from_nanos(16_666_667);
    let mut i = 0;
    while runner.replay_progress().is_some() {
        let mut f = Frame::headless(&input, None, None, WindowState::new(1280, 720), dt, i);
        runner.frame(&mut f);
        i += 1;
        assert!(i < 100_000, "the replay never ended");
    }
    let report = runner.last_replay().expect("a report");
    let hashes = runner.recording().hashes().collect::<Vec<_>>();
    drop(runner);
    (hashes, report, *game.camera())
}

#[test]
fn the_recorded_flight_replays_bit_identically() {
    let rec = Recording::read(FLIGHT).expect("the recording reads");
    assert_eq!(rec.header.game, "sandbox");
    assert!(rec.ticks() > 600, "{} ticks", rec.ticks());
    // Twice: the same hashes each time, and the recording's.
    for run in 0..2 {
        let (hashes, report, camera) = replay(&rec, None);
        assert_eq!(
            report.diverged, None,
            "run {run}: the replay played out differently from tick {:?} \
             (recorded with kiln {}, build {}): see this file's docs",
            report.diverged, rec.header.kiln_version, rec.header.build_id
        );
        assert!(report.checked && report.finished, "run {run}: {report:?}");
        assert!(
            rec.hashes()
                .eq(hashes[..rec.hashes().count()].iter().copied())
        );
        // It really went somewhere: not still at the start.
        let start = Sandbox::new().camera().position;
        assert!((camera.position - start).length() > 10.0, "{camera:?}");
    }
}

/// The same flight on 1, 2, 4 and 8 threads (the recording was made on
/// 8): every tick matches.
#[test]
fn the_flight_replays_the_same_on_any_thread_count() {
    let rec = Recording::read(FLIGHT).expect("the recording reads");
    for workers in [0, 1, 3, 7] {
        let (hashes, report, _) = replay(&rec, Some(workers));
        assert_eq!(
            report.diverged,
            None,
            "{} threads: diverged at tick {:?}",
            workers + 1,
            report.diverged
        );
        assert!(
            rec.hashes()
                .eq(hashes[..rec.hashes().count()].iter().copied())
        );
    }
}

/// Recording the script now, on this OS, records the same hashes as the
/// file recorded on Windows: recording is deterministic too, not only
/// replaying.
#[test]
fn recording_the_script_again_gives_the_same_hashes() {
    let rec = Recording::read(FLIGHT).expect("the recording reads");
    let mut game = Sandbox::new();
    let mut config = sandbox::config();
    config.seed = Some(rec.header.seed);
    let mut runner = Runner::new(&config, &mut game);
    run_script(&mut runner);
    let fresh = runner.recording();
    assert_eq!(fresh.ticks(), rec.ticks());
    if let Some(t) = (0..fresh.ticks()).find(|&t| fresh.hash(t) != rec.hash(t)) {
        panic!("tick {t} differs from the recording: see this file's docs");
    }
}

/// Records the script and writes it to the temp folder, for `data/`.
/// Run on Windows (see the file's docs).
#[test]
#[ignore = "writes the recording; run by hand"]
fn record_the_flight() {
    let mut game = Sandbox::new();
    let mut config = sandbox::config();
    config.seed = Some(0x5EED);
    let mut runner = Runner::new(&config, &mut game);
    run_script(&mut runner);
    let mut bytes = Vec::new();
    runner.recording().write(&mut bytes);
    let path = std::env::temp_dir().join("sandbox-flight.replay");
    std::fs::write(&path, &bytes).expect("writes");
    println!(
        "wrote {} ({} ticks, {} bytes)",
        path.display(),
        runner.recording().ticks(),
        bytes.len()
    );
}
