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
   `cargo clippy --workspace --all-targets`, a sandbox demo, the phase's
   section in `docs/ROADMAP.md` rewritten as "done", and the **edit-to-run
   time** recorded against its budget (2 s game edit, 5 s engine edit; D28).
4. **Commit and push straight to `main`** when the user asks: no feature
   branches, no PRs. Detailed commit messages.

## Rules the code enforces (don't fight them)

- No `HashMap`/`HashSet` (clippy `disallowed_types`): use handles plus a
  `Vec`, precompute, hoist, or step incrementally (D1).
- No platform-dependent float functions, `f32` or `f64` (clippy
  `disallowed_methods`): `sin/cos/tan/sin_cos` come from `kiln_math`
  (bit-identical everywhere, D6). `atan2`, `acos`, `exp`, `ln`, `powf`,
  `powi` and the rest are banned until `kiln-math` gains a deterministic
  version: add it there first (D30). `mul_add` is banned too.
- CI (`.github/workflows/ci.yml`) fails on any warning, on Linux and
  Windows. The compiler is pinned in `rust-toolchain.toml` (D29).
- `unsafe` is denied. The only exceptions: `kiln-alloc` (the allocator)
  and the single `rdtsc` line in `crates/trace/src/clock.rs` (D9). Each
  needs a `// SAFETY:` comment.
- `missing_docs` is on: document every public item.
- Plain `f32` maths in hot code: no SIMD intrinsics, no `mul_add`, no
  alignment tricks; `.cargo/config.toml` sets `target-cpu=native` (D2, D3).
- No allocation in per-frame code; reuse buffers via `&mut Vec` + `clear()`.
- Keep games quick to compile (D28): the engine calls the game as
  `dyn Game`; no wgpu or winit type in any signature a game sees; asset
  importers and their libraries live only in the offline baker (D32).
- Conventions: right-handed, +Y up, camera looks down -Z, column-major
  `Mat4`, reversed depth with an infinite far plane (D5), radians. API names
  follow `glam`.

## Commands

```
cargo test --workspace                          # everything
cargo test --workspace --all-features           # + the backtraces test
cargo clippy --workspace --all-targets          # also run with --all-features
cargo bench -p kiln-math
cargo bench -p kiln-trace --features enabled
cargo bench -p kiln-alloc                       # --features backtraces for capture cost
cargo bench -p kiln-render                      # draw submission; needs a GPU (llvmpipe is fine)
cargo win -p sandbox --profile fast             # everyday run: the window on Windows, on the RTX
cargo win -p sandbox --release                  # for recorded numbers; writes sandbox.pftrace
cargo win -p sandbox --release --features backtraces   # + "who allocated?" report
cargo wtest --workspace --all-features          # the whole suite, run natively on Windows
cargo bench --target x86_64-pc-windows-gnullvm -p kiln-render   # benchmarks on Windows
cargo run -p sandbox --profile fast             # in WSL2 (WSLg, Vulkan on llvmpipe): a quick look only
```

The sandbox reads `KILN_FRAMES=n` (close after n frames) and
`KILN_UNCAPPED=1` (no vsync); wgpu reads `WGPU_BACKEND=vulkan|dx12|gl`.
**Running the sandbox opens a window on the user's desktop:** always set
`KILN_FRAMES` when running it yourself, and don't run it repeatedly
without reason. The GPU tests skip without a GPU unless
`KILN_REQUIRE_GPU=1` (CI sets it).

To check a Perfetto export for real, download `trace_processor_shell` from
the `linux-amd64.zip` asset of the latest release at
<https://github.com/google/perfetto/releases> (v59.1 was used) into the
scratchpad, then run SQL against the trace (`select ... from slice`). An
earlier session's scratchpad copy won't exist any more.

**Windows builds** (D33): run `scripts/setup-windows.sh` once per machine
(it adds the Rust target, downloads the pinned llvm-mingw to
`~/.local/share/kiln/` and links it at `.toolchains/llvm-mingw`). Then
`cargo win`/`wtest`/`wbuild` (aliases in `.cargo/config.toml`) build for
`x86_64-pc-windows-gnullvm` and run through `scripts/win-runner.sh`, which
starts the `.exe` via WSL interop and forwards the environment variables
listed in it (add new ones there). Test executables land under
`target/<triple>/debug/build/<crate>/<hash>/out/`, not `deps/`.

**Vsync on Windows can stop pacing** (D35): if a run shows `Fifo` but ~1 ms
frames, the display the window opened on is probably asleep. The fallback
limiter then caps frames at the monitor's refresh. Record vsync numbers
only while the user is at the machine.

## Where things are

