# Roadmap

> **Direction:** kiln is a production-grade engine that renders on the
> **GPU with wgpu** (D21). The phases from 5 on were rewritten on
> 2026-12-08 for that goal: the earlier plan was a CPU software renderer
> built as a Rust course. Each phase below is an outline. Its details are
> settled by that phase's own research, recorded in `docs/DECISIONS.md`
> before any code.

Kiln is a **3D engine that renders on the GPU** through wgpu, a safe Rust
library over Vulkan, DirectX 12 and Metal. Phases 1–3 built the foundations
(maths, profiling, allocation counting), Phase 4 opened a window and drove
the GPU, Phase 5 added 2D drawing, text, 3D lines and live shader
reloading, and Phase 6 the game loop: fixed ticks, keyboard and mouse,
and recovery from a lost GPU. The phases after it build the renderer and
the tools on top.

The engine is built bottom-up, one crate at a time, and each phase ends with
something you can run or test.

**How it's built (since Phase 1):** Claude writes the code and you direct:
you decide what to build, try what each phase produces, and steer. **Every
phase starts with research:** current best practice for that phase, and
benchmarks on this machine for any choice that affects speed. Each decision
and its evidence goes into `docs/DECISIONS.md` before the code is written.

Every phase from 5 on has the same parts:
- **Engine ideas:** what the phase is for, in plain terms
- **Research first:** the questions its research must answer with
  measurements
- **Steps:** the work, in outline
- **Measure it** and **Done when:** the finish line

Every phase also ends the same way (CLAUDE.md): tests, benchmarks recorded
in DECISIONS, docs, a clean clippy, a sandbox demo you can run, and the
edit-to-run time checked against its budget (D28).

**Overview**

| Phase | What | You get |
|---|---|---|
| 0 | Rust basics | Optional now: Claude writes the code |
| 1 | `kiln-math` | Vectors, matrices, the camera math. **Done** |
| 2 | `kiln-trace` | Zones, frame stats, Perfetto timelines. **Done** |
| 3 | `kiln-alloc` | Allocation counting, "who allocated?". **Done** |
| 4 | `kiln-platform` + `kiln-render` start | A window, the GPU, a paced frame loop, Windows builds. **Done** |
| 5 | `kiln-render` 2D | Batched quads, lines, text; shaders that hot-reload; a wireframe cube. **Done** |
| 6 | `kiln-input` + `kiln-runtime` | The game loop, keyboard and mouse, a fly-through camera. **Done** |
| 7 | `kiln-debug` | The in-game overlay |
| 8 | Determinism | Record, replay, single-step, identical on every OS |
| 9 | `kiln-jobs` + frame arena | Every core working; scratch memory that costs nothing |
| 10 | 3D meshes | Lit, depth-tested meshes, 100,000 instances |
| 11 | `kiln-bake` + `kiln-assets` | glTF and textures, baked offline, loaded in the background, hot-reloaded |
| 12 | `kiln-world` | Entities, scenes, save and load |
| 13 | `kiln-physics` | Collision, ray casts, a character controller |
| 14 | `kiln-audio` | Mixed, positional sound |
| 15 | First game | A small complete game |
| 16 | Lighting and materials | PBR, shadows, post-processing |
| 17 | `kiln-anim` | Skeletal animation |
| 18 | UI and fonts | Menus, HUDs, sharp text |

---

## Phase 0: Rust basics (optional)

