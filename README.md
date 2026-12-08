# kiln

A production-grade 3D game engine built from the ground up in Rust. It
renders on the GPU through wgpu (Vulkan and DirectX 12).

**Status:** Phases 1–6 done: maths, profiling, allocation counting, a
window and the GPU, 2D and 3D-line drawing with live shader reload, and
the game loop (fixed ticks, keyboard and mouse, recovery from a lost GPU).
See [docs/ROADMAP.md](docs/ROADMAP.md).

Goals:

- **Fast and lean:** no allocations per frame in kiln's own code, data laid
  out for the cache, and a short dependency list where each outside crate
  has a measured reason (wgpu, winit, mimalloc).
- **Quick to change:** edit-to-run time is measured and budgeted like frame
  time; assets and shaders reload while the game runs.
- **Observable from day one:** frame timing, profiling zones, allocation
  counts, an in-game overlay, Perfetto trace export, and deterministic
  record/replay, all built in.
- **Clean crates:** each engine system is a small library that depends only
  on the layers below it.
- **Decided by evidence:** every phase starts with research and benchmarks,
  recorded in [docs/DECISIONS.md](docs/DECISIONS.md).
- **Deterministic:** same inputs, same results, bit for bit, on every
  platform, so replays and tests are exact.

## Start here

1. Install a C toolchain (Rust uses it to link programs):
   `sudo apt install build-essential`
2. `cargo test --workspace`: every test should pass
3. `cargo bench -p kiln-math`: speed of the math layer on your machine
4. `cargo run -p sandbox --release`: fly through a grid of wireframe cubes
   (WASD, click for mouse-look, Escape to quit); on exit it prints the
   frame timings and writes `sandbox.pftrace`; open it at
   <https://ui.perfetto.dev>. On Windows from WSL: `cargo win -p sandbox
   --release` (see CLAUDE.md)

`--profile fast` instead of `--release` builds in a fraction of the time
and runs nearly as fast: use it day to day, and `--release` to measure.
The compiler version is pinned in `rust-toolchain.toml`; rustup installs it
on first use.

Builds target the machine's own CPU (`.cargo/config.toml`, decision D2).

The docs:

| Doc | What's in it |
|---|---|
| [docs/ROADMAP.md](docs/ROADMAP.md) | The plan, phase by phase, and what's done |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Every design decision with its measurements and sources |
| [docs/RUST_PRIMER.md](docs/RUST_PRIMER.md) | Rust for web developers, plus the borrow-checker fights games hit |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | The crate map, the frame lifecycle, who owns what, build caching |
| [docs/PERFORMANCE.md](docs/PERFORMANCE.md) | Rules for fast, low-memory Rust and the tools to check them |

Each crate's `src/lib.rs` also describes what belongs in it. `cargo doc --open`
shows those descriptions as a browsable site.

## Layout

```
Cargo.toml          workspace: shared settings, lints, build profiles
crates/
  math/             Vec2/3/4, Mat4, Quat, Aabb, Color, Rng    (Phase 1)
  trace/            frame timing, zones, counters, export     (Phase 2)
  alloc/            counting allocator                        (Phase 3)
  platform/         window, OS events, frame pacing (winit)   (Phases 4, 6)
  render/           the GPU renderer (wgpu)                   (Phases 4, 5, 10, 16)
  input/            keyboard, mouse, actions; record/replay   (Phases 6, 8)
  runtime/          main loop, fixed timestep, Game trait     (Phase 6)
  debug/            overlay, flame chart, debug draw          (Phase 7)
  kiln/             re-exports everything; games depend on this
games/
  sandbox/          scratch game for testing each phase
docs/
```
