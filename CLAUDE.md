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
- `unsafe` is denied. The only exceptions: `kiln-alloc` (the allocator
  and `Arena`), `kiln-jobs` (`src/pool.rs` only, D68, D72) and the single
  `rdtsc` line in `crates/trace/src/clock.rs` (D9). Each needs a
  `// SAFETY:` comment. Changes to them get re-run under Miri (below).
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
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features   # CI's doc check: run before pushing
cargo bench -p kiln-math
cargo bench -p kiln-core                         # handles and the pool
cargo bench -p kiln-trace --features enabled
cargo bench -p kiln-alloc                       # --features backtraces for capture cost
cargo bench -p kiln-render                      # draws + Phase 5 loads (CPU, GPU, allocs); needs a GPU
cargo bench -p kiln-render --bench meshes       # Phase 10: 100,000 cubes (D88); run it on Windows
RUSTFLAGS="-C target-cpu=x86-64-v3" CARGO_TARGET_DIR=<scratch>/v3 cargo bench -p kiln-math   # a player's CPU (D80)
cargo bench -p kiln-input                       # action bindings, input state
cargo bench -p kiln-runtime                     # the loop's own cost per frame
cargo bench -p kiln-debug --features enabled    # overlay record/draw (needs a GPU), number writer, debug draw
cargo bench -p kiln-replay                      # recording a tick, reading back, StateHasher, replay files
cargo bench -p kiln-world                       # stores, effects, hierarchy (run under x86-64-v3 too, D80)
cargo test -p sandbox --release --test world -- --ignored --nocapture   # the sandbox's world: tick, hash, snapshot, save (D115)
cargo bench -p kiln-physics                     # grid pairs, level rays, the mover, crowds on 1-8 threads (D123)
cargo test -p sandbox --test course -- --ignored write_the_course   # after changing course.rs: rewrites course.gltf
cargo bench -p kiln-jobs                        # per-job cost, scaling 1-8 threads, wakes, frame-like test
cargo bench -p kiln-audio                       # the mixer per voice kind, QOA decoding, the 44.1 kHz converter
KILN_AUDIO_DEVICE=1 cargo wtest -p kiln-audio --test device   # the real sound device, silent (D130)
cargo test -p sandbox --test sounds -- --ignored write_the_music   # after changing the music generator
cargo win -p strike-flight --release            # Strike Flight, the first game (Phase 15)
cargo bench -p strike-flight                    # a tick, the view, snapshot, hash (run under x86-64-v3 too)
cargo test -p strike-flight --release --test zero_alloc   # every screen, 0 allocations (~50 s on llvmpipe)
cargo wtest -p strike-flight --test replay -- --ignored record_the_run --nocapture   # after changing its simulation
cargo bench -p kiln-bake                        # encode per texture kind, whole bakes (KILN_BENCH_SOURCES=<dir> adds one)
cargo bench --target x86_64-pc-windows-gnullvm -p kiln-assets   # loading under budgets, paced at 144 Hz
                                                # (KILN_BENCH_ASSETS=<Windows path of a baked folder>)
cargo run -p kiln-bake --release -- [--watch] <sources> <baked>   # bake (WSL only); --pack <baked> <file> to ship
cargo +nightly miri test -p kiln-jobs --lib --test stress   # the pool's unsafe core under Miri
                                                # (CI adds MIRIFLAGS=-Zmiri-many-seeds=0..8)
