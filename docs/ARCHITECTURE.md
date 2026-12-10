# Architecture

Kiln is split into small crates (Rust's word for a package or library). Each
crate does one job, depends only on crates below it, and can be tested on its
own. A game depends on the single `kiln` crate, which re-exports the rest.

## The crate map

| Layer | Crate | Job | Depends on | Outside crates |
|---|---|---|---|---|
| 0 | `kiln-math` | Vec2/3/4, Mat4, Quat, Transform (position, rotation, scale: D111, D114), Aabb, Color (sRGB + alpha), LinearRgba, Rng | nothing | none |
| 0 | `kiln-trace` | Frame timing, zones, counters, trace export | nothing | none |
| 0 | `kiln-alloc` | Counts every heap allocation, by scope (kiln, renderer, platform, dev tools: D34, D42); optional "who allocated?" stacks; `Arena`, the bump allocator for frame and job scratch (D70) | nothing | `mimalloc` v2 (default feature, D26), `backtrace` (optional) |
| 0 | `kiln-core` | `Handle<T>` (index + generation, 8 bytes) and `Pool<T>`, the slot store behind meshes, materials and instances (D79); `Name`, an asset path hashed at compile time (D101) | nothing | `xxhash-rust` (D59) |
| 1 | `kiln-format` | The baked file format, shared by the baker and the game: header, sections, checksum, packs, the journal; textures, meshes (the 24-byte `Vertex`), materials, models, data, scenes, collision levels, sounds and the QOA codec (D100, D113, D117, D126) | core, math | `bytemuck`, `xxhash-rust` |
| 1 | `kiln-input` | Keyboard and mouse state, actions (D47, D49); action maps saved as bytes | math | none |
| 2 | `kiln-replay` | Replays: per-tick input records, the `StateHasher`, the replay file (D57–D60) | math, input, alloc | `xxhash-rust` (D59) |
| 1 | `kiln-render` | GPU renderer: device, surface, frames and passes, 2D canvas and text, 3D lines, the HDR scene targets and tonemap, meshes and GPU-resident instances culled by a compute pass (D74–D88), materials and the bindless texture array (D103, D107), `Camera`, shader hot reload, GPU timing, device-loss detection; offscreen targets for tests (D21, D27, D35, D37–D42, D49). | math, core, format, trace, alloc | `wgpu`, `bytemuck` |
| 1 | `kiln-jobs` | The job pool: worker threads (cores − 1) and the caller; ranges cut into chunks claimed with one atomic add, tree wake, results by chunk number, a scratch arena per thread; `unsafe` fenced in `pool.rs` (D66–D72) | trace, alloc, math | none |
| tool | `tools/kiln-bake` | Offline, Linux (WSL): glTF scenes and images into the baked format, collision levels from glTF `collision` nodes (D117), sounds (WAV, FLAC, Vorbis, MP3 → 48 kHz PCM or QOA, D126, D130), `--watch`, `--pack`. Never linked into a game (D32, D104) | core, math, format, physics (without `debug-draw`) | `gltf`, `zune-jpeg`, `png`, `ctt` (bc7e, Intel's BC5/BC4), `meshopt`, `notify`, `symphonia` |
| 2 | `kiln-audio` | Sound (D124–D130): the device on its own thread (cpal, 48 kHz, silent and retrying without one), the mixer in its callback (copy at speed 1, cubic Hermite when pitched, QOA decoded as it plays, gain ramps, fades, buses, a limiter, virtual voices), commands through lock-free rings, sounds started at their tick's time plus an adaptive delay, a listener and placed voices | core, math, format, trace, alloc | `cpal` (WASAPI, ALSA), `rtrb` |
| 2 | `kiln-platform` | Window, OS events, mouse capture, the paced frame loop, the failure policy (D24, D25, D35, D46, D47) | math, input, render, trace, alloc | `winit` |
| 2 | `kiln-nav` (Phase 13b) | Navigation data baked from levels, pathfinding, crowd steering | math, jobs | none |
| 2 | `kiln-debug` | The overlay (frame graph, percentiles, flame chart, counters), debug draw from any thread, F12 trace export (D51–D55) | math, render, trace, alloc | none |
| 3 | `kiln-world` | A game's things: `Store<T>` per kind (D109), effect lists (D110), `Hierarchy` (D111), `Spawners` for baked scenes and save games with numbered fields (D113, D114) | core, math, format, replay | `bytemuck`, `xxhash-rust` |
| 3 | `kiln-physics` | Collision and movement with no physics world (D116): `Grid` (moving things over the ground, rebuilt each tick: pairs, queries, crowd `separate`), `Level` (a BVH over static triangles: rays, sweeps, contacts), shapes and exact sweeps, the character `Mover` (D116–D122); `draw` (debug shapes) under the `debug-draw` feature | math, jobs, format; debug (optional) | none |
| 3 | `kiln-runtime` | The `Game` trait, the fixed-timestep loop, actions per tick, the frame's encoder and GPU timer, the overlay and its keys; recording every tick, replays, pause and step, snapshots and seeking (D113, D114); the job pool and the frame arena, lent as `ctx.jobs` and `ctx.arena` (D44, D45, D51, D57, D62, D72); sound, lent as `ctx.audio`, each tick's commands stamped with its time (D130) | everything above | none |
| 4 | `kiln-assets` | The asset store: one loader thread reading baked files (loose or packed), handles at once with placeholders, installs at frame boundaries within an upload budget, groups, hot reload from the baker's journal, the problems list (D99–D107); collision levels checked and built on the loader thread (D122); sounds into its `Sounds` store (D130) | core, math, format, render, physics, audio, trace, alloc | none |
| 5 | `kiln` | Re-exports everything | everything | none |
| game | `games/sandbox`, later your first game (Phase 15) | Your games | `kiln` | none |

**The one rule:** a crate may only depend on crates in a lower layer. Cargo
refuses dependency cycles, so this is partly enforced for you. The rest is
discipline:

- `kiln-render` does not know winit exists. It owns all of wgpu and takes a
  window only as a raw window handle, so it also renders headless (D27).
- `kiln-assets` never parses a source format: the offline baker
  (`kiln-bake`) has already turned glTF, PNG and the rest into flat
  arrays, so loading is reading bytes (D32). It sits above `kiln-render`
  because its loader thread makes the GPU textures itself (D102); it
  still touches no wgpu type.
- `kiln-platform` does not know how to draw. It owns the window and the
  frame loop's order, and asks `kiln-render` to acquire and present.
- `kiln-physics` keeps nothing between ticks: the game's stores hand it
  slices each tick (D116). Its drawing goes through `kiln-debug` only
  with the `debug-draw` feature, so the baker builds levels without a
  GPU crate.
- `kiln-jobs` knows nothing above it: the runtime hands it two plain
  function hooks (reserve and flush a worker's debug-draw queue, D71).
- `kiln-input` does not know winit exists, so input can be recorded,
  replayed and tested with no window. `kiln-replay` doesn't know windows
  exist either: it records its own copy of the window state a tick sees.
- Only `kiln-platform` touches OS or windowing crates, and only
  `kiln-audio` the sound device (cpal). The device's callback runs
  kiln's mixer on the OS's audio thread: it never locks, allocates or
  frees (D125); the game talks to it only through rings.
- The renderer is the GPU (docs/DECISIONS.md D21). Game, debug and runtime
  code submit drawing as **commands** (meshes, lines, rects, text) and never
  touch wgpu, so the renderer can change without touching them.

## What happens in one frame

```
platform   (screen buffer already acquired at the end of the last frame, D25)
platform   OS events ─────────────► this frame's InputState; a resize is only noted
platform   GPU lost? drop surface + GPU, open them again, game.setup_gpu()   (D46)
platform   resize noted? reconfigure the surface once                          (D46)
runtime    reset the frame arena; counters: its use, the pool's jobs, chunks and idle time
               (D70, D71); check denormals still work, here and on the workers (D61, D69)
runtime    take the debug keys out of the input (DebugKeys): F1/F2/F12 toggle, freeze,
               export (D52, D54); F5 save the recording, F6 replay, F9 pause (D57, D62)
runtime    audio.begin_frame: the audio thread's reports (voices ended, each mix as a
               zone on the "audio" track), its freed samples dropped, counters;
               the game's Sounds store synced to the audio thread    (D129, D130)
runtime    fold the frame's input into the ticks' input
runtime    clock.advance(frame time) → 0 to 8 ticks (60 a second, exact)      (D45)
               (paused: 0, or 1 on F10; alpha holds still)                     (D62)
runtime    each tick:                              zone "update"
               the tick's input: the player's, or the replay's next            (D57)
               debug::begin_tick (last tick's shapes cleared)                  (D53)
               actions.evaluate(input)               (bindings → bits, D47)
               game.update(&mut ctx)                 (fixed step; may queue debug shapes)
                   ctx.jobs.for_each(..) etc.        every core: chunks claimed by number;
                                                     a zone per job on each "job N" row (D66–D72)
                   ctx.arena                         scratch until the next frame (D70)
                   ctx.audio.play(..)                stamped with the tick's own time: it
                                                     starts at that time + the delay (D130)
               audio.flush (the tick's commands to the audio thread's ring)
               game.hash_state(hasher)               zone "hash_state"        (D59)
               recording.push(input, window, hash); replaying: compare hashes
               clear pressed/released/motion
debug      overlay.record: last frame's times, allocs, draws  zone "debug::record"
runtime    FrameEncoder: one per frame, made by the runtime    (D42, D51)
runtime    game.render(&mut ctx), with alpha       zone "render" (skipped while minimized)
game           fill Canvas / Lines3d / triangles   (plain data)
game           camera = previous.lerp(current, alpha)   (draw between ticks)
game           change Instances (plain memory; whole runs from ctx.jobs)       (D84)
game           assets.update(ctx.encoder())        zone "assets::update"          (D102, D107)
                   install what the loader thread finished: texture copies (at most
                   8 MB a frame), meshes, materials, models, data; reloads swap here
game           ctx.set_problems(assets.problems())  (the overlay's red list, D106)
game           meshes.prepare(ctx.encoder(), ..)   zone "render::meshes::prepare"  (D74, D81)
                   materials sent if changed; the texture array's bind group rebuilt
                   if a texture arrived; upload the changed 256-slot blocks; compute
                   pass "cull": the GPU tests every instance against the camera's 5 planes
game           ctx.scene_pass("scene"): HDR + depth + MSAA 4x                  (D78, D82)
                   meshes.draw: one multi-draw-indirect  zone "render::meshes"
                   other renderers: "render::triangles", "render::lines3d", ...
                   (batched: one instanced draw each; D21, D37; each Pass counts its draws)
               on drop: the debug shapes, depth-tested    zone "debug shapes"  (D53)
game           ctx.pass("hud"): the tonemap first ("render::tonemap"), then 2D on the screen
runtime    the listener follows the camera set_camera got; audio.flush        (D129)
debug      overlay.draw: pass "debug overlay"      zone "debug overlay"
               (the tonemap, if no screen pass ran it); graph, panel, flame chart, gizmo
render     submit uploads + passes at once         zone "render::submit"
render         (GPU timestamps per pass, read back frames later: "GPU" track, D41)
platform   present, then acquire the next buffer   zones "platform::present", "platform::acquire"
                                                   (the vsync wait happens here, between frames;
                                                   "platform::limit" if vsync stops pacing, D35)
platform   push alloc counts as counters; trace.end_frame()   (AllocCounters)
```

Simulation (`update`) and drawing (`render`) are separate. The simulation
runs at a fixed 60 ticks per second whatever the frame rate. That keeps
physics stable and makes replays exact: a tick sees only its input and
window state (both recorded), and `render` never changes simulation
state (D61).

## Who owns what

Rust needs every piece of data to have exactly one owner. That rule shapes
engine design more than anything else, so it is decided up front:

| Data | Owner | Others get |
|---|---|---|
| Window and event loop | `platform` | nothing |
| GPU device, surface, pipelines, GPU buffers | `render` (a `Gpu` value the platform creates at startup) | handles (`MeshHandle`, ...) and a command recorder during render |
| Meshes | the game (a `Meshes` store: plain memory, so handles outlive the GPU; D90). Each `MeshRenderer` keeps the GPU copy (shared buffers), uploading what changed in `prepare` | `MeshHandle`: an index plus a generation, so a stale handle is detected (D79) |
| Instances | the game (an `Instances`: plain memory, so it outlives the GPU; D83) | `InstanceHandle`s; `&mut` to `MeshRenderer::prepare`, which sends what changed |
| Scene targets (HDR colour, depth) | `runtime` (D82) | `ctx.scene_pass(..)` during render |
| Materials | the game's `Assets` store (a `Materials` store inside it, plain memory; D107). Each `MeshRenderer` keeps the GPU copy, sent again when a material or a texture's state changes | `MaterialHandle`; each mesh names its material |
| Textures | the game's `Assets` store (`Textures`, the GPU's bindless array; made again in `setup_gpu` after a lost GPU, every texture re-read from disk, D106) | `TextureHandle`: a stale one draws as "loading" |
| Loaded assets | `Assets`: meshes and materials join the game's stores; models (lists of parts) and data files are kept by handle (D106) | `ModelHandle`, `DataHandle`; by `Name` when asked for |
| Camera | the game | `&` passed to the renderer each frame |
| InputState | `platform` fills one per frame; `runtime` folds it into the ticks' | `&` during update (since the last tick) and render (since the last frame) |
| Debug-draw queues | each thread (thread-local, reserved at startup; D53, D55) | free functions `kiln::debug::line(..)` from anywhere; workers hand theirs over with `flush_thread` (job workers when they go idle, D71); the overlay draws them |
| Job pool | `runtime` (a `Jobs`: 7 workers on 8 cores, D67) | `&Jobs` in `UpdateCtx` and `RenderCtx`; each chunk gets `&mut [T]` of the caller's slice and a `Job` (its number, its thread's scratch arena) |
| Frame arena | `runtime` (an `Arena`, 4 MB, reset each frame; D70) | `&Arena` in both contexts; allocations borrow it, so none outlives the frame |
| Sound device and mixer | `kiln-audio`: the mixer moves into the device's callback (the OS's audio thread) and back when the device closes | nothing shared: commands through rings (D125) |
| Sounds (samples) | the game's `Sounds` store (in `Assets`, or its own); each sound's samples are moved to the audio thread once, and come back through a ring to be freed on the main thread | `Handle<Sound>`; `ctx.audio.play(handle, ..)` returns a `Voice` |
| Frame encoder, GPU timer, overlay | `runtime` | the encoder lent through `RenderCtx` during render (D51) |
| The recording, a replay, the seed | `runtime` (a `Recording` of every tick since the last reset, D57) | `&mut StateHasher` during `hash_state`; the seed during `reset` |
| The game's own state | the game (`impl Game`) | nothing |
| Tracer | thread-local global | `zone!()` from anywhere |
| Allocation counts | global allocator | `kiln_alloc::stats()`, `scoped_stats()`; wgpu and winit calls run inside `kiln_alloc::enter(Scope::...)` (D34) |