Claude writes the code, so this is only for following along. The Rust Book
(<https://doc.rust-lang.org/book/>) chapters 1–10 cover what the code uses,
and `docs/RUST_PRIMER.md` maps Rust to web-development ideas. Install the
**rust-analyzer** editor extension (on the WSL side in VS Code) to see types
and jump to definitions.

---

## Phase 1: `kiln-math` (done)

Vectors, matrices, rotations, bounding boxes, colours, random numbers and
portable trigonometry: the base layer of the whole engine. Research and
evidence for every choice: `docs/DECISIONS.md`, entries D2–D8.

**Built:**
- `Vec2`, `Vec3` (12 bytes), `Vec4`: operators, `dot`, `cross`, `length`,
  `normalize`, `normalize_or_zero`, `lerp`, `min`/`max`, `abs_diff_eq`
- `Mat4`: translation, scale, rotations, `from_quat`,
  `from_scale_rotation_translation`, `look_at_rh`/`look_to_rh` (view),
  `perspective_infinite_reverse_rh` (projection), `inverse`, `determinant`,
  `transpose`, `transform_point3`/`transform_vector3`/`project_point3`
- `Quat`: axis-angle, composition, rotating vectors, `inverse`, `nlerp`
  (brought forward from Phase 11)
- `Aabb`: `overlaps`, `contains_point`, `closest_point`, `union`,
  `from_points`
- `Color(u32)`, packed `0x00RRGGBB`
- `Rng` (SplitMix64): `next_u32`/`u64`/`f32`, unbiased `below`,
  `range_i32`/`range_f32`, `chance`, independent `stream`s, plus `hash64`
- `sin`, `cos`, `sin_cos`, `tan`: bit-identical on every platform, faster
  than `std` in loops

**Conventions** (written at the top of `crates/math/src/lib.rs`):
- **Right-handed, +Y up, the camera looks down -Z**, +X is right.
- **Column vectors:** `m * v`; `a * b` applies `b` first, then `a`.
- **Column-major `Mat4`:** `Mat4 { cols: [Vec4; 4] }`; column 3 is the
  translation.
- **Reversed depth with an infinite far plane:** after the perspective
  divide, depth is `near / distance`: 1 at the near plane, approaching 0
  far away. Larger means closer, so the depth buffer is cleared to 0. There
  is no far plane to clip against.
- **Radians** everywhere. API names follow the `glam` library.

**Checked by:**
- `cargo test -p kiln-math`: 40 tests. Unit tests, randomized property tests
  (5,000+ random cases each: inverses round-trip, rotations keep lengths,
  view matrices keep distances, ...), the official SplitMix64 reference
  sequence, and a golden hash pinning the exact bits of `sin_cos`. All of
  them pass under all three CPU targets, in debug and release.
- `cargo bench -p kiln-math`: timings of every hot operation (see D7).
- `cargo clippy`: bans every platform-dependent `std` float function
  (D6, D30) and `HashMap`, and requires docs on every public item.

---

## Phase 2: `kiln-trace` (done)

Observability before pixels: profiling zones, counters, frame statistics,
and export to Perfetto. Research and evidence: `docs/DECISIONS.md`, D9–D13.

**Built:**
- `zone!("name")`: times the rest of the block. 15.5 ns, no locks, no
  allocation, any thread. Compiles to nothing without the `enabled` feature.
- `counter!("name", value)`: a per-frame number, graphed in Perfetto.
- `end_frame()`: closes a frame and hands the main thread's zones over.
  `flush_thread()` does the same for worker threads.
- `frame_stats()`: last / p50 / p99 / worst frame time over 512 frames, plus
  dropped zones.
- `last_frame_zones(&mut vec)` and `last_frame_counters(&mut vec)`: what
  the Phase 7 overlay will draw. They reuse the caller's buffer.
- `export_perfetto(path)`: the last ~4 seconds as a Perfetto protobuf trace,
  with one row per thread, a frames row, and counter graphs.
- Thread naming with `set_thread_name`, and slot reuse for short-lived threads.

**How it works:** the CPU cycle counter (`rdtsc`), calibrated against the
OS clock every frame. 16-byte records go into per-thread buffers, which are
flushed once per frame into fixed-size rings. See `crates/trace/src/lib.rs`.

**Try it:** `cargo run -p sandbox --release` profiles 300 frames of fake work
on two threads, prints statistics and the last frame's zones, and writes
`sandbox.pftrace`. Open that file at <https://ui.perfetto.dev>.

**Checked by:** 10 tests, including an end-to-end test (nested zones, worker
threads, counters, statistics, and decoding the exported protobuf), plus
validation of real exports with Perfetto's `trace_processor` v59.1 (0 import
errors). `cargo bench -p kiln-trace --features enabled` measures tracing's
own cost.

---

## Phase 3: `kiln-alloc`, counting allocations (done)

Every heap allocation is counted, every frame, so "zero allocations per
frame" is measured rather than hoped for. Research and evidence:
`docs/DECISIONS.md`, D15–D20.

**Built:**
- `CountingAlloc`: the global allocator, over mimalloc v2 (D26, D31; `mimalloc`
  feature, on by default; off = the system allocator). Counting adds
  about 0.3 ns per call, and mimalloc plus counting is twice as fast as
  bare glibc on mixed-size workloads (D31).
- `stats()`: a `Copy` snapshot (allocations, frees, reallocations, bytes
  each way, live bytes, sampled peak) in 0.17 µs. `AllocStats::since`
  turns two snapshots into "this frame". `thread_stats()` counts the
  calling thread only, for exact checks while other threads run.
- Per-thread counter slots (256, recycled when threads exit), so threads
  never slow each other down.
- `backtraces` feature: `kiln::alloc::backtraces::arm()` records the call
  stack of each allocation; `report()` names the code responsible, trimmed
  to your own functions. Turn it on with `kiln`'s `alloc-backtraces`
  feature.