cargo +nightly miri test -p kiln-alloc --no-default-features --lib arena
KILN_WINDOW_TEST=1 cargo wtest -p kiln-platform --test window   # D46's cases in a real window (opens one)
cargo win -p sandbox --profile fast             # everyday run: the window on Windows, on the RTX
cargo win -p sandbox --release                  # for recorded numbers; writes sandbox.pftrace
cargo win -p sandbox --release --features backtraces   # + "who allocated?" report
cargo wtest --workspace --all-features          # the whole suite, run natively on Windows
cargo bench --target x86_64-pc-windows-gnullvm -p kiln-render   # benchmarks on Windows
cargo run -p sandbox --profile fast             # in WSL2 (WSLg, Vulkan on llvmpipe): a quick look only
```

Every game (`Config::with_env`) reads `KILN_FRAMES=n` (close after n
frames; at 144 Hz, 900 frames is only 6 s), `KILN_UNCAPPED=1` (no vsync)
`KILN_MAX_FPS=n`, `KILN_OVERLAY=0|1` (overlay hidden or shown at
start), `KILN_SEED=n` (the seed `Game::reset` gets), `KILN_WORKERS=n`
(job workers; 0 runs every job on the main thread), `KILN_MSAA=0`
(the scene without MSAA 4×) and
`KILN_REPLAY=path` (play a `.replay` file from the start; on Windows give
a Windows path: `$(wslpath -w file)`); the sandbox also reads `KILN_LOSE_GPU_AT=n` (destroy
the GPU after frame n, D46); `KILN_SHADER_RELOAD=0` stops the shader
watcher; `KILN_NO_FIRST_INSTANCE=1` makes `Gpu` skip
`INDIRECT_FIRST_INSTANCE`, so meshes draw batch by batch (D85);
`KILN_ASSETS=<baked folder>` (a Windows path for the `.exe`) shows the
sandbox's demo models (and gives it its music); `KILN_AUDIO=0` opens no
sound device; wgpu reads `WGPU_BACKEND=vulkan|dx12|gl`. Under zsh, expand a
variable holding several `A=1 B=2` with `env ${=v}`, not `env $v`.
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

- `docs/ROADMAP.md`: the phases, which are done, and **the games kiln is
  heading for**: first a vertical shoot-'em-up (Phase 15), then a maze
  tower defense (generated maps, towers that lengthen but never block
  the mobs' path; Phase 13b comes before it), later a 3D action RPG with
  decay, slow and drain effects. Each phase's research checks they stay
  possible.
- `docs/DECISIONS.md`: every decision with its evidence (D1–D145)
- `docs/REVIEW-2026-12-09.md`: the open review findings and their fix plan
- `docs/ARCHITECTURE.md`: crate layers and ownership
- `docs/PERFORMANCE.md`: the speed rules
- Each crate's `src/lib.rs` doc comment describes that crate.

## Status and next step

**Done:** Phase 1 `kiln-math`, Phase 2 `kiln-trace`, Phase 3 `kiln-alloc`
(D15–D20), Phase 4 `kiln-platform` + `kiln-render` (research D21–D27,
build D33–D36), Phase 5 2D, text, 3D lines, shader reload, GPU timing
(research D37–D41, build D42–D43), **Phase 6 the game loop: `Game`,
fixed ticks, input and actions, `Camera`, the failure policy** (research
D44–D48, build D49–D50), **Phase 7 `kiln-debug`: the overlay, debug draw,
F12 export** (research D51–D54, build D55–D56), **Phase 8 determinism:
record, replay, pause, step** (research D57–D63, build D64–D65),
**Phase 9 `kiln-jobs` and the frame arena** (research D66–D71, build
D72–D73), **Phase 10 meshes: `kiln-core`, scene targets, GPU-driven
instances** (research D74–D80, review D81–D85, build D86–D88, pre-commit
review D89), **the 2026-12-09 review's fixes** (D90–D98), **Phase 11
assets: `kiln-format`, `kiln-bake`, `kiln-assets`, materials and
bindless textures, hot reload** (research D99–D106, build D107–D108),
**Phase 12 `kiln-world`: stores, effects, the GPU hand-off, scenes,
snapshots and seeking, save games** (research D109–D113, build
D114–D115), **Phase 13 `kiln-physics`: the grid, baked levels, the
character mover, crowds that part** (research D116–D121, build
D122–D123), **Phase 14 `kiln-audio`: the device, the mixer, sounds on
their tick's time, positional sound, baked sounds** (research
D124–D129, build D130), **Phase 15 Strike Flight: the first game, runs
the game asks for, the shift lens** (research D131–D138, build D139).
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
- D43's "submit time varies 2×" is answered (D56): after a vsync wait
  *all* code runs up to 1.8× slower (the core clocks down). Compare CPU
  costs in uncapped runs (`KILN_UNCAPPED=1`) or benchmarks.

CI passed on both jobs for the Phase 5 push (4e9daca, confirmed
2026-12-08).

**Phase 6, as built** (D44–D50; details in DECISIONS):
- A game implements `kiln::Game` (`setup_gpu`, `update`, `render`) and
  calls `kiln::run(config, &mut game)`. The runtime's `Runner` is the
  platform's `FrameHandler` and calls the game as `dyn Game` (D44).
  `Frame::headless` builds a frame by hand: tests and benchmarks drive
  the real `Runner` with no window (`zero_alloc` does).
- `FixedClock` (D45): 60 ticks/s, leftover in ns × rate as a `u64`, at
  most 8 a frame (the rest dropped and counted), `alpha` for drawing
  between ticks. Every measured run ran exactly the ticks owed.
- Input arrives per frame (the platform's `InputState`) and the runtime
  `accumulate`s it into the ticks' state; `render` gets the frame's.
  Actions: `ActionMap` (a `Vec`) evaluated once per tick into bits (D47).
- `setup_gpu` runs again after a lost GPU: the game must rebuild every
  GPU object there. The platform checks `Gpu::is_lost()` before touching
  the GPU each frame; retries each second, gives up after 10 s (D46).
- **wgpu fires the lost callback for a *destroyed* device only at a poll
  with an empty queue**; `Gpu::simulate_loss` waits for the queue (D49).
- **On Wayland (WSLg), `RedrawRequested` never comes after a frame that
  presented nothing** (the compositor's frame callback): paused retries
  and redraws stalled for 250 ms run from `about_to_wait` (D49).
- Mouse capture: `ctx.capture_mouse(true)`; `Locked`, else `Confined`,
  plus a hidden cursor. Alt+Tab frees it; the next click recaptures and
  is swallowed. Raw motion only while captured (D47).
- The lost-GPU rebuild takes ~200 ms in release (D50) and allocates
  (new renderers): expected, not a zero-alloc failure.
- `kiln-trace`'s frame stats count startup as frame 0: a short run's
  "worst" frame is startup (D49).
- Gamepads are still deferred (D48).
- Hand test done (D50): resizing by the corner 80–95 fps (was 31–40),
  minimized keeps ticking, 144 Hz monitor 140 fps at exactly 60 ticks/s.

**Phase 7 research decided** (D51–D54; numbers in DECISIONS):
- D51: the **runtime makes the frame's `FrameEncoder`** and owns the
  `GpuTimer`; the game draws into the encoder `RenderCtx` lends it, the
  overlay adds a pass, one submit. A second submit: +11 µs Vulkan,
  +18 µs DX12, +50 wgpu allocs, ~2 ms on llvmpipe.
- D52: overlay = 240-frame graph (frame bars vs display refresh; CPU
  and GPU lines, GPU filled in 1–2 frames late by frame number),
  p50/p99/worst rebuilt 4×/s, flame chart of each second's slowest frame
  (F2 freezes), counters (allocs, draws, instances, ticks, `counter!`s).
  Hand-written float formatting (47 → 10 ns). `last_frame_zones` drops
  its sort (90% of its cost). F1/F2/F12 are taken from the game's input.
- D53: `kiln::debug::line(..)` etc. are free functions on **per-thread
  queues** (3.9 ns a line; a `static Mutex` is 11.7 ns and 15–35× worse
  contended). Tick shapes last until the next tick (Bevy 0.14's rule);
  render shapes one frame. Compiled out by a feature. Drawn on top until
  Phase 10's depth buffer. 3D needs the game's camera from `RenderCtx`.
- D54: F12 copies the trace under the lock and **encodes and writes on a
  background thread** (encode up to 110 ms; writing into the WSL folder
  from Windows up to 320 ms).

**Phase 7, as built** (D55–D56; details in DECISIONS):
- The runtime makes the frame's `FrameEncoder` and owns the `GpuTimer`;
  the game draws with `ctx.pass(clear, name)` and gives the overlay its
  camera with `ctx.set_camera(&view, &proj)`. One submit a frame.
- `kiln_debug::Overlay` lives in the runtime: `record` each frame (zone
  "debug::record", ~1 µs), `draw` into the encoder ("debug overlay",
  ~8 µs). Its graph shows the *previous* frame (a frame's time is known
  only when the next starts).
- Debug draw is free functions (`kiln::debug::line`, `sphere`, `text`, …)
  on thread-local queues with fixed room. **A thread the game starts
  itself calls `debug::reserve_thread()` once at start and
  `debug::flush_thread()` + `trace::flush_thread()` after its work**, or
  its first shape allocates mid-frame and its zones never show in the
  flame chart. The job pool's workers do this on their own (D71).
- F12's export runs on a persistent thread in `Scope::Dev`; the frame
  stays at 0 kiln allocations.
- `zero_alloc` allows wgpu's count to move ±4 (it follows upload size).
- To see the overlay without a window: a scratch program that runs the
  sandbox through `Runner` + `Frame::headless` into an `Offscreen`, then
  `read_pixels` → PNG (Read shows it). Not kept in the repo.
- Checked by hand at the machine (2026-12-09, the user played the sandbox: everything felt good).

**Phase 8, as decided and built** (D57–D65; details in DECISIONS):
- New crate **`kiln-replay`**: `StateHasher` (512-byte buffer → XXH3-64
  via `xxhash-rust`; `-0.0`→`+0.0`, one NaN; golden-tested), `TickInput`
  (`InputState` + `TickWindow`) encoded as a mask byte + changed fields,
  `Recording` (+ `ReplayCursor`), the `.replay` file (magic, layout
  version, header, inputs, hashes, checksum).
- **`Game::reset(&mut self, seed)` is required**: back to the state before
  tick 0. `Game::hash_state(&self, &mut StateHasher)` is provided (hashes
  nothing: replays then say "not checked"). `Runner::new` calls `reset`.
- The runtime **records every tick from tick 0** (4–8 ns, 1–14 B a tick;
  buffers grow in `Scope::Dev`). F5 saves (export thread,
  `Overlay::write_file`), F6 replays in session / stops, F9 pauses (alpha
  frozen, presses dropped), F10 steps. `Runner::play`, `last_replay`
  (`ReplayReport`). Replays ignore the game's quit/capture requests, use
  the recording's action map (kept afterwards), refuse another tick rate,
  warn on another `Config::build_id`.
- `UpdateCtx::tick` counts from the last reset; `UpdateCtx::replaying`.
- **Clippy bans `Instant::now` / `SystemTime::now`**: engine timing,
  benchmarks and tests mark each site with `#[allow(..., reason)]`.
