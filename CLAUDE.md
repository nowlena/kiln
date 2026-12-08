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
cargo bench -p kiln-render                      # draws + Phase 5 loads (CPU, GPU, allocs); needs a GPU
cargo win -p sandbox --profile fast             # everyday run: the window on Windows, on the RTX
cargo win -p sandbox --release                  # for recorded numbers; writes sandbox.pftrace
cargo win -p sandbox --release --features backtraces   # + "who allocated?" report
cargo wtest --workspace --all-features          # the whole suite, run natively on Windows
cargo bench --target x86_64-pc-windows-gnullvm -p kiln-render   # benchmarks on Windows
cargo run -p sandbox --profile fast             # in WSL2 (WSLg, Vulkan on llvmpipe): a quick look only
```

The sandbox reads `KILN_FRAMES=n` (close after n frames; at 144 Hz, 900
frames is only 6 s) and `KILN_UNCAPPED=1` (no vsync); `KILN_SHADER_RELOAD=0`
stops the shader watcher; wgpu reads `WGPU_BACKEND=vulkan|dx12|gl`.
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
- `docs/DECISIONS.md`: every decision with its evidence (D1–D48)
- `docs/ARCHITECTURE.md`: crate layers and ownership
- `docs/PERFORMANCE.md`: the speed rules
- Each crate's `src/lib.rs` doc comment describes that crate.

## Status and next step

**Done:** Phase 1 `kiln-math`, Phase 2 `kiln-trace`, Phase 3 `kiln-alloc`
(D15–D20), Phase 4 `kiln-platform` + `kiln-render` (research D21–D27,
build D33–D36), **Phase 5 2D, text, 3D lines, shader reload, GPU timing**
(research D37–D41, build D42–D43). Phase 6 research is done (D44–D48).
ROADMAP.md is the source of truth.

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
- D29: Rust 1.100.1 pinned; CI on push. Its first run (c88cbfb) passed
  on Linux and Windows. The repo is private and there is no `gh` here: ask
  the user what the Actions tab shows after a push.
- D30: clippy bans every platform-dependent float function.
- D31: mimalloc v2 is in, benches re-run. Both `recording.rs` flakes fixed
  (timing margin; scoped threads joined by hand): 100/100 passes.
- D32: assets are baked offline by `kiln-bake`; outside libraries may live
  there, never in the game (the user chose this).
- ROADMAP phases 5–18 were rewritten for a production GPU engine: jobs and
  a frame arena (9), meshes (10), baker and assets (11), world (12),
  physics (13), audio (14), first game (15), lighting (16), animation (17),
  UI (18). Each is an outline; its own research settles the details.

**Phase 4 follow-ups (answered 2026-12-08):** CI green on both jobs;
window resizing works; a second ~144 Hz monitor is attached, which fits
D35's vsync theory.

**Phase 5 research decided** (D37–D41; numbers in DECISIONS):
- D37: every 2D primitive (rect, line, glyph) is one **32-byte "segment"
  instance** (`a`, `b`, half-width, uv `Unorm16x4`, colour `Unorm8x4`):
  one pipeline, one instanced draw, draw order kept. Lines are quads, not
  `LineList`. Upload via `StagingBelt` (9 µs faster on DX12). Physical
  pixels, top-left, y down. Straight alpha in, premultiplied out. 3D lines:
  own pipeline, near-plane clip in clip space (`z > w`), pixel width.
  The full Phase 5 load measured 52 µs GPU, ~100 µs CPU.
- D38: `Color` becomes `0xAARRGGBB` sRGB + alpha (2D calls take it);
  `LinearRgba` added. Conversions exact via constant tables (256-entry
  LUT; binary search over 255 thresholds), no `powf`.
- D39: font is **Spleen 5×8** (BSD-2-Clause; notice in the source file and
  `THIRD-PARTY.md`), ASCII 32–126, 6 px advance, R8 atlas with a white
  cell. BDF: https://github.com/fcambus/spleen (`spleen-5x8.bdf`).
- D40: shaders are `.wgsl` files, `include_str!`-embedded; dev hot reload
  **polls mtimes on a background thread every 250 ms**. `notify` gets
  zero events when the Windows `.exe` watches WSL files, and each poll
  costs ~1 ms per file over `\\wsl.localhost`. The `.exe` finds sources
  as `\\wsl.localhost\<WSL_DISTRO_NAME>\<CARGO_MANIFEST_DIR>` (add
  `WSL_DISTRO_NAME` to `scripts/win-runner.sh`). Rebuild inside an error
  scope; on error keep the old pipeline and print
  `get_compilation_info()`. naga validates every `.wgsl` in `cargo test`.
- D41: GPU timestamps per pass, ring of 3 readbacks, never wait; counters
  plus a "GPU" Perfetto track. Clock offset: startup sync (±25 µs) then
  per-frame correction (a pass can't start before its submit); drift
  measured 13 µs/s.

Phase 5 notes worth knowing (D42, D43):
- A frame is `FrameEncoder::new(gpu, Some(&mut timer))`, then
  `frame.pass(target, clear, name)` per pass, renderers'
  `draw(&mut pass, ...)`, then `frame.submit()`. New renderers follow
  `CanvasRenderer`: a `Stream` per kind of data (`upload.rs`), dynamic
  uniform offsets, `shader_file!` + `shader::reload` at each draw.
- A `StagingBelt` serves one encoder at a time: the `Gpu` lends one per
  `FrameEncoder` from a pool. Never share one across frames.
- Shaders live in `crates/render/src/shaders/`; a test validates every
  `.wgsl` in the workspace with naga. The watcher thread allocates in
  `Scope::Dev`.
- Spleen's glyph rows start with a blank row above capitals (`T`'s bar is
  row 1).
- The zero-alloc test checks wgpu's allocations by median, first half
  against second: wgpu adds the odd blip (+1 every 31 frames on Windows).
- GPU-timer bugs show only on the RTX (llvmpipe keeps up with the CPU):
  run `cargo wtest` for anything timing- or readback-related.
- Open question (D43): kiln's CPU submit time varies between runs by up to
  2× (about 50 or 110 µs), probably a sleeping core after each GPU wait.

CI passed on both jobs for the Phase 5 push (4e9daca, confirmed
2026-12-08).

**Phase 6 research decided** (D44–D48; numbers in DECISIONS):
- D44: `dyn Game`. Measured equal to generics in rebuild time (0.5–0.6 s)
  and call cost (1.6 ns/frame); it keeps game-code hot reload possible.
- D45: 60 ticks/s (a setting). Leftover time is kept as a `u64` of
  ns × tick rate, so a tick runs at each 10⁹: exact, no drift. Interpolation
  `alpha` always on (draws one tick behind). At most 8 ticks a frame;
  the excess is dropped and counted. No vsync snapping.
- D46, failure policy: `Resized` only records the size, and the surface is
  reconfigured once at the next frame's start (2.4 ms Vulkan, 6 ms DX12
  each). Minimized: keep ticking, skip drawing; the game gets
  `minimized`/`focused`. Device lost: the callback sets a flag, checked
  **before anything touches the GPU** (drawing after a loss panics in
  `StagingBelt`). Then drop the Surface *before* making a new one (else
  "Invalid surface"), recreate Gpu + Surface, and call the renderers'
  setup again: a 180–215 ms hitch. Retry each second, give up after 10 s.
  Other wgpu errors panic in debug, log in release.
- D47: full keyboard (physical keys), mouse buttons / position / wheel /
  motion per tick. Motion comes from raw `DeviceEvent::MouseMotion` while
  captured, else from cursor deltas: winit's raw path mistakes absolute
  devices (RDP, tablets) for motion. Capture is `Locked`, else `Confined`,
  plus a hidden cursor. Actions: `Action(u8)`, bindings in a `Vec`,
  evaluated per tick into a bitset.
- D48: **gamepads deferred** (the user: keyboard only for now). gilrs
  needs `libudev-dev` (sudo) to build on Linux, and its Windows backend
  polls on a thread every 8 ms.
- WSLg minimize: no resize event, frames slow to ~115 ms, and a program
  can't un-minimize itself.

- Hand test on Windows (D47): capture (`Locked`, `Confined`) holds,
  Alt+Tab frees it and refocus relocks; raw motion only while focused; a
  1,000 Hz mouse costs ~110–150 µs/frame of winit time captured, ~400 µs
  with the cursor free; dragging the window keeps frames coming; resizing
  by hand drops to 31–40 fps (reconfigure inside each `Resized`: D46's
  merged resize fixes it, measure it again after).
  Untested: WSLg capture, mice above 1,000 Hz.

**Next session: the Phase 6 build** (ROADMAP Phase 6 steps).

Starting points for the build (learned from the research probe):
- `crates/runtime/src/lib.rs` and `crates/kiln/src/lib.rs` are stubs.
  Today the sandbox implements `kiln_platform::FrameHandler` itself; the
  runtime takes that role and the sandbox becomes a `Game`.
- Simulate a device loss with `device.destroy()` followed by
  `device.poll(PollType::Poll)`: the lost callback fires right away. It
  needs a `pub(crate)`/test hook on `Gpu` (its device is private).
- `Surface` and `Gpu` must be dropped (surface first) before
  `Gpu::with_window` runs again for the same window.
- Minimize can only be tested by a program on Windows: Wayland (WSLg)
  can't un-minimize, and sends no zero size.
- A Windows window resizes 2–5 times at startup (DPI, monitor), 5–9 ms
  each: merged resizes (D46) fix that too.
- New env vars a test reads must be added to `scripts/win-runner.sh`.

**Small known issue:** `cargo doc` without `--all-features` fails with
`-D warnings` on an intra-doc link to `backtraces` in
`crates/alloc/src/lib.rs` (the module exists only with that feature).
CI doesn't build docs, so nothing fails; fix it when touching kiln-alloc.

**Pending decisions:**
- The **MSVC target** (`cargo-xwin`, which needs the user to accept
  Microsoft's CRT/SDK licence) is only needed for wgpu's `static-dxc`
  (Shader Model 6 on DX12). Ask when a feature needs it (D23).
- A license, if kiln goes public. The Rust norm is MIT OR Apache-2.0. Ask
  the user; crates stay `publish = false` until then.
- Re-enable the `unused_dependencies` lint at Phase 7 (see root
  `Cargo.toml`).