Things are handed down as borrows inside small context structs (`UpdateCtx`,
`RenderCtx`) for the length of one call. Nothing keeps a long-lived pointer
to anything else. When a game object needs to refer to another, it stores an
index or handle, not a reference. `docs/RUST_PRIMER.md` explains why.

## Conventions

- **No allocation in per-frame code.** Allocate at startup or level load and
  reuse with `.clear()`. The overlay's allocs/frame counter enforces this.
- **No hashing in per-frame code.** Things are found by index or handle,
  and repeated work is avoided by precomputing, hoisting or incremental
  stepping, never by memoizing into a `HashMap`. See `docs/PERFORMANCE.md` §4.
- **Every public hot function opens a zone:** `zone!("render::fill_rect");`
- **Names are `&'static str`** (string literals) for zones and counters.
  They cost nothing to pass around. Asset names come from files, so the
  baker turns them into integer ids (Phase 11).
- **Errors:** startup code that can fail (creating the window, loading a
  file) returns `Result`. Per-frame game code does not fail: it uses
  `debug_assert!` for "this should never happen" checks, which are removed
  in release builds. The exceptions are things the outside world does
  mid-frame (a lost surface or GPU device, an asset that fails to reload):
  the engine handles those by a written policy (docs/DECISIONS.md D46),
  and never by panicking.
