//! End to end: a run of Strike Flight recorded on one OS replays
//! bit-identically on another (Phase 8, D138).
//!
//! `data/run.replay` is a scripted run (weaving, firing, a bomb, slow
//! flying; about 50 seconds of play, past the river section), recorded on
//! Windows by `record_the_run` below. CI replays it on Linux and Windows,
//! checks every tick's hash against the recorded one, then records the
//! script afresh and checks it records the same hashes.
//!
//! **If you change the simulation** (`src/sim.rs`, the level files, what
//! `hash_state` writes), the recording no longer matches: record it again
//! on Windows and copy it here:
//!
//! ```text
//! cargo wtest -p strike-flight --test replay -- --ignored record_the_run --nocapture
//! cp "$(wslpath 'C:\Users\<you>\AppData\Local\Temp\strike-flight-run.replay')" games/strike-flight/tests/data/run.replay
//! ```
//! (The test prints the path it wrote.)

use kiln::input::{InputState, Key};
use kiln::platform::{Frame, FrameHandler, WindowState};
use kiln::replay::Recording;
use kiln::runtime::Runner;
use std::time::Duration;
use strike_flight::StrikeFlight;

/// The recorded run.
const RUN: &[u8] = include_bytes!("data/run.replay");

/// Frames in the script.
const FRAMES: u64 = 3_600;

/// Frame times cycling through 60, 144, 30, 250 and 120 Hz, so frames run
/// 0, 1 or 2 ticks.
const DTS: [u64; 5] = [16_666_667, 6_944_444, 33_333_334, 4_000_000, 8_333_333];

/// The script's keys at frame `i`, from the frame number only: low on
/// the screen, sweeping slowly across and back, firing; a bomb every 450 frames.
fn script(i: u64, input: &mut InputState) {
    input.key_event(Key::Z, i >= 20);
    input.key_event(Key::Down, i < 120);
    input.key_event(Key::ShiftLeft, true);
    // Left for 150 frames, then right 300 and left 300 in turn.
    let sweep = (i + 150) % 600;
    input.key_event(Key::Left, i >= 120 && sweep >= 300);
    input.key_event(Key::Right, i >= 120 && sweep < 300);
    input.key_event(Key::X, i % 450 == 300);
}

/// Runs the script through `runner` (headless: no `render`, so no title
/// screen; the run is the one `Runner::new` started).
fn run_script(runner: &mut Runner<'_>) {
    let mut input = InputState::default();
    let window = WindowState::new(1280, 720);
    for i in 0..FRAMES {
        script(i, &mut input);
        let dt = Duration::from_nanos(DTS[(i % 5) as usize]);
        let mut f = Frame::headless(&input, None, None, window, dt, i);
        runner.frame(&mut f);
        input.end_tick();
    }
}

/// Plays `rec` to its end on a pool of `workers` with steady 60 Hz
/// frames: the replay alone drives the game. Returns the hashes, the
/// report and the score.
fn replay(
    rec: &Recording,
    workers: Option<usize>,
) -> (Vec<u64>, kiln::runtime::ReplayReport, u64, u32) {
    let mut game = StrikeFlight::new();
    let mut config = strike_flight::config();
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
    (hashes, report, game.sim.score, game.sim.kills)
}

#[test]
fn the_recorded_run_replays_bit_identically() {
    let rec = Recording::read(RUN).expect("the recording reads");
    assert_eq!(rec.header.game, "strike-flight");
    assert!(rec.ticks() > 2_000, "{} ticks", rec.ticks());
    for run in 0..2 {
        let (hashes, report, score, kills) = replay(&rec, None);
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
        // It really played: things were shot down.
        assert!(kills > 10 && score > 1_000, "{kills} kills, {score} points");
    }
}

/// The run on 1, 2, 4 and 8 threads: every tick matches (the game runs
/// on the main thread, but the engine around it must not care).
#[test]
fn the_run_replays_the_same_on_any_thread_count() {
    let rec = Recording::read(RUN).expect("the recording reads");
    for workers in [0, 1, 3, 7] {
        let (hashes, report, _, _) = replay(&rec, Some(workers));
        assert_eq!(report.diverged, None, "{} threads", workers + 1);
        assert!(
            rec.hashes()
                .eq(hashes[..rec.hashes().count()].iter().copied())
        );
    }
}

/// Recording the script now, on this OS, records the same hashes as the
/// file recorded on Windows.
#[test]
fn recording_the_script_again_gives_the_same_hashes() {
    let rec = Recording::read(RUN).expect("the recording reads");
    let mut game = StrikeFlight::new();
    let mut config = strike_flight::config();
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
fn record_the_run() {
    let mut game = StrikeFlight::new();
    let mut config = strike_flight::config();
    config.seed = Some(0x5717_2F11);
    let mut runner = Runner::new(&config, &mut game);
    run_script(&mut runner);
    let mut bytes = Vec::new();
    runner.recording().write(&mut bytes);
    let ticks = runner.recording().ticks();
    drop(runner);
    let path = std::env::temp_dir().join("strike-flight-run.replay");
    std::fs::write(&path, &bytes).expect("writes");
    println!(
        "wrote {} ({ticks} ticks, {} bytes; score {}, {} kills, {} lives left)",
        path.display(),
        bytes.len(),
        game.sim.score,
        game.sim.kills,
        game.sim.player.lives
    );
}
