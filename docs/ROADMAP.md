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
and recovery from a lost GPU; Phase 7 the in-game overlay and debug
drawing; Phase 8 recording, replays checked tick by tick, pause and
step; Phase 9 the job pool and the frame arena; Phase 10 lit 3D meshes,
culled and drawn by the GPU. The phases after it build the assets, the
world and the tools on top.

The engine is built bottom-up, one crate at a time, and each phase ends with
something you can run or test.

**The games it is heading for** (the user's direction; nothing is fixed
yet). In order (2026-12-09):
1. **First: a vertical shoot-'em-up** (Phase 15), in the genre of the
   Strike Gunner (STG) the user grew up with: a ship flying up through
   scrolling levels, picking up weapons and abilities, blasting waves of
   enemies. An original game in the genre. Chosen first because it
   stresses what an engine must get right early (thousands of moving
   objects, a steady frame rate, tight controls) and because it is quick
   to iterate on, a good way to explore game design.
2. **Second: a maze tower defense.** A map generated from a seed, mobs
   walking a path shown on the ground, and the player placing towers to
   lengthen that path ("mazing") but never block it, then killing the
   mobs on the way.
3. **Later: the 3D action RPG** below, the biggest and longest-term game.

What the shoot-'em-up needs:
- **Hundreds to thousands of bullets and enemies:** instanced drawing
  (Phase 10), ticked on the job pool (Phase 9), collision on a uniform
  grid of circles and boxes (Phase 13).
- **Tight controls:** input age under 0.4 ms already (D25); a gamepad.
- **Enemy waves and bullet patterns as data or scripts run on the fixed
  tick:** a whole run replays exactly (Phase 8), which makes "how did
  that hit me?" answerable.
- **Scrolling levels, pickups, weapon upgrades; sound for every shot and
  hit** (Phase 14); a score and a HUD (simple text exists already).

What the tower defense needs beyond the action RPG's list:
- **A path that can be lengthened but never blocked:** a grid **flow
  field** (every cell knows the way to the goal; all mobs share it),
  rebuilt when a tower is placed, which is refused if it would seal off
  the goal or trap a mob (Phase 13b).
- **Generated maps:** navigation and terrain meshes built **at run time**
  from the seed, not baked offline (Phases 10, 13b). The seed makes the
  map the same on every machine, so replays and co-op still work.
- **Picking a grid cell** under the mouse: a ray against the ground
  (Phase 10 or 13).

**The action RPG** (2026-12-08): a **3D action RPG** seen from above. Fights against crowds
of monsters, levelling up, and **effects that decay, slow and drain**
(poison that eats away at a monster's health and its look, slows that
visibly drag it down, life drained across to the player), growing bigger
and showier as the character levels. Each phase's research checks it
keeps this possible. What it means for the engine:

- **Crowds:** hundreds of monsters on screen, each with several effects
  ticking at once, inside the frame budget (Phases 9, 10, 12).
- **Effects as data, ticked at a fixed rate:** "5 poison a second for 4 s,
  stacking" is the fixed tick's natural job (D45), and replays (Phase 8)
  make balance bugs reproducible.
- **Looks that change with the effect:** per-instance values a shader
  reads (how far a monster has decayed, a green tint, a dissolve), not a
  new material per state (Phases 10, 16).
- **Visual effects:** GPU particles, ground decals (pools of poison),
  glow and bloom, beams for drains (Phase 16).
- **Slowed means slowed everywhere:** movement and animation playback
  speed scale per monster (Phases 13b, 17).
- **Monsters that find you:** pathfinding around walls (Phase 13b).
- **Feedback on screen:** floating numbers, health bars over monsters, a
  skill tree (Phase 18).
- **Co-op, maybe:** not decided. Phase 8's determinism would serve
  lockstep networking, which suits crowds (D63).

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
| 7 | `kiln-debug` | The in-game overlay, debug drawing, F12 trace export. **Done** |
| 8 | Determinism | Record, replay, single-step, identical on every OS. **Done** |
| 9 | `kiln-jobs` + frame arena | Every core working; scratch memory that costs nothing. **Done** |
| 10 | 3D meshes | Lit, depth-tested meshes, 100,000 instances culled and drawn by the GPU. **Done** |
| 11 | `kiln-bake` + `kiln-assets` | glTF and textures, baked offline, loaded in the background, hot-reloaded. **Done** |
| 12 | `kiln-world` | Entities, scenes, save and load; rewinding replays. **Done** |
| 13 | `kiln-physics` | Collision, ray casts, a character controller, crowds that part. **Done** |
| 13b | `kiln-nav` | Pathfinding: monsters walk around walls, click to move (after Phase 15: the shoot-'em-up doesn't need it, the tower defense does) |
| 14 | `kiln-audio` | Mixed, positional sound. **Done** |
| 15 | First game | Strike Flight, a small complete vertical shoot-'em-up. **Done** |
| 16 | Lighting, materials, effects | PBR, shadows, post-processing, particles, decals |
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

## Phase 7: `kiln-debug`: the overlay (done)

See where the time goes while the game runs, and draw what the code is
thinking. Research and evidence: `docs/DECISIONS.md`, D51–D54 (research)
and D55–D56 (the build and its measurements).

**Engine ideas:**
- **Percentiles, not averages.** One 40 ms frame in a hundred is a
  visible stutter that an average hides; p99 and "worst" show it.
- **Immediate-mode debug drawing.** Game code says "draw a line here"
  whenever it likes; the engine collects the requests and draws them
  later. Like `console.log`, but in the 3D world.

**Built:**
- **One frame encoder a frame, made by the runtime** (D51, D55). The game
  opens passes with `ctx.pass(clear, name)`; the overlay adds its pass;
  one submit. The runtime owns the `GpuTimer`; GPU times land on the
  frame they measured. Each `Pass` counts its draw calls and instances.
