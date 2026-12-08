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

**Windows builds (until Phase 4 adds a setup script and `.cargo` config):**
the research setup, none of it in the repo yet:
1. `rustup target add x86_64-pc-windows-gnullvm`.
2. Download llvm-mingw (release 20261202, the
   `llvm-mingw-<ver>-ucrt-ubuntu-22.04-x86_64.tar.xz` asset from
   <https://github.com/mstorsjo/llvm-mingw/releases>; no `gh` CLI here, use
   the GitHub API with curl) and extract it.
3. Build with these set: `CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=<llvm-mingw>/bin/x86_64-w64-mingw32-clang`,
   `CC_x86_64_pc_windows_gnullvm=<same clang>`, `AR_x86_64_pc_windows_gnullvm=<llvm-mingw>/bin/llvm-ar`
   (mimalloc is C), and `CARGO_TARGET_DIR` in the scratchpad.
4. Run the `.exe` directly from WSL (interop). Pass environment variables
   with `WSLENV=NAME`, and strip `\\r` from the output.
5. In this cargo version, test executables land under
   `target/<triple>/debug/build/<crate>/<hash>/out/`, not `deps/`.

The Phase 4 benchmark programs (wgpu/ash draws, windowed present, allocator)
were scratch code and are gone; DECISIONS D21–D26 describe each one well
enough to rewrite.

## Where things are

- `docs/ROADMAP.md`: the phases, and which are done
- `docs/DECISIONS.md`: every decision with its evidence (D1–D27)
- `docs/ARCHITECTURE.md`: crate layers and ownership
- `docs/PERFORMANCE.md`: the speed rules
- Each crate's `src/lib.rs` doc comment describes that crate.

## Status and next step

**Done:** Phase 1 `kiln-math`, Phase 2 `kiln-trace`, Phase 3 `kiln-alloc`
(D15–D20), **Phase 4 research (D21–D27)**. ROADMAP.md is the source of truth.

Phase 3 notes worth knowing:
- Tests that count process-wide allocations must be `harness = false`
  programs (libtest's own threads allocate). Unit tests use
  `kiln_alloc::thread_stats()` instead.
- `games/sandbox` is a library (the frame loop) plus `main.rs`, so
  `tests/zero_alloc.rs` runs the real loop. Keep frame code in `lib.rs`.

**Phase 4 research decided** (details and numbers in DECISIONS):
- D21: **wgpu 31** (Vulkan + DX12, WGSL). Raw Vulkan (ash) submits draws
  5–8× cheaper but is all `unsafe`; the rule instead is *batch draws*
  (instancing, bundles, indirect).
- D22: wgpu allocates 36–104 times per frame (steady). kiln's code stays at 0;
  wgpu calls go in a separately counted `kiln-alloc` scope.
- D23: build in WSL2, **run GPU work as native Windows `.exe`s**
  (`x86_64-pc-windows-gnullvm` + llvm-mingw, no root, no MS licence; runs via
  WSL interop). WSL2 OpenGL reaches the RTX only with
  `GALLIUM_DRIVER=d3d12 MESA_D3D12_DEFAULT_ADAPTER_NAME=NVIDIA` and has no
  vsync (RDP): never time anything there. **Smart App Control must stay off**
  on Windows (it blocks fresh unsigned builds; the user turned it off).
- D24: winit 0.30.13, `ApplicationHandler`, `Poll`, render in `RedrawRequested`.
- D25: `Fifo` + **acquire the next surface texture right after presenting**
  (input age 16.6 ms → <0.4 ms). Max frame latency 2.
- D26: **mimalloc v2** everywhere (v3 is slow on Windows; v2 also wins on Linux).
- D27: `kiln-render` owns wgpu (no winit); `kiln-platform` owns winit.

**Next: Phase 4 build** (ROADMAP.md Phase 4 steps). First items: fix the
flaky `crates/trace/tests/recording.rs` (zero timing margin; fails 17/30 on
Windows), switch to mimalloc v2 and re-run D20's benches, then the Windows
cross-build setup (llvm-mingw lives outside the repo; the research used
release 20261202).

**Pending decisions:**
- The **MSVC target** (`cargo-xwin`, which needs the user to accept
  Microsoft's CRT/SDK licence) is only needed for wgpu's `static-dxc`
  (Shader Model 6 on DX12). Ask when a feature needs it (D23).
- A license, if kiln goes public. The Rust norm is MIT OR Apache-2.0. Ask
  the user; crates stay `publish = false` until then.
- Re-enable the `unused_dependencies` lint at Phase 7 (see root
  `Cargo.toml`).