- `kiln_math::denormals_work()`, checked once a frame (D61).
- **`f32::min/max` of ±0 differ between debug and release** (D61): the
  hasher ignores the sign of zero.
- **The cross-OS test** `games/sandbox/tests/replay.rs` replays
  `tests/data/flight.replay` (recorded on Windows) and re-records the
  script. **Any change to the sandbox's simulation breaks it: re-record
  on Windows** (the file's docs give the commands; the ignored test
  `record_the_flight` writes it to the Windows temp folder).
- Benchmarks that `black_box` every value keep a hasher in memory and
  read 2–3× slow; `black_box` the input once.
- Checked by hand at the machine (2026-12-09, the user played the sandbox: everything felt good).
- D63 (co-op): lockstep fits crowds and needs exactly this phase.

**CI note (2026-12-09):** Phase 7's push once segfaulted in
`kiln-render`'s `gpu` test on Linux (llvmpipe; never reproduced). That
test is now a plain program that runs tests in turn, prints each name
first and closes the GPU before exiting (D65's follow-up). If CI shows
a crash there again, the last `gpu: <name> ...` line names the test.

**Phase 9, as decided and built** (D66–D73; details in DECISIONS):
- **`ctx.jobs`** (`kiln_jobs::Jobs`, owned by the runtime): 7 workers +
  the caller on 8 cores. `for_each`, `for_each_chunk(items, size, |job,
  chunk|)`, `map_into`, `map_chunks_into` (one result per chunk, by
  chunk number), `reduce` (folds those in chunk order), `run(chunks,
  |job|)`; `jobs.named(&STATIC_JOB_NAME)` names the zones. Work is a
  range cut into chunks claimed with one atomic add; no `rayon` (D66).
- **Chunk sizes are fixed by the caller or by the item count, never by
  the thread count**, and results are combined by chunk number: the
  same bits on 1–8 threads (D69). Tests check it, including the
  sandbox's flight replayed on 1/2/4/8-thread pools.
- **`ctx.arena`** (`kiln_alloc::Arena`): the frame's scratch, reset at
  each frame's start; `job.arena` inside a chunk (reset after the job).
  `Copy` values only, or `ctx.arena.vec()`. Full → one counted heap
  block, kept (D70, D72).
- Tree wake (one, then each wakes two), 10 µs spin, then park (D67).
  A sleeping worker takes ~10 µs to *start running* on Windows even
  though the wake call is 1.4 µs; waking more from the caller didn't
  help (D73).
- The caller returns when every chunk is done; the wait for workers to
  leave happens at the start of the next job (D72). `Jobs` isn't
  `Sync`, so a job can't reach its own pool: nesting can't happen.
- Workers are `job 0..6` in the trace; they flush trace + debug draw
  when going idle (runtime hooks `on_start`/`on_idle`). A worker's debug
  shapes handed over after the tick ended show with the next frame.
- **The sandbox's crowd** (100,000 monsters, poison/slow/drain) runs on
  the pool and is fully hashed per tick (49 chunk hashes): **any change
  to it means re-recording `tests/data/flight.replay` on Windows.**
- Miri: a nightly toolchain is installed beside the pinned one
  (`rustup toolchain install nightly --profile minimal --component
  miri,rust-src`); CI pins `nightly-2026-12-09`. Miri can't run
  mimalloc (C): test kiln-alloc there with `--no-default-features`.
- **Benchmarking needs an idle machine:** the user's other project runs
  vitest suites that take most cores, which made one sandbox run's job
  times 5–8× worse. Wait for 30 s of >92% idle in `/proc/stat` first
  (a 10-line script; D66, D73).

**CI for the Phase 9 push (5148023, 2026-12-09):** the Linux,
Windows and `miri` jobs all passed (confirmed 2026-12-09). The Phase 10
research push (96263c4) was running: ask the user for its result.

**Phase 10 research decided** (D74–D80; numbers in DECISIONS):
- D74: **GPU-driven.** Instances are GPU-resident slots (uploaded only
  when changed); a compute pass culls them (bounding sphere, 5 planes:
  2.2 µs Vulkan / 5.4 µs DX12 for 100,000) into per-batch regions with
  atomic counts; one `multi_draw_indexed_indirect` per pipeline (core
  since wgpu 27). Needs `INDIRECT_FIRST_INSTANCE` (RTX, llvmpipe have
  it); without it, one draw per batch with a dynamic offset. wgpu
  checks indirect draws in release (≤6 µs; keep it, DX12's
  `first_instance` relies on it). `kiln-math` gains `Frustum`.
- D75: **instance = 48 bytes**: position `f32×3`, tint `Color`, quat
  `f32×4`, scale `f32×3`, four `Unorm8x4` effect values; plus an 8-byte
  mesh (slot, generation) record (4 bytes until D89). Storage buffer. Uploads are bandwidth-bound
  (~23 GB/s, threads barely help; ~2.9 µs per 1,000 × 64 B): **build in normal memory, copy ≥16 KB
  blocks; never write instance by instance into mapped memory** (10–30×
  slower). Later: upload per tick, interpolate on the GPU (Phase 12).
- D76: **vertex = 24 bytes** (pos `f32×3`, octahedral normal
  `Snorm16x2`, uv `f32×2`); one shared vertex buffer + `u16` index
  buffer (`base_vertex`), a `u32` pool for meshes over 65,535 vertices.
  Triangle order matters (+53–77% shuffled): generated meshes in strip
  order, meshoptimizer in the baker. Runtime meshes: add/replace/remove.
- D77: opaque is **binned, not sorted**; batches ordered by an integer
  key. No depth pre-pass. Coarse GPU distance buckets are a measured
  4–13% option, not built. Transparent (Phase 16): 11-bit radix sort.
- D78: **`Rgba16Float` + `Depth32Float` reversed + MSAA 4×** (resolve
  target; `Config` can turn it off) + **PBR Neutral** tonemap pass into
  the surface's `*Srgb` format; overlay after it. 3D lines and debug
  draw move into the depth-tested HDR pass.
- D79: **`kiln-core`**: `Handle<T>` = `u32` index + `NonZeroU32`
  generation; `Pool<T>` with a free list; a slot whose generation
  would wrap is retired. `Name` (const XXH3-64) waits for Phase 11.
- D80: **AVX-512 (`native`) builds matrices 2.5–3× slower** than
  `x86-64-v3` (kiln-math's `Mat4::from_scale_rotation_translation`:
  670 vs 221 µs per 100,000) but culls 1.4× faster. **CPU benchmarks
  run both ways; `x86-64-v3` decides.** The build must look into
  kiln-math's constructors under `native`. A scratch folder outside the
  repo doesn't get `.cargo/config.toml`'s `native` flag: check binaries
  for `zmm` registers.
- **Open: one big instanced draw is ~2× slower on DX12** than Vulkan
  (100,000 cubes 623 vs 332 µs); 8 draws of 12,500 match within 4%.
  The build's benchmark checks it. Vulkan stays the Windows default.

**Phase 10, as built** (D81–D89; details in DECISIONS):
- **A game draws 3D like this:** keep a `Meshes` store and an
  `Instances` store in the game (plain memory, both survive a lost GPU,
  D90); in `setup_gpu(gpu, formats)` make a
  `MeshRenderer::new(gpu, formats.scene)`. In `render`: change
  instances, `meshes.prepare(ctx.encoder(), &store, &mut instances,
  &view_proj)` **before** opening the pass (D81), then
  `ctx.scene_pass(clear, name)` and `meshes.draw(&mut pass)`. HUD passes
  (`ctx.pass`) come after; the runtime tonemaps in between (D82).
- Renderers are built for a `TargetFormat` (colour, depth or not,
  samples): **scene renderers get `formats.scene`, 2D ones
  `formats.screen`**; a mismatch panics with a message saying so.
- Instances: `add`/`set`/`remove` by handle, or `add_run` + `run_mut`
  for bulk writes (from `ctx.jobs.map_into`). Changes are sent per
  256-slot block: **add things that move together**, or 1% scattered
  changes cost a full upload (220 µs against 55, D88). Scale 0 hides.
- The GPU culls (`cull.wgsl`) and draws with one
  `multi_draw_indexed_indirect` per index width; `MeshRenderer::stats()`
  is the GPU's own count, a few frames late. `draw_batch_by_batch()` /
  `KILN_NO_FIRST_INSTANCE=1` run the fallback (D85).
- Debug shapes and `Lines3d` in the scene pass are depth-tested.
- Each instance's GPU mesh entry is (slot, generation): an instance of
  a removed mesh never draws as the slot's next mesh (D89). Region
  sizes count all generations (an upper bound, never an overflow).
- A run's instances can't be removed one by one (panics): `remove_run`,
  or scale 0 to hide one. A clone of a store is a new store.
- The scene targets are made on the first `scene_pass`: a 2D game holds
  none.
- **wgpu facts met in the build:** a `MAP_READ` buffer may only add
  `COPY_DST`; device features (not adapter features) say what was
  enabled; llvmpipe renders 100,000 instances slowly, so GPU tests use
  small scenes and `zero_alloc` uses a 4,000-cube field
  (`Sandbox::set_field`) and shows the crowd for 12 frames only.
- `zero_alloc`'s wgpu budget is 260 a frame (measured 176–183; the
  window: 195–252). More passes mean more wgpu allocations.
