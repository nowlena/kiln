# kiln

A 3D game engine built from the ground up in Rust.
It renders in software: every pixel is computed on the CPU by code written
here, with no GPU API in between.

**Status:** Phases 1–2 of 15 done (`kiln-math`, `kiln-trace`). See [docs/ROADMAP.md](docs/ROADMAP.md).

Goals:

- **Fast and lean:** no allocations per frame, data laid out for the cache,
  tiny dependency list (only `winit` and `softbuffer`).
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
4. `cargo run -p sandbox --release`: profiles 300 frames of fake work and
   writes `sandbox.pftrace`; open it at <https://ui.perfetto.dev>

Builds target the machine's own CPU (`.cargo/config.toml`, decision D2).

The docs:

| Doc | What's in it |
|---|---|
| [docs/ROADMAP.md](docs/ROADMAP.md) | The plan, Phase 0 to Phase 15 and beyond, and what's done |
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
  platform/         window + pixels (winit, softbuffer)       (Phase 4)
  render/           2D + text (5), 3D triangles (9), clipping (10),
                    lighting (13), textures (14), threads (15)
  input/            input state, record/replay                (Phase 6)
  runtime/          main loop, fixed timestep, Game trait     (Phase 6)
  debug/            overlay, flame chart, debug draw          (Phase 7)
  kiln/             re-exports everything; games depend on this
games/
  sandbox/          scratch game for testing each phase
docs/
```