- **The overlay** (`kiln_debug::Overlay`, D52): a 240-frame graph (bars
  coloured against the display's refresh, CPU and GPU lines), p50 / p99 /
  worst for frame, CPU (without waits) and GPU time, rebuilt 4 times a
  second; a flame chart of each second's slowest frame (F2 freezes it);
  allocations by scope, draws, instances, ticks, debug-draw counts, and
  the game's `counter!`s; an axis gizmo. Numbers by a hand-written
  writer, exact and 5× faster than `write!`.
- **Debug draw** (D53, D55): `kiln::debug::line`, `arrow`, `aabb`, `obb`,
  `sphere`, `cross`, `axes`, `text` at a world point, and 2D
  `screen_line` / `screen_rect` / `screen_text`, from any thread. Shapes
  queued in a tick last until the next tick, in `render` for one frame.
  Per-thread queues with fixed room, reserved at startup; overflow is
  dropped and counted. The `debug-draw` feature (on by default) compiles
  them in.
- **F1 / F2 / F12** (`DebugKeys`, changeable): toggle the overlay, freeze
  the flame chart, export the trace. The runtime takes the keys before
  the game sees them. F12 copies the trace and a background thread
  encodes and writes `kiln-YYYYMMDD-HHMMSS.pftrace` (D54).
- **`kiln-trace`:** each frame's waits recorded (CPU time = frame minus
  waits), GPU times, `last_frame_zones` without its sort, snapshots that
  encode on another thread.
- **The `unused_dependencies` lint** is back on.
- **Sandbox:** the overlay on at start (`KILN_OVERLAY=0` hides it); boxes,
  distance labels and an arrow over the nearest cube as you fly past; axes
  at the origin; the worker thread draws its own marker.

**Measured (D56):**
- The overlay's own cost in the window: 1.4 µs to record, 8 µs to draw
  (worst 16 and 32 µs); its GPU pass 7 µs at 1080p. Budget 0.2 ms.
- kiln 0 allocations per frame, F12 export included (Scope::Dev).
- Debug draw: 1.4 ns a line, 1.8 ns a label.
- `last_frame_zones` for a nested frame: 24.4 → 4.95 µs.
- Edit-to-run 0.39–0.60 s (budgets 2 s and 5 s).
- **The slowdown it found:** `render::submit` (~120 µs for ~7 draws) runs
  1.8× slower at vsync than uncapped, and so does all code, a plain sort
  included. The CPU core slows down while it waits for vsync. This closes
  D43's question. Compare CPU costs in uncapped runs.

---

## Phase 8: determinism: record, replay, step (done)

Any bug you can record, you can replay exactly, as often as you like, on
any machine. Research and evidence: `docs/DECISIONS.md`, D57–D63
(research) and D64–D65 (the build and its measurements).

**Engine ideas:**
- **Same start, same inputs, same game.** With a seed and each tick's
  input recorded, the whole game is recorded. kiln's maths is
  bit-identical on every platform (D6, D30), so a replay recorded on
  Windows plays the same on Linux.
