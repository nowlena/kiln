# kiln

A 2D game engine built from the ground up in Rust, as a learning project.
Goals:

- **Fast and lean:** no allocations per frame, data laid out for the cache,
  tiny dependency list (only `winit` and `softbuffer`).
- **Observable from day one:** frame timing, profiling zones, allocation
  counts, an in-game overlay, Perfetto trace export, and deterministic
  record/replay, all built in.
- **Clean crates:** each engine system is a small library that depends only
  on the layers below it.

## Start here

1. Install a C toolchain (Rust uses it to link programs):
   `sudo apt install build-essential`
2. `cargo run -p sandbox`: should print a hello message
3. Read the docs in this order:

| Doc | What's in it |
|---|---|
| [docs/ROADMAP.md](docs/ROADMAP.md) | The step-by-step plan, Phase 0 to Phase 10+ |
| [docs/RUST_PRIMER.md](docs/RUST_PRIMER.md) | Rust for web developers, plus the borrow-checker fights games hit |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | The crate map, the frame lifecycle, who owns what, build caching |
| [docs/PERFORMANCE.md](docs/PERFORMANCE.md) | Rules for fast, low-memory Rust and the tools to check them |

Each crate's `src/lib.rs` also describes what belongs in it. `cargo doc --open`
shows those descriptions as a browsable site.

## Layout

```
Cargo.toml          workspace: shared settings, lints, build profiles
crates/
  math/             Vec2, Rect, Color, Rng                    (Phase 1)
  trace/            frame timing, zones, counters, export     (Phase 2)
  alloc/            counting allocator                        (Phase 3)
  platform/         window + pixels (winit, softbuffer)       (Phase 4)
  render/           software rasterizer + bitmap font         (Phase 5)
  input/            input state, record/replay                (Phase 6)
  runtime/          main loop, fixed timestep, Game trait     (Phase 6)
  debug/            overlay, flame chart, debug draw          (Phase 7)
  kiln/             re-exports everything; games depend on this
games/
  sandbox/          scratch game for testing each phase
docs/
```