- **`unsafe` is fenced.** The workspace denies it. The exceptions, each
  reviewed and commented with `// SAFETY:`, are `kiln-alloc` (an allocator
  is unsafe by nature), `kiln-jobs`' `src/pool.rs` (chunks of one slice
  handed to several threads; checked under Miri, D68, D72) and one line
  in `kiln-trace` that reads the CPU's cycle counter (D9).
- **Size assertions on hot structs:**
  `const _: () = assert!(size_of::<ZoneEvent>() == 12);` makes the build fail
  if a struct grows by accident.
- **Tests sit beside the code** in a `#[cfg(test)] mod tests` block at the
  bottom of each file.

## Why many crates: build caching

Cargo compiles and caches each crate separately, in `target/`. When you change
a file, Cargo rebuilds:

1. the crate you changed (only the changed parts, with incremental
   compilation), then
2. every crate that depends on it, directly or indirectly, then
3. relinks the final program.

Crates that do not depend on the changed one are not rebuilt. So the layer
table also tells you what a change costs:

| You change… | Cargo rebuilds |
|---|---|
| `games/sandbox` | just the sandbox, then relinks |
| `kiln-debug` | debug, runtime, kiln, sandbox |
| `kiln-replay` | replay, runtime, kiln, sandbox |
| `kiln-math` | almost everything (nearly every crate uses math) |