- `docs/ROADMAP.md`: the phases, and which are done
- `docs/DECISIONS.md`: every decision with its evidence (D1–D36)
- `docs/ARCHITECTURE.md`: crate layers and ownership
- `docs/PERFORMANCE.md`: the speed rules
- Each crate's `src/lib.rs` doc comment describes that crate.

## Status and next step

**Done:** Phase 1 `kiln-math`, Phase 2 `kiln-trace`, Phase 3 `kiln-alloc`
(D15–D20), **Phase 4 `kiln-platform` + `kiln-render`** (research D21–D27,
build D33–D36). ROADMAP.md is the source of truth.

Phase 3 notes worth knowing:
- Tests that count process-wide allocations must be `harness = false`
  programs (libtest's own threads allocate). Unit tests use
  `kiln_alloc::thread_stats()` instead.
- `games/sandbox` is a library (the frame loop) plus `main.rs`, so
  `tests/zero_alloc.rs` runs the real frames (headless, drawing offscreen).
  Keep frame code in `lib.rs`.

Phase 4 notes worth knowing:
- Every call into wgpu goes inside `kiln_alloc::enter(Scope::Renderer)`;
  winit's work is `Scope::Platform`. Only `Scope::Kiln` must be 0 per frame
  (D34).
- A thread that will block on a std channel during frames must block on one
  once at setup: the first block allocates (D34).
- No wgpu or winit type in any public signature; `Target`/`TargetFormat`
  wrap wgpu values privately (D35).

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

**Review of 2026-12-08** (D28–D32), done before the Phase 4 build:
- D28: `dev` has line-table debug info only; a `fast` profile for everyday
  runs; edit-to-run time is budgeted and recorded each phase.
- D29: Rust 1.100.1 pinned; CI on push. **CI first ran on the Phase 4 push
  (c88cbfb); nobody has looked at the result yet.** The repo is private and
  there is no `gh` here, so ask the user what the Actions tab shows. Likely
  trouble spots: its Windows job (MSVC, never tried locally; GPU tests
  skip there if WARP isn't found), timing tests on shared machines, and
  `mesa-vulkan-drivers` on the Linux job.
- D30: clippy bans every platform-dependent float function.
- D31: mimalloc v2 is in, benches re-run. Both `recording.rs` flakes fixed
  (timing margin; scoped threads joined by hand): 100/100 passes.
- D32: assets are baked offline by `kiln-bake`; outside libraries may live
  there, never in the game (the user chose this).
- ROADMAP phases 5–18 were rewritten for a production GPU engine: jobs and
  a frame arena (9), meshes (10), baker and assets (11), world (12),
  physics (13), audio (14), first game (15), lighting (16), animation (17),
  UI (18). Each is an outline; its own research settles the details.

**Next session, in order:**
1. **Ask the user** (questions left from Phase 4):
   - what CI's first run showed, and fix whatever failed;
   - whether resizing the sandbox window works (drag an edge during
     `cargo win -p sandbox --profile fast`);
   - whether they have a second monitor (~144 Hz) that may have been
     asleep: the likely cause of vsync not pacing (D35).
2. **Phase 5 research** (`kiln-render` 2D; ROADMAP.md Phase 5 lists the
   questions). Starting points from Phase 4:
   - `TriangleRenderer` (crates/render/src/triangles.rs) is the pattern
     to generalize: a reused instance `Vec`, one `write_buffer`, one
     instanced draw. Its "view units" coordinates were a placeholder;
     Phase 5 decides pixel coordinates.
   - Shaders are `include_str!` today; Phase 5 adds files plus hot reload.
   - Colours are bare linear `[f32; 4]`; Phase 5 adds the linear colour
     type to kiln-math (D14).
   - `crates/render/benches/draws.rs` has the timing harness (p50/p99,
     allocations per frame) to extend to rects, lines and glyphs; run it
     on Windows with `cargo bench --target x86_64-pc-windows-gnullvm -p
     kiln-render`, and both APIs via `WGPU_BACKEND`.
   - For GPU timestamps, wgpu needs `Features::TIMESTAMP_QUERY`; check
     support on DX12, Vulkan and llvmpipe.
   - Measure edit-to-run with the scratch script approach in D36 (append
     a line, rebuild, best of 3, both targets, `dev` and `fast`).

**Pending decisions:**
- The **MSVC target** (`cargo-xwin`, which needs the user to accept
  Microsoft's CRT/SDK licence) is only needed for wgpu's `static-dxc`
  (Shader Model 6 on DX12). Ask when a feature needs it (D23).
- A license, if kiln goes public. The Rust norm is MIT OR Apache-2.0. Ask
  the user; crates stay `publish = false` until then.
- Re-enable the `unused_dependencies` lint at Phase 7 (see root
  `Cargo.toml`).