- Measured (D88, RTX, 1080p, MSAA 4×): 100,000 cubes all in view 0.54 ms
  GPU / 52 µs CPU; cull 1.4 µs (Vulkan), 5.4 µs (DX12); all instances
  changed +165 µs; DX12 = Vulkan on the GPU (D74's question closed);
  the sandbox uncapped 2,920 fps.
- D86: AVX-512's slow matrix loop is scatter stores when filling an
  array of `Mat4`; also slows in-place edits of instance arrays (128 vs
  58 µs). `native` stays; measure both ways (the meshes bench under
  `x86-64-v3` on Windows needs `.toolchains` linked into the scratch
  target's parent folder).
- The sandbox: 100,000 lit cubes; **C** (read in `render`, not an
  action, so replays don't change) shows the crowd as instances. The
  simulation is untouched: `flight.replay` still matches.
- The overlay's panel overlaps the sandbox's help panel in a window
  narrower than ~1300 px (seen at 1280; it did before Phase 10 too).
- Checked by hand at the machine (2026-12-09, the user played the sandbox: everything felt good).

**Review of 2026-12-09, fixed** (D90–D98; `docs/REVIEW-2026-12-09.md`
keeps the findings). Things to know from it:
- **Meshes live in a `Meshes` store the game keeps** (R3): build it once
  (outside `setup_gpu`), `add` meshes there, keep the handles; pass it to
  `meshes.prepare(ctx.encoder(), &store, &mut instances, &view_proj)`.
  `setup_gpu` only makes the `MeshRenderer`. Several renderers may draw
  one `Instances` store: changes are per-block epochs (R4).
- **`sin_cos` is exact for every angle but doesn't vectorize** (2.8 ns
  in a loop); **`sin_cos_fast`** is the old code, the same bits up to
  12,288 rad, 0.53 ns, panics beyond in debug builds (D91).
- An action released and pressed in one tick is both (R1); paused frames
  keep presses for the next tick that runs (R25); synthetic key presses
  and Windows' auto-repeats of a key that isn't down are dropped (R2:
  the hand check caught the repeats after the first fix).
- Debug shapes queued on other threads while the main thread is in a
  tick are tick shapes (R7). `JobStats` has `active_waits`,
  `active_wait_ns`, `empty_joins`; the jobs bench a back-to-back case
  (D93). `Recording::hash(t)` / `hashes()` replace the slice (D94).
  `GpuTimer::clock_gap_us()`; `FrameStats::dropped_counters`;
  `RunInfo::{paused, ticks_stepped}`.
- Benchmarks whose `main` grows can shift other cases by code layout
  (`Mat4::inverse` 12.5 → 21 ns): put new cases in an
  `#[inline(never)]` function and compare against a HEAD worktree.
- Under zsh, a command held in a variable runs with `${=cmd}`.
- Checked by hand on Windows (2026-12-09): R2's held keys on focus
  return and R10's live resize. Committed as 4982aa3 (+ the repeat fix
  after it). **CI failed `zero_alloc` on both jobs** (frames 36 and 103):
  R7 gave other threads' debug queues a tick batch that
  `reserve_thread` didn't reserve, so a worker's first shape during a
  tick allocated 0.5 MB mid-frame. It shows only with few workers
  (CI's 4 cores; here `KILN_WORKERS=1`). Fixed: both batches reserved,
  plus a unit test that counts the worker's allocations (`kiln-debug`
  and `kiln-render` unit tests now install the counting allocator;
  before, `thread_stats()` there counted nothing).

**Phase 11 research decided** (D99–D106; numbers in DECISIONS):
- D99: one baked format per asset; **loose files in development, packs
  to ship**. **One loader thread, plain blocking `std::fs` reads** into
  reused buffers (9.3 GB/s on one thread from `C:\`; Windows opens cost
  13 µs a file). Not on `kiln-jobs`. Reading WSL files from the `.exe`
  is 40× slower (0.25 GB/s, 4.3 ms per open).
- D100: little-endian `#[repr(C)]` sections read in place with
  `bytemuck`, at 256-byte offsets, laid out as the GPU copy wants
  (texture rows padded to 256 B). XXH3 checksum on every load (60–150
  GB/s), offsets checked: bad files are errors, never crashes. Format +
  baker version in the header; cache key = XXH3(source + settings +
  baker + format version). **No compression** (textures shrink 1.2–1.5×;
  pure-Rust zstd decodes at 0.4–0.85 GB/s).
- D101: `Name(u64)` in `kiln-core` = const XXH3-64 of the
  **lower-cased** `/` path; parts as `models/x.gltf#mesh/12`. The baker
  refuses collisions. Name → handle by binary search at load time only.
- D102: **the loader thread fills its own `mapped_at_creation` staging
  buffer; the main thread records `copy_buffer_to_*` into the frame's
  encoder, ≤32 MB a frame.** wgpu's `write_texture` holds the queue lock
  `submit` needs during its memcpy; main-thread uploads cost 0.16–0.2 ms
  per MB. Data swaps behind the handle at a frame boundary. New
  `Scope::Assets` for the loader's allocations. Meshes go into the
  game's `Meshes` store as `MeshData` (D90).
- D103: BC7 sRGB (colour), BC7 (data), BC5 (normals), BC4 (single
  channel); mips baked. **Bindless `binding_array`** (own bind group,
  `enable wgpu_binding_array;`, request the binding-array limits;
  Vulkan, DX12, Metal, lavapipe): 0.7–2.9% GPU over one texture; RGBA8
  is up to 32% slower to sample than BC7. Unused slots hold the
  placeholder (DX12 partial binding is slow); capacity 256, ×4 growth;
  rebuild ≤1×/frame (60 ns a view). Materials in a storage buffer; how
  the material index rides with instances is a build choice. GL: a bind
  group per material on the D85 batch-by-batch path.
- D104: **`tools/kiln-bake` is a Linux program run in WSL** (`ctt`'s
  prebuilt ISPC libs don't exist for gnullvm). `gltf` 1.4.1,
  `zune-jpeg` (222 MP/s), `png` (141 MP/s), `ctt` 0.6.1 (**bc7e fast**:
  perceptual for colour, plain RGB for data; Intel BC5/BC4), `meshopt`
  0.7 (cache + fetch; overdraw off). Kiln's own mips: 2×2 box in linear
  light via D38's tables, alpha coverage, normals renormalized. Sponza's
  textures: ~0.5 s on 8 threads. Sponza (Crytek licence) stays in the
  scratchpad: get it from KhronosGroup/glTF-Sample-Assets
  (`Models/Sponza`, sparse checkout).
- D105: `kiln-bake --watch` (inotify in WSL), atomic writes (temp +
  rename), then a **journal file** the game polls from the D40/D95
  watcher thread. **Development's baked folder is on the Windows side**
  (e.g. `%LOCALAPPDATA%\kiln\<game>\baked`): 100 MB loads in ~11 ms
  there, ~0.5 s via `\\wsl.localhost`; WSL writes to `/mnt/c` at
  0.14 GB/s (~10–17 ms per rebaked texture).
- D106: handles `Copy`, no refcounts; explicit unload by handle or
  group; grey placeholder while loading; magenta checker / magenta cube
  + overlay error list for bad assets; after a lost GPU, textures are
  re-read from disk. **Simulation data is fully loaded before the
  first tick that reads it** (replays stay exact).
- The scratch programs (`io`, `bake`, `gpu`) were in the session
  scratchpad; their code is described in each decision.

**Phase 11, as built** (D107–D108; details in DECISIONS):
- **A game loads assets like this:** keep an `Assets` (`Assets::open`
  / `from_env`) in the game; ask with `load_model(name!("models/x.gltf"))`
  etc. (handles at once, placeholders until ready); `wait()` for data
  the simulation reads, before tick 0; `assets.setup_gpu(gpu)` in
  `setup_gpu`; each frame `assets.update(ctx.encoder())`,
  `ctx.set_problems(assets.problems())`, then `renderer.prepare(ctx.
  encoder(), s.meshes, s.materials, s.textures, ..)` with
  `s = assets.stores()`. `Assets` owns the game's `Meshes` and
  `Materials` (`meshes_mut()` for the game's own). The sandbox's
  `Showcase` is the example.
- **Materials ride with meshes** (one per mesh slot), not instances:
  instances stay 48 bytes. Four pipelines (opaque/mask × one/two-sided).
  GL (no bindless) draws material colours only (`mesh_flat.wgsl`).
- Texture slots 0 white, 1 grey (loading; also a flat normal), 2
  magenta checker (error); game textures from 3. **A wgpu staging
  buffer for loader-thread uploads must be `MAP_WRITE | COPY_SRC`**, or
  wgpu adds a hidden copy that lands in the main thread's submit.
- **The loader has back-pressure** (at most 2× the 8 MB budget
  prepared ahead; held textures queue so `wait` never deadlocks).
  Without it, 144 Hz frames took 19–33 ms while loading.
- The journal is polled by the loader thread (250 ms). Save → store
  ~250 ms. Data files reload too: a game applies a new
  `data_version` to simulation state only at a reset.
- `kiln-bake` runs in WSL only (a stub on Windows). Its test
  `end_to_end.rs` bakes the sandbox's assets and runs `watch` in a
  thread. **Sponza is under Crytek's licence: never commit it**; bench
  copies live in the scratchpad / Windows temp.
- `games/sandbox/assets/` are self-made (crate, plant): a scratch
  Python script wrote them; any small glTF works the same.
- `Scope::COUNT` is 5 now (`Scope::Assets`, the loader thread).
- Checked by hand at the machine (2026-12-09, the user played the sandbox: everything felt good).

CI passed for the `zero_alloc` fix, the Phase 11 research push
(37d615d) and the Phase 11 build push (44a227e); confirmed 2026-12-09.

**Phase 12 research decided** (D109–D113; numbers in DECISIONS; scratch
programs `world` (models, hierarchy, effects, hand-off) and `compile`
were in the session scratchpad, plus a scratch clone of the repo whose
cull pass blended previous/current instances):
- D109: **no ECS: `Store<T>` per kind of thing** (dense `Vec<T>` +
  handle index, swap-remove, slices for the jobs, deterministic order,
  `T: Copy`). Beat bevy_ecs 0.20 / hecs 0.11 / shipyard 0.11 at
  everything but iterating a minority with an optional component, so
  optional state gets its own store naming its owner. Edit-to-build
  0.15 s (bevy 0.37 s). AoS under `native` is slow again (D86): v3
  decides.
- D110: **effects = a flat list per kind**, `{target handle, value, end
  tick}`, one `retain` pass into per-target accumulators: 0.7–0.85 ns
  per effect; 1,000 × 10 = 7 µs a tick. No `match` on kind, no
  countdown writes.
- D111: `Transform` = TRS (lossy under non-uniform scale); roots never
  propagate; `Hierarchy` in level order with dirty flags.
- D112: **the game writes instances on the tick; the renderer keeps
  previous + current on the GPU; the cull pass blends by alpha** (+4–17
  µs GPU at 100,000; CPU blending would be ~470 µs a frame). `snap` for
  teleports.
- D113: snapshots = raw store copies (same build, bounded ring, replays
  seek from them); save games = tagged fields (protobuf's rule);
  scenes baked from glTF `extras` (or text) into spawn records with a
  game-registered spawner per kind; `store.hash_into` for `Pod` stores.

**Phase 12, as built** (D114–D115; details in DECISIONS):
- **A game's world is a struct of `kiln_world::Store<T>`s** (`T: Copy`),
  plus `Effects<T, V>` lists and a `Hierarchy` for attached things.
  In `Game::reset` call **`store.reset()`, not `clear()`**: `clear`
  bumps generations, so a second reset gives other handle bits and
  replays diverge at tick 0 (effects hash their targets' handles).
- Instances are written **on the tick**; the cull pass blends previous
  and current by alpha (`Blend` on the `FrameEncoder`, set by the
  runtime). `instances.snap*` for respawns and teleports.
- `Game::save_snapshot` / `load_snapshot` with `Snapshot::save(&x)` /
  `load(&mut x)` in the same order. Ring of 24, one every 300 ticks;
  `Runner::seek(tick)`, **F7 rewinds 5 s**.
- Scenes: `.scene` text or glTF `kind` extras → `assets.load_scene`
  → `Spawners::spawn`. Save games: `kiln_world::save` (numbered fields,
  a version number, `write_file` atomic).
- **The sandbox's world is in `games/sandbox/src/world.rs`**: the crowd
  (`Store<Monster>`, poison/slow/drain), the arena from
  `assets/levels/arena.scene`; G carries a tower, R restarts, F3 saves
  (temp folder), F4 loads. **Any change to its simulation or to what
  `hash_state` writes (including `Effects::hash_into`) means
  re-recording `tests/data/flight.replay` on Windows.**
- Under zsh a loop running `$cmd` doesn't split it into words (it ran
  nothing in 90 ms): time such loops under `bash -c`.
- Checked by hand on Windows (2026-12-09): the arena's towers show and
  move; R, F3, F4, F7 and scene edits checked by the user's play
  (2026-12-09).
- **CI segfaulted `kiln-render --lib` on Linux** (the Phase 12 research
  push; never reproduced here in 240 runs on 1–8 cores). Its GPU unit
  tests now take `crate::gpu_test(name)`: one GPU at a time, the name
  written to stderr past libtest's capture. If it crashes again, the
  last `kiln-render gpu unit test:` line names the test.

**Phase 13 research decided** (D116–D121; numbers in DECISIONS; the
scratch program `physics` (modules `broad`, `shmup`, `level`, `cc`,
`crowd`, with rapier 0.36 / parry 0.31 as baselines) was in the session
scratchpad):
- D116: **no physics world**: the game's stores hold its things; each
  tick it hands `kiln-physics` positions and radii. **Moving things: a
  uniform grid over X/Z rebuilt every tick** (counting sort; dense cells
  when ≤4 cells a body, else sorted cell keys with a forward cursor).
  2.6–2.8× faster than parry's BVH (rapier's broad phase); SAP and
  hashed cells lose. Pairs split into 64 bands of rows on the pool,
  joined in band order. Big things kept aside. **Grid the many small
  things, let the few big ones ask** (shmup: 1.4–5× faster).
- D117: **the level is a binary BVH** (binned SAH, 32-byte nodes,
  triangles in leaf order), baked by `kiln-bake` (new baked kind),
  `Level::build` for generated maps (5–15 ms). Rays match parry's.
- D118: shapes sphere, capsule, oriented box, static triangles; **exact
  capsule sweep** (end spheres vs face/edges, corners as rays vs the
  capsule, edge vs the capsule's side).
- D119: **character mover = sweep and slide**, ≤4 iterations, 1 cm
  skin, then a recovery step (the research saw 33 deep endings in
  180,000 moves at 150 m/s); ground probe, slope limit by cosine,
  steps, snapping. 3–6 µs a move, 0 tunnelling; rapier's 44–90 µs.
- D120: **no rigid-body solver**; crowd `separate` gathers each body's
  pushes from the 3×3 cells (10,000: 0.24 ms on the pool, same bits on
  1 and 8 threads). rapier + `enhanced-determinism` if ever needed.
- D121: `+ − × ÷ sqrt` only (Rust never fuses into FMA by itself);
  hashes matched Linux/Windows, native/v3, 1/8 threads.
- Building the scratch for Windows needs no repo link: set
  `CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER`, `CC_…` and `AR_…`
  to the llvm-mingw under `~/.local/share/kiln/`, copy the `.exe` to
  the Windows temp folder and run it there.

**Phase 13, as built** (D122–D123; details in DECISIONS):
- **A game uses physics like this:** keep a `Grid` (made once
  `with_capacity`) and a `Level` (`Level::build` for generated maps, or
  `assets.load_level(name!("x.gltf#level"))`, baked from glTF nodes
  with a `collision` extra: `true`, `"only"` (not drawn), `false`; or
  the scene's `"collision": "all"`). Each tick: `grid.build_with(n,
  |i| Body::...)`, then `pairs_on` / `touching` / `in_reach` /
  `along` / `separate(Some(ctx.jobs), ..)`, and `Mover::move_by(
  Obstacles::with_bodies(&level, &grid, me), ..)` for a character.
  Gravity and jumps are the game's (`motion.y`).
- **Bodies are upright capsules** (`Body::sphere` / `Body::upright`):
  things on different floors don't touch. Bodies are never ground.
- `kiln-physics` is layer 3 (its drawing needs `kiln-debug`, under its
  `debug-draw` feature; the `kiln` facade turns it on). `kiln-assets`
  is layer 4 (it holds levels). The baker builds levels with no GPU
  crate.
- **Tunnelling is measured as:** the straight line between the centres
  *and* the step's path (up, across, down) both cross a surface
  (`tests/common/mod.rs::tunnelled`). The straight line alone counts a
  step off a ledge.
- **The golden hash** (`crates/physics/tests/golden.rs`) changes with
  any physics result, or with the generated test level
  (`tests/common/mod.rs`): update `GOLDEN` after checking the change
  was meant, and run it on Windows too (`cargo wtest -p kiln-physics`).
- **The sandbox:** V walks the course (`games/sandbox/src/course.rs`),
  Space jumps, Shift runs; the crowd (now ±200 m, 0.63 a square metre)
  is separated every tick and blocks the character. `course.gltf` must
  hold exactly `course::triangles` (a test checks; the ignored
  `write_the_course` rewrites it). **Tests that run the sandbox's
  crowd set `config.seed`**: without it the crowd differs each run.
  The flight replay now ends with a walk (re-recorded on Windows).
- The sandbox's tick is 2.3 ms (0.89 before): separating 100,000
  monsters. The grid build is single-threaded (0.6 ms).
- Checked by hand at the machine (2026-12-09, the user played the sandbox: everything felt good).

Every hand check through Phase 13 is done: the user played the sandbox
on 2026-12-09 and everything felt good.

**Phase 14 research decided** (D124–D129; numbers in DECISIONS; the
scratch program `audio` (modules `device`, `lowlat`, `queue`, `codec`,
`qoa`, `mix`, `sched`, `kirab`) was in the session scratchpad; its
Windows `.exe` ran from the Windows temp folder):
- D124: **cpal 0.18.2**, WASAPI shared, event-driven; **mix inside its
  callback**. Windows fixes the period at 10 ms (441 frames at this
  device's 44.1 kHz) whatever buffer size is asked; latency ~32 ms;
  **0 allocations on cpal's audio thread**; it follows default-device
  changes. Open at **48 kHz**: Windows converts (+1.4 ms).
  `IAudioClient3` only reaches 7 ms periods here: not worth it. No
  device = run silently, retry each second. **cpal on Linux needs
  `libasound2-dev` + `pkg-config`** (installed here; CI's Linux job
  installs them); WSL has no ALSA device anyway.
- D125: `rtrb` rings game → audio (40-byte `Copy` commands) and audio →
  game (reports, freed sound data: the audio thread never frees). 64
  commands a frame cost <1 µs.
- D126: sounds baked to **48 kHz, 16-bit PCM (≤10 s) or QOA (longer)**;
  kiln's own QOA codec (bit-exact with the spec; decoder 2–3 ns a sample,
  no allocation). symphonia Vorbis is as fast but allocates per packet;
  symphonia lives in the baker only. No streaming: a 3-min track is
  7 MB as QOA.
- D127: mix 48 kHz stereo `f32`; speed-1 voices copy (0.6 ns a
  voice-frame; 64 voices = 0.2% of a core), pitched voices cubic Hermite
  (2.0 ns); kira 0.12 is 6.0–6.7 ns. Per-voice interpolation is poor
  above a few kHz (cubic 42 dB at 6 kHz): never use it to change rates.
  Gain ramps, 5 ms fade on stop, buses + limiter, 128 voices with
  instance limits and virtual voices.
- D128: commands carry their tick's time (`kiln_trace::now()`); sounds
  start at tick time + an **adaptive peak-hold delay** (spread 13 → 0.4
  ms at 144 Hz for +8 ms). `render`'s commands play at once.
- D129: listener + emitters, inverse distance clamped, equal-power pan;
  an "audio" trace track via the report ring + `audio_zone` (like
  `gpu_zone`); F9 pauses game buses, seek/reset stops game voices.

**Phase 14, as built** (D130; details in DECISIONS):
- **A game plays sounds like this:** keep the sounds in `Assets`
  (`assets.load_sound(name!("sounds/x.wav"))`, or your own via
  `assets.sounds_mut().add(SoundData::from_f32(..))`) and return
  `Some(self.assets.sounds_mut())` from **`Game::sounds`**: the runtime
  sends what changed to the audio thread each frame, before the ticks.
  Then `ctx.audio.play(handle, Play::at(pos))` in `update` (starts at
  the tick's own time + the adaptive delay) or in `render` (at once).
  Keep the `Voice` to stop / move / re-pitch it (`is_playing`).
- **Sound never changes the simulation:** ticks only read state to
  decide what to play; audio isn't hashed or snapshotted. The runtime
  stops tick sounds on replay/seek/rewind (a game's own restart must
  stop its looping voices itself: the sandbox's hums watch
  `arena.epoch`).
- `SoundSettings` (instance limit, priority, distances) live in the
  store and survive reloads. `Play::music()` / `Play::ui()` buses don't
  follow the ticks (F9 leaves them).
- The callback (cpal's thread) is `Scope::Kiln` and allocates 0; the
  device thread is `Scope::Audio` (`Scope::COUNT` is 6). With no device
  the mixer is parked and `begin_frame` drains it.
- **On Linux the device thread checks `/proc/asound/cards` (or an ALSA
  config) before opening**: ALSA spams stderr on every failed open. WSL
  and CI have no card: one "no sound" line, then silence.
- The QOA codec (encoder and decoder) is in `kiln-format`; the baker's
  `sound` module decodes with symphonia and converts with a 128-tap
  sinc. **QOA under `native` is ~2× slower than `x86-64-v3`** (AVX-512
  again, D86).
- The sandbox: B fires, M toggles music (`assets/sounds/music.wav`,
  generated by `tests/sounds.rs`), towers hum, jumps/landings/deaths
  sound. `flight.replay` was untouched.
- Heard by the user on Windows (2026-12-10): the sandbox's sound seemed
  ok (no clicks, dropouts or uneven rapid fire reported).

- **`.gitattributes` keeps LF everywhere and assets byte for byte**:
  GitHub's Windows runner checked `course.gltf` out with CRLF and the
  sandbox's `course` test failed there; `cargo wtest` can't catch that
  (it runs on the WSL checkout).

**Phase 15 research decided** (D131–D138; numbers in DECISIONS; the
scratch programs `shapes` (the models rendered to PNGs through
`MeshRenderer`) and `shmup-bench` (patterns, hit tests, the sfxr port)
were in the session scratchpad):
- D131: models built in the game's code (bevelled plates from
  outlines, faceted hulls, tubes, gems, capsules), one tint per part,
  parts as equal-length runs. **The user's colour rules:** enemies red
  `#E82226` on charcoal with yellow eyes; enemy bullets a deep-yellow
  core in a pale ring (the core hits); player shots violet capsules;
  pickups a green gem in blue plates; ground blended 48% toward haze
  `#A8B2BE`; flyers cast flattened shadows, bullets don't. So
  explosions must not be yellow or orange.
- D132: a shift-lens camera (off-centre perspective, straight down)
  over a fixed 36 × 20.25 m play area; kiln-math gains the projection.
- D133: flyers in play-area coordinates; the camera moves over
  world-space ground; scroll = tick × speed.
- D134: the level = spawn records keyed by scroll distance (a data
  file); patterns = op lists run by an interpreter with `Copy` state
  (0.9 µs a tick, same bits as Rust code); no script language.
- D135: brute-force hits (1.9 µs a tick); 0.15 m hitbox, bullets' 0.13 m
  core.
- D136: sfxr port for effects (MIT; 0.06–0.5 ms a sound), normalised to
  0.7 peak. Samples for the user in `%TEMP%\kiln-sounds`.
- D137: menus in `render`; the runtime gains "start a run", "pause /
  resume", "play the last run" requests.
- D138: keyboard only; the budgets and how the build checks them.

**Phase 15, as built** (D139; details in DECISIONS):
- **Strike Flight** (`games/strike-flight`): `sim` (everything that
  decides a run, one `Clone` struct, hashed every tick), `level` +
  `pattern` (`assets/data/level.txt`, `patterns.txt`: built in with
  `include_str!`, reloadable via `KILN_ASSETS`; a reload restarts the
  run), `view` (instances, camera, ground chunks, shadows), `models`,
  `synth` (sfxr port, MIT) + `sounds`, the screens and HUD in `lib.rs`.
- **Things that fly live in fixed `Slots`**, not `Store`s: a slot is
  also the thing's instance in every run of its kind, so the GPU's
  tick blend never slides one bullet into another's place; new slots
  are snapped (`born + 1 >= tick`).
- **Ground things are seen through the camera's perspective**:
  `ground_to_play` / `play_to_ground` (×0.873 toward the line of
  sight), so turrets are hit where they're seen.
- **The game asks the runtime for runs** (D137): `ctx.start_run()`,
  `set_paused`, `play_run_from(tick)`, `skip_replay()`, `ctx.replay`.
  The menus pause the ticks; a game pause shows no "PAUSED" banner.
  **Headless runs (no GPU) never call `render`**: tests start with the
  run `Runner::new` began, and screens only change with a GPU.
- **Any change to the simulation or the level files breaks
  `tests/data/run.replay`**: re-record it on Windows (command above;
  the test file's docs say where to copy it from).
- `Mat4::frustum_infinite_reverse_rh` (off-centre projection);
  `Instances::reserve_snaps` (the game reserves 16,384).
- High scores: `%LOCALAPPDATA%\kiln\strike-flight\scores.save`
  (`KILN_SCORES` moves it; forwarded by `scripts/win-runner.sh`).
- Measured: a tick ~1 µs, writing instances ~8 µs; the window
  uncapped at ~4,000 fps, CPU p99 0.40 ms (budget 4 ms).
- To see the game without a window: a scratch program running it
  through `Runner` + `Frame::headless` into an `Offscreen`, then
  `read_pixels` → PNG (the session's `strike-shots`; not kept).

- Played by the user on Windows (2026-12-10): "played great and felt
  good".

CI for the Phase 15 build push (2cae158) failed only at the Linux
job's last step, `cargo doc` (a public doc linked a private constant);
fixed in 1f7c1b9, which also added CI's doc command to the list above.
Ask the user what the Actions tab shows for 1f7c1b9, and for the
Windows job.

**Phase 13b research decided** (D140–D145; numbers in DECISIONS; the
scratch program `nav` (modules `td`, `follow`, `level`, `crowd`, with
rerecast 0.5.1, polyanya 0.18, pathfinding 4.17 and dodgy 0.3 as
baselines) was in the session scratchpad):
- D140: **`kiln-nav` = one `NavGrid` of walkable spans** (per cell,
  each standing height, four links); flat grids are one span per cell
  (the tower defense), 3D grids are **built at run time from the
  physics `Level`**: rays down each column, an upright capsule the
  agent's size for room, links within the climb. No navmesh, no Recast
  in the engine: polygon fields were 13× cheaper but the paths no
  better, and walking polygons broke in three ways. rerecast's spans
  dropped a 30° ramp (its ledge filter vs a 0.4 m climb at 0.4 m cells).
- D141: fields = 8-way Dijkstra, costs 5/7 × a cost byte per span,
  Dial's buckets, branch-free, arrows written as cells settle, any
  number of goals, an optional distance limit. **Benchmarks of searches
  must rotate over several maps**: one map run 50 times lets the branch
  predictor learn the maze (small random maps read 6–9× fast).
- D142: agents aim at the farthest span in sight along the arrows
  (look-ahead 8), re-aiming on reaching it, on a wall, or every 10
  ticks; `NavGrid::path` = A* + pulling for clicks.
- D143: `would_block` (ring test, then an early-stopping 4-way search;
  4-way reachability equals 8-way without corner cutting) and
  `cut_cells` (one Tarjan pass: every 1×1 cell's answer, for the build
  overlay). Required cells (spawns, monsters' cells) come from the game.
- D144: chasers = field + `Grid::separate` + stepping along spans
  (not the capsule mover, not ORCA): ~0.2 ms a tick for 500.
- D145: whole numbers, fixed orders, fixed chunks; nothing allocates
  per tick.

**Next: Phase 13b's build** (`crates/nav`, a sandbox demo of 500
chasers on the course, tests incl. a replay on 1/8 threads), once the
user has seen the research.

**Pending decisions:**
- The **MSVC target** (`cargo-xwin`, which needs the user to accept
  Microsoft's CRT/SDK licence) is only needed for wgpu's `static-dxc`
  (Shader Model 6 on DX12) and for a native Windows `kiln-bake` (D104:
  `ctt` ships prebuilt texture-compressor libraries only for MSVC). Ask
  when a feature needs it (D23).
- A license, if kiln goes public. The Rust norm is MIT OR Apache-2.0. Ask
  the user; crates stay `publish = false` until then.