- **A state hash per tick** (a fingerprint of the game's state): a
  replay compares its own with the recorded ones, and the first that
  differs names the tick where something went wrong.
- **A flight recorder.** Recording costs nanoseconds, so it always
  runs; when a bug happens, it is already recorded.

**Built:**
- **`kiln-replay`** (D57–D60, D64): `StateHasher` (XXH3-64 through a
  block buffer; `-0.0` and NaN made canonical), tick records (a mask
  byte plus the fields that changed), `Recording` and its file (magic,
  layout version, header with the seed and the action bindings, inputs,
  hashes, checksum).
- **`Game::reset(seed)`** and **`Game::hash_state(&mut StateHasher)`**.
  The runtime records every tick from tick 0. **F5** saves
  `kiln-YYYYMMDD-HHMMSS.replay` on a background thread; **F6** replays in
  the window (again to stop); `KILN_REPLAY=path` plays a file at
  startup; `KILN_SEED=n` sets the seed. At a replay's end the player
  takes over.
- **F9** pauses the ticks (drawing goes on, the picture holds between
  the same two ticks); **F10** runs one tick. A status line shows
  `PAUSED`, `REPLAY tick / total`, `DIVERGED at tick n`.
- **Guards** (D61): clippy bans `Instant::now` and `SystemTime::now`
  (the engine's timing code is marked); the runtime checks every frame
  that no library has made the CPU flush denormals.
- **The cross-OS test:** a scripted flight recorded on Windows is
  checked tick by tick on Linux and Windows in CI.
- **Sandbox:** `reset` and `hash_state`; F5/F6/F9/F10 on its help panel.

**Measured (D65):**
- Recording 4–8 ns a tick, 1–14 bytes; an hour is 2–5 MB with hashes.
- Hashing 64 KB of state: 1.5 µs as slices, 7.2 µs field by field.
- The loop's cost grew by ~45 ns a tick (84–151 ns a frame).
- The flight replays bit-identically on Linux and Windows; a 0.0001 m/s
  change in the sandbox's speed is caught at tick 83.
- kiln 0 allocations per frame; edit-to-run 0.38–0.49 s (budgets 2 s
  and 5 s).

**For co-op later** (D63): lockstep networking needs exactly this; it
suits crowds of monsters (Path of Exile offers it). Rollback is too
costly with crowds.

---

## Phase 9: `kiln-jobs` and the frame arena (done)

Every core works on the frame, and scratch memory costs a nanosecond.
Research and evidence: `docs/DECISIONS.md`, D66–D71 (research) and
D72–D73 (the build and its measurements).

**Engine ideas:**
- **A job system** is a fixed pool of worker threads that take chunks of
  a big piece of work. Like a pool of Web Workers, but sharing memory,
  with the borrow checker proving no two chunks write the same item.
- **A frame arena** is a block of memory handed out by bumping a pointer
  and thrown away whole at the end of the frame. Scratch data costs
  nothing to allocate or free, which makes "zero heap allocations per
  frame" practical for flexible game code.
- **Results by chunk number, chunks fixed by the item count:** the same
  answer on any number of cores, so replays and co-op still agree.

**Built:**
- **`kiln-jobs`** (D66–D69, D71, D72): 7 workers plus the calling thread
  on 8 cores. `ctx.jobs.for_each(&mut monsters, |m| ...)`,
  `for_each_chunk`, `map_into`, `map_chunks_into`, `reduce`, `run`;
  `named(&JOB_NAME)` for the trace. Work is a range cut into chunks
  claimed with one atomic add; a tree wake (one, then two each) and a
  10 µs spin; panics carried to the caller; 0 allocations per job. The
  `unsafe` (7 blocks) is fenced in one file and checked by Miri, in CI.
- **`kiln_alloc::Arena`** (D70, D72): a bump allocator; `ctx.arena` is
  the frame's (reset each frame, 4 MB), `job.arena` a chunk's. Values,
  slices and whole `Vec`s (`ctx.arena.vec()`).
- **The runtime** owns both and lends them in `UpdateCtx` and
  `RenderCtx`; `KILN_WORKERS=n`. Workers are rows `job 0` … `job 6` in
  the trace and the flame chart, with a zone per job; they hand over
  their zones and debug draw when they go idle. Counters: arena use,
  jobs, chunks, workers' spin and sleep time. Denormals are checked on
  the workers too.
- **Sandbox:** a crowd of 100,000 monsters with poison, slow and drain
  ticks on every core and is hashed by chunk; the old fake work moved
  onto the pool. The recorded flight replays bit-identically on Linux
  and Windows and on 1, 2, 4 and 8 threads.

**Measured (D73):**
- 100,000 light items: **7.9× (Linux), 8.4× (Windows) on 8 threads**;
  heavy items 7.9×; 0 allocations per job (D73).
- A job costs ~1 µs plus ~15 ns a chunk; a wake 1.5 µs on Windows
  (16 µs under WSL2), but a sleeping worker takes ~10 µs to start.
- The arena: 0.9 ns a value against the heap's 4.8–6.8.
- The sandbox's tick, with its crowd of 100,000: 1,449 µs on one thread,
  291 µs on eight; kiln 0 allocations per frame; edit-to-run 0.36–0.62 s
  (budgets 2 s and 5 s).

**For later:** asset loading gets its own low-priority thread, not this
pool (D66). Phases 10–13 (culling, instance data, animation, physics)
are written for `ctx.jobs` from the start.

---

## Phase 10: 3D meshes: the core scene renderer (done)

Solid, lit 3D: 100,000 objects in half a millisecond of GPU time.
Research and evidence: `docs/DECISIONS.md`, D74–D80 (research), D81–D85
(the review before the build) and D86–D88 (the build and its
measurements).

**Engine ideas:**
- **Mesh and instance.** A mesh is geometry on the GPU. An instance is
  "this mesh, here, turned this way, this big, this colour". A frame is
  a list of instances. (Materials, a shader plus its settings, come in
  Phase 16; there is one built-in for now.)
- **Handles with generations.** A handle is an index plus a version
  number, so a handle to something since removed is detected instead of
  silently pointing at whatever took its place. Like a database row id
  that is never reused.
- **GPU-driven drawing.** Instances live in one big GPU buffer and are
  sent only when they change. The GPU itself decides which are in view
  (a compute shader) and draws them, all from one draw call. The CPU's
  work per frame doesn't grow with the number of objects.
- **Linear colour.** Lighting maths runs on linear `f32` colour in an
  HDR target, and is converted for the screen once, at the end (D14).

**Built:**
- **`kiln-core`** (new): `Handle<T>` (8 bytes) and `Pool<T>` (D79).
- **`kiln-math`**: `Frustum` (the camera's view as 5 planes).
- **Scene targets** (D78, D82): `Rgba16Float` + reversed `Depth32Float`
  + MSAA 4× (`Config::msaa`, `KILN_MSAA=0`), owned by the runtime. The
  game draws 3D in `ctx.scene_pass(..)`; a tonemap pass (PBR Neutral)
  brings it to the screen, then HUD passes and the overlay. Debug shapes
  and 3D lines are depth-tested: hidden behind meshes.
- **Meshes** (D76, D90): `MeshData` with a 24-byte vertex; built-in
  cube, sphere and plane; a `Meshes` store the game keeps (like
  `Instances`, it survives a lost GPU) with `add` / `replace` / `remove`
  at any time (the tower defense's generated terrain), 16-bit indices
  with a 32-bit pool for big meshes.
- **Instances** (D75, D83, D84): `Instances`, the game's own store of
  48-byte records behind handles: position, rotation, scale, tint and
  four effect values (`Effects { decay, glow, flash }`). One by one, or
  whole runs written from the job pool. It survives a lost GPU.
- **`MeshRenderer`** (D74, D81, D85): `prepare` (send what changed, cull
  on the GPU), then `draw` (one multi-draw-indirect); a per-batch
  fallback for GPUs without `INDIRECT_FIRST_INSTANCE`. One Lambert +
  ambient material. Counters: instances, batches, visible, triangles,
  upload KB.
- **Sandbox:** fly through 100,000 lit cubes; **C** shows the crowd as
  100,000 lit balls, re-sent every frame, tinted by slow, poison and
  drain.

**Measured (D88; RTX 5070 Ti, 1920 × 1080, MSAA 4×):**
- 100,000 cubes all in view: **0.54 ms of GPU**, 52 µs of CPU; from
  inside the field (23,000 in view) 0.21 ms; looking away 0.10 ms. The
  cull is 1.4 µs (Vulkan) or 5.4 µs (DX12).
- Changing all 100,000 every frame adds ~165 µs (4.8 MB sent);
  changing nothing sends nothing.
- DX12 matches Vulkan on the GPU (D74's open question, closed).
- The sandbox's window, uncapped: **2,920 frames a second**, kiln 0
  allocations per frame; edit-to-run 0.38–0.63 s (budgets 2 s and 5 s).
- D80's slow matrix loop under AVX-512 was scatter stores (D86); the
  renderer doesn't run that loop. `native` stays.

**For later:** materials and textures (Phases 11, 16); instances
uploaded per tick and interpolated on the GPU (Phase 12, D75);
transparent sorting (Phase 16, D77); meshoptimizer in the baker
(Phase 11, D76).

---

## Review of 2026-12-09: every finding fixed (done)

`docs/REVIEW-2026-12-09.md` found 27 bugs and 7 speed items after Phase
10; all are fixed and tested (D90–D98). The ones a game notices:
- An action released and pressed again in one tick is now both (the
  shmup's fire button); a key tapped while paused reaches the next tick
  that runs; a key held while the window gets focus back is ignored
  until pressed again (a held Escape no longer quits).
- Meshes live in a `Meshes` store the game keeps: handles survive a lost
  GPU even after removals, and several renderers can draw one
  `Instances` store.
- `sin_cos` is accurate for every angle; `sin_cos_fast` keeps the old
  vectorized speed for loops over wrapped angles (D91).
- A job worker's debug shapes from a tick no longer flicker; GPU passes
  sit in the right place on the trace (start-up clock sync).
- Faster: state hashing of a crowd 2.07 → 0.92 ns a monster (D92), the
  pool's waits under load (D93), no frame copies a growing recording
  (D94), allocation stats 409 → 26 ns (D97).

Checked by hand on Windows: a held key on focus return, and a live
resize.

---

## Phase 11: assets: `kiln-bake`, the baked format, loading and hot reload (done)

Source files (glTF scenes, PNG and JPEG images, any other file) are
baked offline into kiln's own format; the game only reads that, on a
background thread, and swaps in new versions while it runs. Research and
evidence: `docs/DECISIONS.md`, D99–D106 (research) and D107–D108 (the
build and its measurements).

**Engine ideas:**
- **Bake time, load time, frame time.** Anything that can be worked out
  once is done by the baker. Loading is reading bytes into place. Frames
  only use what is loaded.
- **Assets load in the background**; a handle is valid at once and shows
  a placeholder until its data arrives. Like an `<img>` tag: the page
  lays out before the picture arrives.
- **Hot reload.** The baker watches the source folder; the running game
  swaps the new data in behind the same handle.
- **Back-pressure.** The loader may only get a little ahead of the
  frames, like a stream reader that stops reading when the consumer is
  behind.

**Built:**
- **`kiln-core`**: `Name` (a path's XXH3-64, lower-cased, `\` as `/`)
  and `name!("textures/brick.png")`, worked out at compile time (D101).
- **`kiln-format`** (new): the baked file (64-byte header, section
  table, sections at 256-byte offsets, XXH3 checksum), read in place
  with every offset checked: a damaged file is an error, never a crash
  (5,000 random damages tested). Textures, meshes, materials, models,
  data; packs (sorted table of contents, 4 KiB alignment); the journal.
  Shared by the baker and the game (D100).
- **`tools/kiln-bake`** (new; Linux, run in WSL, D104): glTF scenes
  into models, meshes (meshoptimizer order) and materials; images into
  BC7 / BC5 / BC4 with kiln's own mips (linear light, alpha coverage
  kept, normals renormalized); any other file into a data asset. Cache
  keys (a cached rebake writes nothing), name collisions refused,
  atomic writes, stale files pruned, `names.txt` and `errors.txt` for
  people, `--pack` for shipping, **`--watch`** with a journal (D105).
- **`kiln-assets`** (new): `Assets`, the store a game keeps. One loader
  thread reads and checks files (loose folder or pack); `load_model`,
  `load_mesh`, `load_material`, `load_texture`, `load_data` return
  handles at once; `update(frame)` installs arrivals at a frame
  boundary within an upload budget (8 MB a frame, D107); `wait()` for
  data the simulation reads (D106); groups and unloading; placeholders
  (grey while loading; a magenta checker or cube when broken) and a
  `problems()` list; journal polling and reloads behind the same
  handles; textures read again after a lost GPU. It owns the game's
  `Meshes` and `Materials` (the game adds its own meshes there too).
- **`kiln-render`**: `Material` / `Materials` (glTF's model: base
  colour, normal, occlusion and emissive textures, alpha mask, two
  sides) and `Textures`, one bindless array with built-in white, grey
  and error textures and every sampler a material can name (D103).
  `MeshRenderer` draws each mesh with its material: four pipelines
  (opaque, alpha-tested, each two-sided), normal maps without stored
  tangents. GPUs without bindless arrays (OpenGL) draw material colours
  only.
- **`kiln-debug` / `kiln-runtime`**: the overlay's **problems** list,
  bottom left in red, shown even with the panels hidden
  (`ctx.set_problems(assets.problems())`).
- **Sandbox:** `KILN_ASSETS=<baked folder>` shows the demo models
  (`games/sandbox/assets/`: a crate with a normal map, potted plants
  with alpha-tested leaves) where `data/showcase.txt` says. With
  `kiln-bake --watch` running, saving any of those files changes the
  running sandbox.

**Measured (D108; RTX 5070 Ti):**
- Sponza bakes in **1.25 s** on 8 threads (198 assets, 103 MB); a
  rebake with nothing changed takes 4.5 ms. The sandbox's demo: 43 ms.
- Loading Sponza (95 MB of textures) while a 144 Hz game runs: **on
  screen in 100 ms, worst frame 0.51 ms** (GPU included); main-thread
  `update` 0.1 µs when nothing arrives (0 allocations), at most
  0.24 ms. GPU copies cost ~70 µs per MB.
- The first build's loader made every texture at once: 19–33 ms frames.
  Back-pressure (at most twice the budget ahead) and an 8 MB budget
  fixed it (D107).
- Save a source file → the running game has it: **~250 ms** (150 ms of
  it the baker's settle time).
- Materials and textures cost untextured scenes 2–6% of GPU time
  (100,000 cubes 0.54 → 0.57 ms). Edit-to-run 0.40–0.74 s.

**For later:** BC6H for HDR images and KTX2/Basis for other platforms
(when needed); shading with metallic and roughness (Phase 16); skinned
meshes (Phase 17); streaming textures by distance (not needed by the
three games).

---

## Phase 12: `kiln-world`: entities and scenes (done)

How game objects are stored decides how every game on kiln is written, so
it was decided once, by measurement, before the first game. Research and
evidence: `docs/DECISIONS.md`, D109–D113 (research) and D114–D115 (the
build and its measurements).

**Engine ideas:**
- **A store per kind of thing.** A game's world is a plain struct of
  stores (`ships: Store<Ship>`, `bullets: Store<Bullet>`), each a packed
  array with handles, like a database table per type with stable row
  ids. No ECS: it measured slower at almost everything kiln's games do,
  and it costs compile time and ceremony (D109).
- **Things that come and go get their own list.** A poison on a
  monster is an entry in the poison list naming the monster, not a field
  every monster carries (D110).
- **The tick hands the renderer a finished state;** the GPU blends the
  last two ticks for each frame (D112).
- **Two kinds of saved state.** A snapshot is a quick copy of
  everything, read back only by the same running program (to rewind a
  replay). A save game is a file of numbered fields that a later
  version of the game still reads, like a JSON API that only ever adds
  fields (D113).

**Built:**
- **`kiln-world`** (new): `Store<T>` (add, swap-remove, handles that go
  stale, slices for the jobs, `hash_into`, snapshots by `clone_from`),
  `Effects<T, V>` (a list per kind of effect, separate or one per
  target, summed or strongest), `Hierarchy` (parents before children,
  only what moved recomputed), `Spawners` (the game's table of spawn
  functions by kind), `save` (save games: writer, reader, atomic
  `write_file`). `Transform` (position, rotation, scale) is in
  `kiln-math`.
- **`kiln-render`**: instances are written on the tick; `MeshRenderer`
  keeps the previous tick's copy on the GPU and the cull pass blends the
  two by the frame's alpha; `snap` makes a respawned or teleported thing
  jump instead of sliding.
- **Scenes:** `.scene` text files (`tower -30 0 0 effect=poison
  radius=9 model=models/crate.gltf`) and glTF nodes with a `kind`
  custom property (from Blender) bake into scene records
  (`kiln-format`, `kiln-bake`); `assets.load_scene` loads one; the
  game's `Spawners` turn records into things. A kind the game doesn't
  know is listed as a problem.
- **`kiln-runtime`**: every 5 s the game's state is copied into a
  `Snapshot` (the last 24 kept); `Runner::seek(tick)` and **F7** (back
  5 s) replay from the nearest one, checking every tick.
- **Sandbox:** the crowd of 100,000 monsters is a `Store` with poison,
  slow and drain lists; monsters die and are replaced; an arena of
  towers (each poisons, slows or drains the monsters in reach) and
  props comes from `levels/arena.scene`. **G** carries a tower, **R**
  restarts (with the scene as edited), **F3** saves the game, **F4**
  loads it.

**Measured (D115):**
- 100,000 things: spawn 2.3 ns, move 50 µs, extract to instances 88 µs,
  lookup 1 ns, despawn + spawn 12.6 ns with **0 allocations**, snapshot
  and restore 0.1 ms each.
- 1,000 monsters × 10 effects: 9.8 µs a tick (research 7 µs: effects
  name their target by handle, which survives swap-removes; D114).
- The hand-off: blending 100,000 instances on the GPU costs what the
  research measured (+~17 µs a frame); at 144 Hz, 58% of frames send
  nothing.
- The sandbox's tick (100,000 monsters, ~105,000 effects, fake work):
  0.83 ms; its state hash 98 µs; a snapshot 0.1 ms; a save game 2 MB.
  In the window: 137 fps at 144 Hz vsync, 0 kiln allocations a frame.
- Edit-to-run 0.43–0.78 s (budgets 2 s and 5 s).

**For later:** effects in target order if a game needs a million of
them (D114 point 4); a recording restarted at a save game's load;
scene records for timed waves are in the format (`tick=`), waiting for
the shoot-'em-up (Phase 15).

---

## Phase 13: `kiln-physics`: collision and movement (done)

Things touching, rays hitting walls, and a character walking a level
without passing through it. Research and evidence: `docs/DECISIONS.md`,
D116–D121 (research) and D122–D123 (the build and its measurements).

**Engine ideas:**
- **No physics world.** The game's stores (Phase 12) hold its things.
  Each tick the game hands `kiln-physics` positions and sizes and gets
  answers back (these two touch; this ray hits that wall; the
  character ends up here). Nothing is kept between ticks, so nothing
  goes out of sync and replays need nothing new (D116).
- **Moving things go in a grid, the level in a tree.** A grid over the
  ground, rebuilt every tick, is like bucketing rows by a rounded
  coordinate: anything that can touch is in the same or a neighbouring
  bucket. The level's triangles never move, so they are sorted once
  (baked) into a tree of boxes (D116, D117).
- **Sweep, don't step.** The character's capsule is swept along its
  move and stops at the first touch, so no speed can carry it through
  a wall (D119).

**Built:**
- **`kiln-physics`** (new): shapes (sphere, capsule, oriented box,
  triangle) with exact rays and sweeps; `Grid` (bodies are upright
  capsules; every touching pair on one thread or the pool; what touches
  a body, what is in a tower's reach, in a box, along a shot; sweeps;
  `separate`, which pushes a crowd apart); `Level` (a tree of boxes
  over the triangles: rays, line of sight, sweeps, contacts); `Mover`
  (the character: sweep and slide, steps up to 35 cm, slopes up to
  50°, snapping down slopes and stairs, gravity and jumps left to the
  game; blocked by the level and by the grid's bodies); `draw` (debug
  shapes for all of them).
- **Baked levels:** glTF nodes with a `collision` custom property (from
  Blender: `true`, or `"only"` for shapes that aren't drawn) bake into
  `file.gltf#level` (`kiln-format`, `kiln-bake`); `assets.load_level`
  loads one, checked and built on the loader thread; a saved change
  arrives as a new version, applied at a reset.
- **Tests:** every exact test against slow sampling and brute force;
  the grid's answers the same in both layouts and on 1–8 threads; a
  golden hash of crowds and walkers on a generated level, the same on
  Linux and Windows; 0 allocations a tick.
- **Sandbox:** **V** walks the course beside the start (stairs, ramps
  of 20°, 40° and 55°, ledges, a zig-zag of 5 cm walls, a low tunnel,
  pillars) with a third-person camera; **Space** jumps, **Shift** runs.
  The 100,000 monsters push apart every tick and block the character,
  and step out of its way (**C** shows them). The recorded flight now
  ends with a walk, and replays exactly on Linux and Windows.

**Measured (D123):**
- Every touching pair among 10,000 bodies: 0.26 ms (0.16 ms on the job
  pool); 100,000: 3.0 ms (1.15 ms). 5–18% over the research, because
  bodies are capsules now (things on different floors don't touch).
- Rays against a 138,000-triangle level: 270–530 ns; a character's
  sweep under 1 µs.
- The character: 3.2 µs a move walking, 5.5 at a dash, 7.6 at 150 m/s;
  **never through a wall or floor, never ending deep** in 540,000
  moves.
- Crowds: 10,000 monsters pushed apart in 0.28 ms a tick on the pool;
  100,000 in 1.9 ms. The sandbox's tick went 0.89 → 2.3 ms for that.
- Edit-to-run 0.45–0.82 s (budgets 2 s and 5 s).

**For later:** a parallel grid build (0.6 ms of the 100,000-monster
tick is one thread); a leaner grid entry for 2D games if the
shoot-'em-up's bullets show up in its profile (D123); convex hulls,
height fields and a 4-wide tree when a game needs them (D117, D118);
rapier with `enhanced-determinism` if a game ever needs stacking or
ragdolls (D120).

---

## Phase 13b: `kiln-nav`: pathfinding

Added for the target game (2026-12-08); numbered 13b so the phase numbers
DECISIONS cites stay valid. **Built after Phase 15** (2026-12-09): the
first game, a shoot-'em-up, doesn't need pathfinding; the tower defense
after it does.

**Engine ideas:** monsters walk around walls to reach the player, and a
click on the ground moves the player there. A navigation grid or navmesh
is baked from the level; A* finds a path on it; crowds steer so they
don't pile into one spot.

**Research first:** grid against navmesh (bake time, memory, path
quality); A* with precomputed data and no per-query allocation; crowd
avoidance and flow fields for hundreds of monsters chasing one target;
**for the tower defense (the second game): a grid flow field built at
run time on a generated map, rebuilt when a tower is placed, and a fast
"would this block the path or trap a mob?" check before placing**;
per-agent speed so slows affect movement; deterministic results (Phase
8); queries on the job system. Compare against `recast`-style navmeshes
as the baseline.

**Done when:** 500 monsters path to the player around walls in a baked
level, inside the frame budget, identically in a replay.

**Research decided (2026-12-10, D140–D145):**
- **One structure, no navmesh:** a `NavGrid` of walkable spans (per
  ground cell, each height an agent can stand at, linked to the
  neighbouring cells' spans). A flat grid is one span per cell, so the
  tower defense and the 3D game share everything. 3D grids are built at
  run time from the physics `Level` (rays down each column, the agent's
  capsule for room): it agrees with the character's collision, found
  16–18% more ground than Recast and climbed a ramp Recast dropped.
  Over navmesh polygons the fields were 13× cheaper but the paths no
  better, and walking a navmesh proved fragile (D140).
- **Fields:** 8-way Dijkstra, whole-number costs (5 straight, 7
  diagonal, × a cost byte per span), a bucket queue, branch-free, arrows
  written as cells settle, optional distance limit: 50 µs for a 64×64
  maze, 0.2–0.5 ms for 40–45 m round a player in 3D (D141).
- **Following:** aim at the farthest span in sight along the arrows
  (0.5–2.7% longer than the shortest path, never against a wall, 12–30
  ns a monster a tick); A* + line-of-sight pulling for single paths
  (60–100 µs) (D142).
- **Tower placement:** a ring test plus an early-stopping search per
  check (≤70 µs at 128×128); every cell's answer in one Tarjan pass for
  the build overlay (49 µs at 64×64, ~250× faster than a search per
  cell). Required cells (spawns, monsters' cells) are the game's (D143).
- **Crowds:** the field, then kiln-physics' `separate` (ORCA cost 6.5×
  and jammed the doorways), moving along the spans instead of the
  capsule mover: ~0.2 ms a tick for 500 chasers (D144). Whole numbers,
  fixed orders, chunks of fixed size: the same bits on any thread count
  (D145).

---

## Phase 14: `kiln-audio`: sound (done)

Sound effects and music, mixed by kiln, placed in the world, on time
with the ticks. Research and evidence: `docs/DECISIONS.md`, D124–D129
(research) and D130 (the build and its measurements).

**Engine ideas:**
- **The device asks, kiln answers.** Every 10 ms Windows' audio engine
  calls kiln back for the next 480 samples (`cpal`, D124). That callback
  runs on its own high-priority thread and mixes everything right
  there. It never waits for a lock and never allocates, or the sound
  would break up: a `requestAnimationFrame` that must never be late.
- **The game sends commands, never shares state.** "Play this sound
  here", "stop that one" go through lock-free rings (`rtrb`, D125),
  like `postMessage` to a worker. Sound data reaches the audio thread
  once, when loaded, and comes back to be freed: the audio thread never
  frees memory itself.
- **Sounds are baked ready to play** (D126): converted to 48 kHz by
  `kiln-bake`, kept as plain 16-bit samples (effects) or QOA, a simple
  format 5× smaller that decodes as it plays (music, long loops).
  Everything is in memory; nothing streams.
- **On time with the ticks** (D128, D130): a sound fired by tick *k*
  starts at tick *k*'s own time plus a small delay the audio thread
  measures (the longest lag of the last 4 s), at the exact sample. Rapid
  fire stays even at any frame rate instead of landing up to 13–37 ms
  off.
- **In the world** (D129): a listener (the camera) and voices with
  positions, giving distance fall-off and left/right panning.

**Built:**
- **`kiln-audio`** (new): `ctx.audio.play(sound, Play::at(position))`
  returns a `Voice` to stop, move, re-pitch or re-volume; looping; four
  buses (effects, music, UI, game) and a master; a peak limiter; 128
  voices mixed and the least important past that *virtual* (silent,
  still counting time) until there is room; an instance limit per
  sound (the oldest copy stops); a 5 ms fade on every stop. The same
  sound fired twice in a tick plays once, louder. No sound device (WSL,
  CI) means silence, not an error, and a retry each second.
- **Assets:** `.wav`, `.flac`, `.ogg` and `.mp3` sources bake to 48 kHz
  16-bit PCM (10 s or shorter) or QOA (longer); `assets.load_sound`
  gives a handle at once (silent until it arrives); saving a source
  while `kiln-bake --watch` runs swaps the sound in the running game.
- **The runtime:** `ctx.audio` in ticks and in `render` (which plays at
  once); `Game::sounds()` hands the game's store over to be sent to the
  audio thread before the ticks; F9 pauses the game's sounds and leaves
  the music; replays play the same sounds; a rewind or restart stops
  them. `KILN_AUDIO=0` runs without a device.
- **Seeing it:** an "audio" track in F12's trace (each mix as a slice),
  and overlay counters: voices mixed and virtual, the mix's time, the
  start delay, late and dropped commands.
- **Tests:** the mixer against exact expectations (samples, stereo,
  loops, pitch, QOA, panning and distance, fades, limits, virtual voices,
  pause, merging, the limiter, reloads, the rate converter); random
  command storms that must end every voice exactly once; the timing
  rule; 0 allocations on the audio thread and in frames (Linux and
  Windows); the baker's converter (over 80 dB clean); the real device on
  Windows, silent.
- **Sandbox:** **B** fires (held: ten shots a second, each on its tick's
  time), **M** toggles the music (a generated 12 s loop, baked to QOA;
  needs `KILN_ASSETS`), each tower hums where it stands (carry one with
  **G** and hear it move), the walker's jumps and landings sound, and
  monsters dying nearby pop. None of it changes the simulation: the
  recorded flight still replays exactly.

**Measured (D130):**
- Mixing one 10 ms block (`x86-64-v3`): 64 plain voices 23 µs (0.23% of
  the 10 ms); pitched 66 µs; QOA 111 µs; 256 pitched QOA voices 636 µs
  (6.4%). 0 allocations in every case. AVX-512 (`native`) makes QOA ~2×
  slower, as it did matrices (D86).
- On the real device (Windows, 48 kHz): 100 callbacks a second; the start
  delay settles at 18.5 ms at 144 Hz, 24.4 at 60 Hz, 46 when frames
  swing 4–40 ms (the research simulated 16.8 / 25.0 / 45.4); one late
  command or none after each pacing's first second; **0 allocations**.
- The loop costs ~40 ns more per frame. Edit-to-run 0.45–0.86 s (budgets
  2 s and 5 s).

---

## Phase 15: the first real game: Strike Flight (done)

`games/strike-flight`, depending only on `kiln`: a vertical
shoot-'em-up, small but complete. Research and evidence:
`docs/DECISIONS.md`, D131–D138 (research) and D139 (the build and its
measurements). Run it on Windows with `cargo win -p strike-flight
--release`.

**The game, as the user shaped it (2026-12-10):** one level of about
three minutes up a hazy river valley, then a boss. Arrows/WASD move,
Z/Space fire (hold), X bombs (clears enemy bullets), Shift flies
slowly, Esc pauses, Enter starts. Green-and-blue gems step the gun up
(four levels) and a death drops a step. Dart swarms, gunships, ground
turrets, a bomber mid-boss, a boss with three stages. Three lives,
extra lives at 30,000 / 80,000 / 150,000, the best five scores saved.
Title, pause, game-over and mission-complete screens; "watch the last
10 seconds" or the whole run. Keyboard only; classic bullet density;
the play area fills a 16:9 window. Sound effects, no music.

**Engine ideas:**
- **A run is a recording.** The game asks the runtime to start a run
  (reset with a seed, record from tick 0), to pause or resume the ticks
  (its menus), and to play the run back from a tick (D137). The menus
  live in `render`, on the frame's keys, so they never touch the
  simulation and can't break a replay.
- **A shift-lens camera** (D132): straight down from behind the play
  area, its picture shifted (an off-centre projection) so the play
  area's rectangle fills the screen exactly while the planes still show
  their sides. The play area is fixed at 36 × 20.25 m: other window
  shapes see more ground, never more play.
- **Flyers in play-area coordinates, ground in the world** (D133): the
  camera moves over the ground; scroll distance is tick × speed. Ground
  things are placed through the camera's perspective, so a turret is
  hit where it is seen.
- **Waves and bullet patterns are data** (D134): a level file of spawn
  records keyed by scroll distance, and bullet patterns as small op
  lists (`wait`, `fire n spread speed aim`, `turn`, `repeat`/`end`) run
  by an interpreter whose state per emitter is 12 copyable bytes, so
  snapshots and replays need nothing new.
- **Fixed slots** (D139): every kind of thing has a fixed number of
  slots, and a slot is also its instance in the GPU's store, so spawning
  and dying never allocate, and the GPU's blend between ticks (D112)
  never slides one bullet into another's place.

**Built:**
- **The game** (`games/strike-flight`): `sim` (the simulation: the
  player, enemies on five paths, bullets, shots, pickups, explosion
  shards, bombs, score, lives, extends, game over and the clear;
  hashed every tick, snapshotted as one clone), `level` and `pattern`
  (the data files and their parsers, which name the line of any
  mistake), `view` (instances, shadows, the camera, the ground built in
  chunks from the seed), `models` (every shape in code, D131), `synth`
  (an sfxr port, MIT) and `sounds` (five effects tuned by ear), the
  screens and HUD, high scores in a save file
  (`%LOCALAPPDATA%\kiln\strike-flight\scores.save`).
- **Hot data:** with `KILN_ASSETS` pointing at `kiln-bake
  games/strike-flight/assets <folder>` (and `--watch`), saving the level
  or patterns file restarts the run with it; a bad file leaves the old
  one running and says which line is wrong.
- **The engine:** `RenderCtx`/`UpdateCtx` `start_run`,
  `start_run_with_seed`, `set_paused`, `play_run_from`, `skip_replay`,
  and `ctx.replay` (how far a replay is); `Runner::start_run`,
  `Runner::skip_replay`; a pause the game asks for shows no "PAUSED"
  banner. `Mat4::frustum_infinite_reverse_rh` (the off-centre
  projection). `Instances::reserve_snaps`.
- **Tests:** the simulation (determinism, a clone continuing exactly,
  reset, hits by core and hitbox, the gun's levels, extends, random
  controls keeping every rule), the interpreter (loops, rings, fans,
  turns, the op cap, random op lists), the parsers' errors, the models,
  the synth, the camera framing the play area, the high scores; the
  runtime's new requests; a run recorded on Windows replaying
  bit-identically on Linux and Windows on 1–8 threads; `zero_alloc`
  through every screen.

**Measured (D139):**
- A tick ~1 µs (`x86-64-v3`: 0.89 µs mean over the level, 1.00 µs in
  the boss's last stage with 339 bullets); writing the instances ~8 µs;
  a snapshot 0.76 µs; the state hash 0.38 µs.
- The window on Windows (RTX, uncapped, playing a recorded run): 4,039
  frames a second, **CPU p99 0.40 ms** against the 4 ms budget, GPU
  p99 0.22 ms; **0 kiln allocations per frame** through every screen.
- Edit-to-run 0.45–0.90 s (budgets 2 s and 5 s).

---

## Phase 16: lighting, materials, shadows and effects

**Research first:** physically based materials (the glTF
metallic-roughness model); many lights (clustered forward shading against
deferred); shadow maps (cascades for the sun, an atlas for local lights);
image-based ambient light; anti-aliasing beyond MSAA; a render graph (the
frame described as passes and the textures they share) once there are
enough passes to need one; bloom and the rest of post-processing.
**Effects** (moved here from "Beyond" for the target game): GPU-simulated
particles at 100,000+; decals projected onto the ground; dissolve and
decay shaders driven by Phase 10's per-instance values; emissive glow;
beams and trails (drains). **Readability** (the user's play of Strike
Flight, 2026-12-10): its shots, enemy bullets (the pale ring) and
pickups are sometimes hard to see, because everything is lit alike on a
light ground. A game needs ways to make a thing stand out: glow per
instance (emissive plus bloom), maybe rim light or outlines. Strike
Flight's bullets and pickups are this phase's test case.

**Done when:** a baked glTF scene looks like it does in a reference
viewer, with shadows, at 60 fps; and a crowd of monsters can be poisoned,
visibly decaying with particles and a pool on the ground, inside the
frame budget; and Strike Flight's bullets and pickups read clearly at a
glance on its ground.

---

## Phase 17: `kiln-anim`: skeletal animation

**Research first:** skinning on the GPU; animation sampling and blending
on the job system; compression at bake time; deterministic `slerp`;
hundreds of skinned monsters at once; per-instance playback speed (a
slowed monster animates slower) and hit reactions.

**Done when:** an animated glTF character walks, blends between clips and
is driven by the character controller.

---

## Phase 18: UI and real fonts

**Research first:** immediate-mode against retained UI; layout; font
rasterization at bake time into a signed-distance-field atlas (sharp at
any size) against rasterizing at runtime; text shaping and non-Latin
scripts; gamepad and keyboard navigation; text and bars anchored to world
points (floating damage numbers, health bars over monsters, as Phase 7's
debug labels do).

**Done when:** the first game's menus and HUD are built on it.

---

## Beyond (pick by need)

| Feature | Where | Notes |
|---|---|---|
| Gamepads | `kiln-platform`, `kiln-input` | Moved out of Phase 6 (D48): needed by Phase 15 if the first game uses one. Start from D48's findings |
| Hot-reload game code | `kiln-runtime` | The game as a dynamic library, swapped while running. The `dyn Game` boundary (Phase 6) is what makes it possible |
| Networking | `kiln-net` | Deterministic lockstep or rollback rides on Phase 8; client-server replication is a separate design |
| Render thread | `kiln-render` | Uses the Phase 12 hand-off to render while the next tick simulates |
| Particles and effects | `kiln-render` | Moved into Phase 16 for the target game |
| Level streaming | `kiln-assets`, `kiln-world` | Load and unload chunks of a large world in the background |
| Editor | `tools/` | Built on the engine and the UI |
| Shader Model 6 features | `kiln-render` | Needs the MSVC target and Microsoft's licence (D23): ask first |
| macOS and the web | all | wgpu and winit already support both; needs test hardware and CI |
| Tracy | `kiln-trace` | Send zones to the Tracy profiler as well (`tracy-client`) |
| CPU reference renderer | its own crate | Golden images for tests on machines without a GPU (D14) |
| Packaging | `tools/` | `x86-64-v3` builds, assets packed, crash reports with a trace attached |