That is why the bottom layers should be small and settle early, while the
code you change most often (the game) sits at the top. It is the same idea
as a JavaScript monorepo where changing a shared `utils` package rebuilds
everything that imports it.

Outside crates (wgpu, winit, mimalloc) compile once and are then cached until
you change their version, or until `cargo clean`. A clean build with wgpu
takes about 45 s; after that, an edit rebuilds in well under a second
(docs/DECISIONS.md D28).

Ways the edit-compile loop is kept fast (measured in D28):
- **`cargo check`** type-checks without building a program. It is much faster
  than `cargo build`. Your editor (rust-analyzer) runs it on every save.
- **The `fast` profile** (`cargo run -p sandbox --profile fast`) for running
  at full speed day to day. `release` adds a cross-crate optimization pass
  that costs 6–8 s per edit; keep it for benchmarks and shipping.
- **Trimmed debug info** in `dev` builds: a third of the size to link.
- **Few dependencies in the game.** Each outside crate needs a measured
  reason in `docs/DECISIONS.md`. Asset importers live in the offline baker,
  so their compile time never reaches a game (D32).
- **The engine calls the game through `dyn Game`**, and no wgpu or winit
  type appears in what a game sees, so editing a game recompiles only the
  game.
- **Data over code:** shaders and assets reload while the game runs, with
  no Rust build at all.
- **Edit-to-run time is measured every phase**, with a budget: 2 s for a
  game edit, 5 s for an engine edit.
- **Linking** reruns on every build of the final program. Rust on x86-64
  Linux already uses the fast LLD linker by default.
- **Later:** hot-reload the game crate as a dynamic library, so game-code
  changes apply without restarting (ROADMAP "Beyond").