- `kiln-trace` hands a finished thread's 1 MB recording buffers to the next
  thread that takes its slot.
- The sandbox now uses one persistent worker thread instead of starting a
  thread every frame, and graphs heap allocations, bytes and live memory per
  frame as trace counters.

**Try it:**
- `cargo run -p sandbox --release` first prints which everyday lines
  allocate (a fresh `Vec` or `format!` in a loop: 1,000 allocations; a
  reused `Vec` or `String`: 0), then runs 300 frames: frame 0 makes 11
  allocations while it sets up, every later frame makes 0. In
  `sandbox.pftrace` (open at <https://ui.perfetto.dev>) the counts are
  graphs under the zones.
- `cargo run -p sandbox --release --features backtraces` also prints who
  made those setup allocations, function by function.
- Make a frame allocate (say, add `format!("{sum}")` in
  `games/sandbox/src/lib.rs`) and run `cargo test -p sandbox`: the test
  fails and names the frame.

**Checked by:** 9 unit tests and 3 doc examples in `kiln-alloc` (plus one
for `backtraces`), including a randomized test
(50 seeds × 2,000 random allocations, reallocations and frees, compared
against a model) and tests that threads count exactly and hand their slots
back. End-to-end, `games/sandbox/tests/zero_alloc.rs` runs the sandbox's
real frame loop and fails on any allocation, and
`crates/trace/tests/recycling.rs` checks short-lived threads reuse their
buffers. `cargo bench -p kiln-alloc` measures the counting's cost (D20).

---

## Phase 4: `kiln-platform` + `kiln-render` start: a window and the GPU (done)

A window, the GPU, a paced frame loop, and Windows builds from WSL2.
Research and evidence: `docs/DECISIONS.md`, D21–D27 (research) and D33–D36
(the build and its measurements).

**Engine ideas:**
- **The OS owns the window and decides when you get events.** winit runs
  the main loop and calls you, like event listeners in a browser.
- **The GPU is a second computer.** You record a list of commands, submit
  it, and the GPU runs it later, while the CPU starts the next frame.
- **Vsync paces the whole engine.** The frame loop waits for a free screen
  buffer, and *where* it waits decides how old the player's input is.

**Built:**
- **Windows builds from WSL2** (D33): `scripts/setup-windows.sh` installs
  the target and a pinned llvm-mingw outside the repo; `cargo win`,
  `cargo wtest` and `cargo wbuild` build for Windows and run there through
  a cargo runner.
- **`kiln-render`** (D35): `Gpu` (headless or for a window), `Surface`
  (sRGB format, vsync or uncapped, pre-acquire, recovery from outdated and
  lost surfaces), `Offscreen` with pixel readback, and `TriangleRenderer`:
  any number of triangles in one instanced draw. No wgpu type is public;
  it never names winit.
- **`kiln-platform`** (D35): `run(config, &mut dyn FrameHandler)`, the D25
  frame order (frame, present, acquire the next buffer), Escape quits,
  physical keys translated to `kiln_input::Key`, and a fallback limiter
  for when vsync stops pacing (a sleeping display).
- **`kiln-input`** start: `Key` (Escape and the arrows), `KeySet`,
  `InputState` with pressed/released per tick.
- **`kiln-alloc` scopes** (D34): wgpu's allocations count as "renderer",
  winit's as "platform", kiln's own apart. Cost: within noise.
- **Sandbox:** a window with a drifting background and 4,096 spinning
  triangles (Up/Down: double/halve, up to 262,144), with the Phase 3 fake
  work still running. It prints the GPU, frame times and allocations per
  frame by scope, and writes `sandbox.pftrace`. `KILN_UNCAPPED=1` and
  `KILN_FRAMES=n` for measuring.
- Zones `platform::acquire`, `platform::present`, `platform::limit`,
  `render::encode`, `render::submit`; counters for allocations by scope,
  input age and the limiter.

**Measured (D36):**
- Windows, Vulkan, vsync: 60.0 fps; the frame waits 14 ms in
  `platform::acquire`, between frames; input age about 1.1 ms (the fake
  work).
- Draw submission as D21 predicted: kiln's 10,000-triangle draw costs
  30–43 µs of CPU, against 1.1–1.9 ms for one draw per triangle.
- Edit-to-run 0.37–0.56 s on both targets and both profiles (budgets 2 s
  and 5 s). `fast` code runs as fast as `release` here.
- Per frame: kiln 0 allocations; wgpu 96–101 in a window, a steady 50–57
  offscreen; winit 0–6.

**Checked by:**
- `cargo test -p kiln-render`: 7 headless GPU tests read back exact pixels
  (clear colour, sRGB encoding, position, orientation, rotation, aspect,
  draw order, buffer growth, 10,000 triangles). They pass on llvmpipe,
  and on the RTX under DX12 and Vulkan.
- `games/sandbox/tests/zero_alloc.rs`: the real frames, drawing offscreen,
  make 0 kiln allocations for 200 frames, and wgpu's count stays the same
  every frame, under a budget.
- Randomized tests: scoped allocation counts against a model, key events
  against a model, the limiter's decisions.
- `cargo wtest --workspace --all-features`: everything passes natively on
  Windows. CI runs the GPU tests on Linux with llvmpipe.

**Left for later:**
- Resizing is handled in code (drop the held buffer, reconfigure,
  re-acquire) but has no automated test: drag the window's edge during
  `cargo win -p sandbox` to check it, and give Phase 6's loop a resize
  test.
- The MSVC target (Shader Model 6 on DX12) is still deferred (D23).
- WSL2's OpenGL path needs `libxkbcommon-x11-0` and `libxcb-xkb1`
  (`sudo apt install`); WSLg's Vulkan (llvmpipe) works without them.

---

## Phase 5: `kiln-render` 2D: quads, lines, text, shaders from files (done)

2D drawing, text, 3D debug lines, shaders that reload while the game runs,
and the GPU's own timings. Research and evidence: `docs/DECISIONS.md`,
D37–D41 (research) and D42–D43 (the build and its measurements).

**Engine ideas:**
- **Batching.** A thousand rectangles are one buffer upload and one
  instanced draw, not a thousand draws (D21). Like building one DOM
  fragment and inserting it once, instead of touching the page per item.
- **Shaders are data.** WGSL files reload when they change on disk, so
  tuning a shader needs no Rust build (D28).
- **GPU time is separate from CPU time.** Zones time the CPU; GPU timestamp
  queries time the GPU's own work.

**Built:**
- **Frames and passes** (D42): `FrameEncoder` collects a frame's GPU work
  and submits it once. Renderers draw into a `Pass`: one target, cleared
  or kept. Uploads go through a pooled staging belt, one per frame being
  built.
- **`Canvas` + `CanvasRenderer`** (D37): rects, outlines, anti-aliased
  lines and text in physical pixels, every primitive one 32-byte instance,
  all in one draw that keeps their order. Straight alpha in, blended
  premultiplied in linear space.
- **Text** (D39): the Spleen 5×8 font (BSD-2-Clause, `THIRD-PARTY.md`) as
  a 128×64 atlas, ASCII 32–126, integer scales.
- **Colour** (D38): `Color` is `0xAARRGGBB` sRGB with alpha; `LinearRgba`
  for lighting maths; exact conversions by table, no `powf`.
- **`Lines3d` + `LineRenderer`** (D37): world-space lines, boxes and cubes,
  a fixed pixel width at any distance, clipped at the near plane.
- **Shaders as files with hot reload** (D40): `src/shaders/*.wgsl`, built
  in, polled every 250 ms by one background thread (also from a Windows
  `.exe` watching WSL files). A broken edit prints the error and keeps the
  old shader. `cargo test` validates every `.wgsl` in the workspace.
- **`GpuTimer`** (D41): GPU time per pass, read back without waiting, as
  a counter and a "GPU" track in the Perfetto export.
- `Scope::Dev` in `kiln-alloc` for development tools; `Frame::scale_factor`
  in `kiln-platform`.
- **Sandbox:** a spinning wireframe cube (two cubes and the axes) over the
  Phase 4 triangles, with an overlay: frame time, GPU time, allocations by
  scope, draw counts and a frame-time graph.

**Measured (D43):**
- 10,000 rects + 10,000 lines + 5,000 glyphs: **39 µs of GPU** time, kiln's
  CPU side 52–132 µs. Any of them alone: 7–29 µs GPU.
- Sandbox at 144 Hz: GPU 16.5 µs for the scene, 8.4 µs for the overlay;
  kiln 0 allocations per frame.
- A shader edit shows on screen within 250 ms plus one frame (12 ms).
- Edit-to-run 0.37–0.57 s (budgets 2 s and 5 s).

**Open question:** kiln's CPU time to submit varies between runs by up to
2× (about 50 or 110 µs), probably a sleeping core after each GPU wait.
Worth a look when the frame budget gets tight.

---

## Phase 6: `kiln-input` + `kiln-runtime`: the game loop (done)

The engine owns the loop and calls the game; the simulation runs at a
fixed 60 ticks a second at any frame rate; input is the whole keyboard,
the mouse, and actions; a lost GPU, a minimized window or a resize never
crash. Research and evidence: `docs/DECISIONS.md`, D44–D48 (research) and
D49–D50 (the build and its measurements).

**Engine ideas:**
- **Fixed timestep.** The simulation always advances in equal steps
  whatever the frame rate, and drawing blends between the last two steps
  (Glenn Fiedler's "Fix Your Timestep!").
- **The game is a plug-in.** The engine calls the game through a small
  trait; the game never owns the loop. Like a web page's event handlers,
  which the browser calls.
- **Actions, not keys.** Game code asks "is `JUMP` down?"; a table maps
  keys and mouse buttons (later gamepad buttons) to actions.

**Built:**
- **`kiln::run(config, &mut game)`** and the **`Game` trait** (D44):
  `setup_gpu` (again after a lost GPU), `update` (one fixed tick, with
  `UpdateCtx`: tick input, actions, `dt`, the window, `quit`,
  `capture_mouse`), `render` (with `RenderCtx`: GPU, target, `alpha`,
  the frame's real `dt` and input). Called as `dyn Game`.
- **`FixedClock`** (D45): 60 ticks a second by default, counted exactly
  in integers; at most 8 a frame, the rest dropped and counted;
  interpolation `alpha`.
- **`kiln-input`** (D47): 105 keys by physical position, five mouse
  buttons, cursor, wheel and motion; bitsets for down / pressed /
  released; input arrives per frame and is folded into each tick;
  `ActionMap` / `ActionState` with button actions and key-pair axes.
- **`Camera`** in `kiln-render`: position, yaw, pitch, field of view;
  view and projection matrices; `lerp` for interpolation.
- **The failure policy** (D46): resizes merged into one reconfigure per
  frame; a minimized window keeps ticking and skips drawing; a lost GPU is
  noticed at the next frame's start and rebuilt with every renderer; wgpu
  validation errors panic in debug builds and are reported in release.
  Mouse capture for mouse-look (`Locked`, else `Confined`), freed on
  Alt+Tab and taken back by a click.
- **Sandbox:** fly through a 10×10 grid of spinning wireframe cubes with
  WASD and the mouse, drawn between ticks; the overlay shows ticks per
  second; `KILN_LOSE_GPU_AT` destroys the GPU to watch it come back.

**Measured (D50):**
- Exactly the ticks owed at vsync (60 fps), uncapped (5,000 fps) and a
  30 fps cap: 0 gained, 0 lost, 0 dropped. Same distance flown at any
  frame rate.
- Input age p50 1.1 ms at vsync: the frame's own work; the wait is still
  between frames (D25).
- A lost GPU comes back in 194 ms (Vulkan) / 229 ms (DX12): one long
  frame, then normal frames.
- The loop's own cost: 20–70 ns a frame; 32 bindings evaluate in 40 ns.
- kiln 0 allocations per frame; edit-to-run 0.45–0.67 s (budgets 2 s and
  5 s).

- By hand: resizing the window by its corner runs at 80–95 fps (31–40
  before merged resizes); minimized, it keeps ticking; on the 144 Hz
  monitor, 140 fps and still exactly 60 ticks a second.

---

## Phase 7: `kiln-debug`: the overlay

See where the time goes while the game runs, and draw what the code is
thinking. Research and evidence: `docs/DECISIONS.md`, D51–D54.

**Engine ideas:**
- **Percentiles, not averages.** One 40 ms frame in a hundred is a
  visible stutter that an average hides; p99 and "worst" show it.
- **Immediate-mode debug drawing.** Game code says "draw a line here"
  whenever it likes; the engine collects the requests and draws them
  later. Like `console.log`, but in the 3D world.

**Research decided (D51–D54):**
- **One frame encoder a frame, made by the runtime** (D51). The game
  draws into the encoder it is lent; the overlay adds its pass after it;
  the runtime submits once. A second submit measured +11 µs (Vulkan),
  +18 µs (DX12), +50 wgpu allocations. The runtime owns the `GpuTimer`.
- **The overlay** (D52): a 240-frame graph (bars of frame time coloured
  against the display's refresh, lines for CPU and GPU time), p50 / p99 /
  worst rebuilt 4 times a second, a flame chart of the slowest frame of
  each second, counters. A realistic overlay builds in ~11 µs. Floats are
  formatted by hand (5× faster than `write!`). `last_frame_zones` stops
  sorting (90% of its cost).
- **Debug draw** (D53): free functions on per-thread queues (as cheap as
  a `&mut Vec`; a shared lock is 3× slower, 15–35× under contention).
  Shapes from a tick last until the next tick (Bevy's rule, no flicker at
  144 Hz). Compiled out with a feature.
- **F12** (D54): copy the trace under its lock, encode and write it on a
  background thread. Encoding took up to 110 ms and the write up to
  320 ms on Windows: too long for the frame's thread.

**Steps:**
1. The runtime makes the frame's `FrameEncoder` and owns the `GpuTimer`;
   `RenderCtx` lends the encoder; the sandbox draws through it. `Pass`
   counts draw calls and instances.
2. `kiln-trace`: `last_frame_zones` without the sort; the platform
   reports each frame's CPU time without its waits; the history copy for
   background export.
3. `kiln-debug`'s overlay: frame graph, numbers, flame chart (F2
   freezes), counters, a fixed-point number writer.
4. `DebugDraw`: 2D and 3D shapes, text at a world point, the axis gizmo;
   per-thread queues; tick and frame lifetimes; the `kiln-debug` feature.
5. F1 toggles the overlay, F12 exports; the runtime takes these keys
   from the game's input.
6. Turn the `unused_dependencies` lint back on (root `Cargo.toml`).

**Measure it:** the overlay's own zone: well under 0.2 ms CPU.

**Done when:** the overlay shows 0 kiln allocations per frame, and it has
been used to find one real slowdown.

---

## Phase 8: determinism: record, replay, step

Any bug you can record, you can replay exactly, as often as you like, on
any machine.

**Engine idea:** the same starting state, seed and inputs per tick give
exactly the same simulation. So recording the inputs records the whole
game. kiln's maths is bit-identical across platforms (D6, D30), so a replay
recorded on Windows must pass on Linux.

**Research first:** the replay file format and its versioning; which state
hash (speed against collision odds); what to do about game code that reads
the wall clock or iterates in an unstable order.

**Steps:**
1. F5 records `InputState` per tick into a preallocated buffer, saved with
   the seed. F6 replays it.
2. F9 pauses the simulation (rendering continues); F10 steps one tick.
3. A state hash per tick, recorded and compared on replay: the first
   mismatch names the tick that diverged.
4. A test replays a recorded session twice and compares hashes. CI runs it
   on Linux and Windows against the same recorded hashes.
5. As new deterministic functions are needed (`atan2`, `acos`, `exp`, ...)
   add them to `kiln-math` per D30.

**Done when:** a session recorded on one OS replays bit-identically on the
other, and CI proves it on every push.

---

## Phase 9: `kiln-jobs` and the frame arena

Loading, culling and animation all want every core. Building the job
system before them means they are written parallel from the start, not
retrofitted.

**Engine ideas:**
- **A job system** is a fixed pool of worker threads that take small tasks
  from queues. Like a pool of Web Workers, but sharing memory, with the
  borrow checker proving no two jobs write the same data.
- **A frame arena** is a block of memory handed out by bumping a pointer
  and thrown away whole at the end of the frame. Scratch data costs nothing
  to allocate or free, which makes "zero heap allocations per frame"
  practical for flexible game code.

**Research first:**
- Queue design: per-thread work-stealing deques vs one shared queue, at 8
  threads. Spin-then-sleep tuning: a thread wake costs ~27 µs under WSL2
  (D19); measure native Windows.
- A safe API: `scope`-style borrowing so jobs can use data on the stack;
  parallel-for over slices.
- Whether the arena needs `unsafe` (it does, inside `kiln-alloc`, the crate
  where `unsafe` is allowed) and how its API stays safe.
- Deterministic results regardless of which thread runs which job.
- Compare against `rayon` as a baseline, the way D21 compared against ash.

**Steps:**
1. `kiln-jobs`: the pool, `scope`, `parallel_for`, with trace zones per job
   and one Perfetto row per worker.
2. Frame arena in `kiln-alloc`, reset by the runtime each frame, counted
   separately from the heap.
3. The sandbox's fake work moves onto the job system.

**Measure it:** job overhead (ns per job), scaling at 1, 2, 4 and 8
threads, wake latency, arena allocation cost against mimalloc.

**Done when:** a parallel-for over 100,000 items scales near-linearly to 8
cores with 0 heap allocations per frame, and the trace shows why.

---

## Phase 10: 3D meshes: the core scene renderer

**Engine ideas:**
- **Mesh, material, instance.** A mesh is geometry on the GPU. A material
  is a shader plus its settings. An instance is "this mesh, this material,
  this transform". A frame is a list of instances.
- **Handles with generations.** A handle is an index plus a version
  number, so a handle to something since unloaded is detected instead of
  silently pointing at whatever took its place.
- **GPU-driven drawing.** Per-instance data lives in one big GPU buffer;
  draws are grouped by mesh and material and issued as instanced or
  indirect draws (D21's rule).
- **Linear colour.** Lighting maths runs on linear `f32` colour in an HDR
  target, and is converted for the screen once, at the end (D14).

**Research first:**
- Handle layout (index bits against generation bits) and the store behind
  it. A small `kiln-core` crate for handles and interned names, since
  assets, the renderer and the world all need them.
- Vertex layout and compression (for example normals in 4 bytes); 16-bit
  against 32-bit indices.
- Instance data: a 3×4 transform (48 bytes) against a `Mat4` (64).
  `Affine3` and `Mat3` in `kiln-math`.
- CPU frustum culling on the job system against GPU culling in a compute
  shader, at 10,000 and 100,000 instances.
- Sorting: front to back for opaque, by pipeline and material to cut state
  changes. Sort keys as integers.
- Anti-aliasing to start with (MSAA 4× is the simple baseline).
- **Benchmark with `x86-64-v3` as well as `native`** from here on: that is
  the CPU a player has (D2).

**Steps:**
1. Depth buffer (`Depth32Float`, reversed, D5), an HDR colour target, and a
   tonemap pass to the screen.
2. Mesh and material stores behind generational handles.
3. The instance list, culling, sorting and batched submission.
4. One simple lit material: a directional light with a Lambert term and
   ambient, so shapes read as solid.
5. Built-in meshes (cube, sphere, plane) so no asset files are needed yet.
6. Counters: instances submitted, culled, draw calls, triangles.

**Measure it:** 100,000 cubes: CPU time for cull + sort + encode, GPU
time, draw calls. Compare culling on and off while looking away.

**Done when:** you can fly through 100,000 lit cubes at 60 fps with 0 kiln
allocations per frame.

---

## Phase 11: assets: `kiln-bake`, the baked format, loading and hot reload

Decided in D32: source files are converted offline into kiln's own binary
format. The game only ever reads that.

**Engine ideas:**
- **Bake time, load time, frame time.** Anything that can be worked out
  once is done by the baker. Loading is reading bytes into place. Frames
  only use what is loaded.
- **Assets load in the background** on the job system; a handle is valid
  at once and shows a placeholder until its data arrives.
- **Hot reload.** The baker watches the source folder; the running game
  swaps the new data in behind the same handle.

**Research first:**
- The baked format: one file per asset or packs; versioning; whether it
  can be used straight from the read buffer with no copying.
- Baker libraries (each a measured choice, D32): glTF reading, PNG/JPEG
  decoding, texture compression (BC7 on desktop), mesh optimization.
- Asset ids: names interned at bake time to integers. The game never
  hashes a string per frame (D1).
- File reading: blocking reads on job threads against the OS's async APIs.
- Memory budgets and unloading: what generational handles (Phase 10) make
  safe.

**Steps:**
1. `tools/kiln-bake`: glTF meshes and materials, images to compressed,
   mipmapped textures. Its dependencies never reach a game.
2. `kiln-assets`: the runtime loader, the asset store, placeholders,
   background loading, unloading.
3. Textures in the renderer: sampling, mipmaps, a textured material.
4. Watch mode in the baker and hot swap in the runtime, for meshes,
   textures and shaders.
5. Errors with the file and reason, shown in the overlay; a bad asset
   never crashes the game.

**Measure it:** bake time and load time for a large model (Sponza is the
usual test scene); frame-time spikes while loading in the background;
memory against source size.

**Done when:** a glTF scene bakes, loads without a hitch in frame time,
and updates in the running game when its source file is saved.

---

## Phase 12: `kiln-world`: entities and scenes

How game objects are stored decides how every game on kiln is written, so
it is decided once, by measurement, before the first game.

**Research first:**
- **The data model.** Options: an archetype ECS (entities are rows in
  tables of components; what Bevy does), sparse sets, or plain typed arrays
  with handles. Compare iteration speed, add/remove cost, API simplicity
  for someone new to Rust, and compile time (ECS APIs are generic-heavy;
  measure the edit-to-run cost, D28).
- Transform hierarchies (parent and child) with dirty propagation.
- **Sim to render hand-off:** after each tick, copy what the renderer
  needs (transforms, mesh, material) into a flat list. That gives
  interpolation its previous and current state, and later lets rendering
  run on its own thread.
- Scene files and save games: the same serialization, versioned, baked
  like any other asset.
- Deterministic iteration order (Phase 8).

**Steps:**
1. The entity store and queries chosen above.
2. Transforms, hierarchy, and the render hand-off with interpolation.
3. Scene loading from baked files; spawn and despawn at runtime.
4. Save and load of world state; replays extended to start from a save.

**Measure it:** update and extract time at 10,000 and 100,000 entities;
spawn/despawn churn with 0 allocations in steady state.

**Done when:** a scene file loads into entities you can move, save and
reload, and replays still match.

---

## Phase 13: `kiln-physics`: collision and movement

**Research first:** broad phase (uniform grid vs bounding-volume tree) at
1,000 to 100,000 bodies; which shapes first (sphere, box, capsule, static
triangle meshes); ray casts and shape sweeps; a character controller;
whether full rigid-body dynamics is in scope now or later. Everything
deterministic (D30), fixed-step, and parallel on the job system. Compare
against `rapier` as the baseline.

**Steps:** shapes and overlap tests, the broad phase, ray casts and
sweeps, simple dynamics with resolution, a character controller,
debug-draw of every shape and contact.

**Done when:** a character walks around a baked level without tunnelling
through walls, identically in a replay on both operating systems.

---

## Phase 14: `kiln-audio`

**Research first:** the device crate (`cpal` is the standard); a lock-free
queue from the game to the audio callback (the callback must never
allocate or lock); mixing and resampling written here; decoding at bake
time against streaming compressed audio; 3D panning and attenuation.

**Steps:** the mixer on the audio thread, sound assets through the baker,
play / stop / loop / volume commands, positional sound from world
transforms, an audio track in the trace.

**Done when:** dozens of sounds play at once with no clicks or dropouts
while the frame rate swings, and the callback allocates nothing.

---

## Phase 15: the first real game

`games/<name>`, depending only on `kiln`. Small but complete: a menu, a
level, win and lose, sound, a gamepad. What it is, is your call.

**Budgets to hold:**
- 0 kiln allocations per frame after loading
- CPU frame time under 4 ms (p99) on an `x86-64-v3` build
- Deterministic replays pass on Linux and Windows
- Edit-to-run under 2 s for a game-code change (D28)

Engine code you find yourself writing inside the game is a sign of what
belongs in the engine. Move it down a layer when it has been needed twice.

---

## Phase 16: lighting, materials and shadows

**Research first:** physically based materials (the glTF
metallic-roughness model); many lights (clustered forward shading against
deferred); shadow maps (cascades for the sun, an atlas for local lights);
image-based ambient light; anti-aliasing beyond MSAA; a render graph (the
frame described as passes and the textures they share) once there are
enough passes to need one; bloom and the rest of post-processing.

**Done when:** a baked glTF scene looks like it does in a reference
viewer, with shadows, at 60 fps.

---

## Phase 17: `kiln-anim`: skeletal animation

**Research first:** skinning on the GPU; animation sampling and blending
on the job system; compression at bake time; deterministic `slerp`.

**Done when:** an animated glTF character walks, blends between clips and
is driven by the character controller.

---

## Phase 18: UI and real fonts

**Research first:** immediate-mode against retained UI; layout; font
rasterization at bake time into a signed-distance-field atlas (sharp at
any size) against rasterizing at runtime; text shaping and non-Latin
scripts; gamepad and keyboard navigation.

**Done when:** the first game's menus and HUD are built on it.

---

## Beyond (pick by need)

| Feature | Where | Notes |
|---|---|---|
| Gamepads | `kiln-platform`, `kiln-input` | Moved out of Phase 6 (D48): needed by Phase 15 if the first game uses one. Start from D48's findings |
| Hot-reload game code | `kiln-runtime` | The game as a dynamic library, swapped while running. The `dyn Game` boundary (Phase 6) is what makes it possible |
| Networking | `kiln-net` | Deterministic lockstep or rollback rides on Phase 8; client-server replication is a separate design |
| Render thread | `kiln-render` | Uses the Phase 12 hand-off to render while the next tick simulates |
| Particles and effects | `kiln-render` | GPU-simulated |
| Level streaming | `kiln-assets`, `kiln-world` | Load and unload chunks of a large world in the background |
| Editor | `tools/` | Built on the engine and the UI |
| Shader Model 6 features | `kiln-render` | Needs the MSVC target and Microsoft's licence (D23): ask first |
| macOS and the web | all | wgpu and winit already support both; needs test hardware and CI |
| Tracy | `kiln-trace` | Send zones to the Tracy profiler as well (`tracy-client`) |
| CPU reference renderer | its own crate | Golden images for tests on machines without a GPU (D14) |
| Packaging | `tools/` | `x86-64-v3` builds, assets packed, crash reports with a trace attached |
