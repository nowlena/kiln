# kiln: notes for Claude

A from-scratch 3D game engine in Rust, aiming to be production grade (and
maybe public one day). **Claude writes the code; the user directs.** The user
is a web developer who is new to Rust and game dev. Explain choices in plain
terms (web analogies help), don't assign them Rust homework, and give them
something they can run at the end of each phase.

## How we work

1. **Research before every phase.** Before writing a phase's code, find
   current best practice for it and benchmark every choice that affects
   speed *on this machine*. Write a scratch experiment in the session
   scratchpad, never in the repo. Then record each decision in
   `docs/DECISIONS.md` (numbered D1, D2, ...), with the evidence table,
   sources, and the decision itself. Only then build.
2. **Speed beats the user's own suggestions.** If an idea the user raises
   measures slower, say so with the numbers and take the fast path.
3. **Finish a phase properly:** tests (unit, randomized property tests where
   rules apply, an end-to-end test), a `cargo bench` suite with results
   recorded in DECISIONS, docs on every public item, `cargo fmt`, a clean
   `cargo clippy --workspace --all-targets`, a sandbox demo, and the phase's
   section in `docs/ROADMAP.md` rewritten as "done".
4. **Commit and push straight to `main`** when the user asks: no feature
   branches, no PRs. Detailed commit messages.

## Rules the code enforces (don't fight them)

- No `HashMap`/`HashSet` (clippy `disallowed_types`): use handles plus a
  `Vec`, precompute, hoist, or step incrementally (D1).
- No `f32::sin/cos/tan/sin_cos` (clippy `disallowed_methods`): use
  `kiln_math::{sin, cos, sin_cos, tan}`, which are bit-identical on every
  platform (D6).
- `unsafe` is denied. The only exceptions: `kiln-alloc` (the allocator)
  and the single `rdtsc` line in `crates/trace/src/clock.rs` (D9). Each
  needs a `// SAFETY:` comment.
- `missing_docs` is on: document every public item.
- Plain `f32` maths in hot code: no SIMD intrinsics, no `mul_add`, no
  alignment tricks; `.cargo/config.toml` sets `target-cpu=native` (D2, D3).
- No allocation in per-frame code; reuse buffers via `&mut Vec` + `clear()`.
- Conventions: right-handed, +Y up, camera looks down -Z, column-major
  `Mat4`, reversed depth with an infinite far plane (D5), radians. API names
  follow `glam`.

## Commands

```
cargo test --workspace                          # everything (64 tests)
cargo test --workspace --all-features           # + the backtraces test
cargo clippy --workspace --all-targets          # also run with --all-features
cargo bench -p kiln-math
cargo bench -p kiln-trace --features enabled
cargo bench -p kiln-alloc                       # --features backtraces for capture cost
cargo run -p sandbox --release                  # writes sandbox.pftrace
cargo run -p sandbox --release --features backtraces   # + "who allocated?" report
```

To check a Perfetto export for real, download `trace_processor_shell` from
the `linux-amd64.zip` asset of the latest release at
<https://github.com/google/perfetto/releases> (v59.1 was used) into the
scratchpad, then run SQL against the trace (`select ... from slice`). An
earlier session's scratchpad copy won't exist any more.

## Where things are

- `docs/ROADMAP.md`: the phases, and which are done
- `docs/DECISIONS.md`: every decision with its evidence (D1–D20)
- `docs/ARCHITECTURE.md`: crate layers and ownership
- `docs/PERFORMANCE.md`: the speed rules
- Each crate's `src/lib.rs` doc comment describes that crate.

## Status and next step

**Done:** Phase 1 `kiln-math`, Phase 2 `kiln-trace`, Phase 3 `kiln-alloc`
(D15–D20). ROADMAP.md is the source of truth.

Phase 3 notes worth knowing:
- Tests that count process-wide allocations must be `harness = false`
  programs (libtest's own threads allocate). Unit tests use
  `kiln_alloc::thread_stats()` instead.
- `games/sandbox` is a library (the frame loop) plus `main.rs`, so
  `tests/zero_alloc.rs` runs the real loop. Keep frame code in `lib.rs`.

**Next: Phase 4 research** (renderer and windowing, see below and D14).
Research and benchmark first, record D21+, then build. The Phase 4 section
of ROADMAP.md was written for the CPU-pixels path before D14; rewrite it
once the renderer is chosen. Questions the research should settle:
- **Renderer:** `wgpu` vs raw Vulkan (`ash`) vs `softbuffer`. Weigh frame
  and present cost, dependency weight and clean build time (kiln has only
  mimalloc and backtrace so far), API stability, and the D14 constraints
  (`repr(C)` GPU structs, linear-light maths, an `*Srgb` surface).
- **Where GPU work runs:** WSL2 (OpenGL over D3D12 only; Vulkan falls back
  to llvmpipe on the CPU) vs native Windows builds (cross-compiling from
  WSL, or building on Windows). Measure what each actually reaches.
- **Windowing:** the current `winit` version and its event-loop model;
  present modes and frame pacing (vsync, latency).
- **Allocator on Windows:** re-measure mimalloc against the Windows system
  allocator once native builds exist (D16 left this open).
- Keep the zero-allocations-per-frame test passing once the window loop
  exists (D19).

**Pending decisions:**
- Phase 4 picks the renderer: `softbuffer` CPU pixels, `wgpu`, or raw Vulkan
  (D14). The user wants production grade, probably GPU. The dev GPU (RTX
  5070 Ti) is reachable in WSL2 only through D3D12: OpenGL works, but Vulkan
  falls back to the CPU. Native Windows builds may be needed for GPU work.
- A license, if kiln goes public. The Rust norm is MIT OR Apache-2.0. Ask
  the user; crates stay `publish = false` until then.
- Re-enable the `unused_dependencies` lint at Phase 7 (see root
  `Cargo.toml`).
