//! Strike Flight: run it on Windows with
//! `cargo win -p strike-flight --release` (or `--profile fast` day to
//! day).
//!
//! Keys: arrows or WASD move, Z or Space fires (hold), X bombs, Shift
//! flies slowly, Esc pauses; Enter starts. The engine's debug keys work
//! too: F1 the overlay, F5 saves the run as a replay, F9 pauses.
//!
//! Environment variables, besides the engine's (`KILN_FRAMES`,
//! `KILN_SEED`, `KILN_REPLAY`, ...):
//! - `KILN_ASSETS=<baked folder>`: read the level and patterns from
//!   `kiln-bake games/strike-flight/assets <folder>` instead of the
//!   built-in copies; with `kiln-bake --watch`, saving either file
//!   restarts the run with it;
//! - `KILN_SCORES=<file>`: where the high scores are kept.

use kiln::alloc::CountingAlloc;
use strike_flight::{HighScores, StrikeFlight};

// Every heap allocation goes through kiln's counting allocator (the
// overlay's allocation counts, D19). Belongs in the binary only.
#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    kiln::trace::set_thread_name("main");
    let mut game = StrikeFlight::new();
    if let Some(path) = HighScores::default_path() {
        game = game.with_scores(HighScores::load(path));
    }
    if let Some(path) = std::env::var_os("KILN_ASSETS")
        && let Err(e) = game.open_assets(std::path::Path::new(&path))
    {
        eprintln!("strike-flight: using the built-in level: {e}");
    }
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::arm();
    let run = kiln::run(strike_flight::config().with_env(), &mut game)?;
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::disarm();
    let p = &run.platform;
    let secs = run.elapsed.as_secs_f64();
    #[allow(clippy::cast_precision_loss, reason = "a frame count")]
    let fps = p.frames as f64 / secs.max(1e-9);
    println!(
        "\nstrike-flight: {} frames in {secs:.1} s ({fps:.0} a second)",
        p.frames
    );
    println!("  GPU         {}, {}", p.gpu, p.present_mode);
    println!(
        "  ticks       {} run, {} dropped",
        run.ticks, run.ticks_dropped
    );
    println!(
        "  run         score {}, {} kills, best score {}",
        game.sim.score,
        game.sim.kills,
        game.scores.best()
    );
    let s = kiln::trace::frame_stats();
    println!(
        "  frame time  p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms",
        s.p50_ms, s.p99_ms, s.worst_ms
    );
    println!(
        "  cpu time    p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms   (D138's budget: p99 under 4 ms)",
        s.cpu.p50_ms, s.cpu.p99_ms, s.cpu.worst_ms
    );
    if s.gpu_frames > 0 {
        println!(
            "  gpu time    p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms",
            s.gpu.p50_ms, s.gpu.p99_ms, s.gpu.worst_ms
        );
    }
    let live = kiln::alloc::stats();
    #[allow(clippy::cast_precision_loss, reason = "megabytes, roughly")]
    let mb = |b: u64| b as f64 / 1e6;
    println!(
        "  live heap {:.1} MB   peak {:.1} MB",
        mb(live.live_bytes),
        mb(live.peak_live_bytes)
    );
    #[cfg(feature = "backtraces")]
    print!(
        "\nWho allocated during the frames:\n{}",
        kiln::alloc::backtraces::report()
    );
    Ok(())
}
