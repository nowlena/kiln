# Architecture

Kiln is split into small crates (Rust's word for a package or library). Each
crate does one job, depends only on crates below it, and can be tested on its
own. A game depends on the single `kiln` crate, which re-exports the rest.

## The crate map

| Layer | Crate | Job | Depends on | Outside crates |
|---|---|---|---|---|
| 0 | `kiln-math` | Vec2/3/4, Mat4, Quat, Aabb, Color, Rng | nothing | none |
| 0 | `kiln-trace` | Frame timing, zones, counters, trace export | nothing | none |
| 0 | `kiln-alloc` | Counts every heap allocation; optional "who allocated?" stacks | nothing | `mimalloc` (default feature), `backtrace` (optional) |
| 1 | `kiln-input` | Key/mouse state, record and replay | nothing | none |
| 1 | `kiln-render` | CPU rasterizer: 2D shapes and text, 3D triangles, depth buffer, camera, clipping | math, trace | none |
| 1 | `kiln-assets` (Phase 11) | Load-time parsing: OBJ models, QOI images, precomputed normals and bounds | math | none |
| 2 | `kiln-platform` | Window, OS events, presenting pixels | input, trace | `winit`, `softbuffer` |
| 2 | `kiln-debug` | Overlay, flame chart, debug draw | math, render, trace | none |
| 3 | `kiln-runtime` | Main loop, fixed timestep, `Game` trait | everything above | none |
| 4 | `kiln` | Re-exports everything | everything | none |
| game | `games/sandbox`, later your first game (Phase 12) | Your games | `kiln` | none |

**The one rule:** a crate may only depend on crates in a lower layer. Cargo
refuses dependency cycles, so this is partly enforced for you. The rest is
discipline:

- `kiln-render` does not know windows exist. It fills a `Vec<u32>` (colour)
  and a `Vec<f32>` (depth).
- `kiln-assets` does not know rendering exists. It turns files into plain
  arrays at load time, so nothing parses or allocates per frame.
- `kiln-platform` does not know how to draw. It copies pixels to the screen.
- `kiln-input` does not know winit exists, so input can be recorded,
  replayed and tested with no window.
- Only `kiln-platform` touches OS or windowing crates.
- The renderer may move to the GPU (decided in Phase 4, docs/DECISIONS.md
  D14). Keep that change inside `kiln-render` and `kiln-platform`: game,
  debug and runtime code submit drawing as **commands** (meshes, lines,
  rects, text), never by writing pixels, so they work with either renderer.

## What happens in one frame

```
platform   OS events ─────────────► InputState (keys down / pressed / released)
runtime    measure frame time, add it to the accumulator
runtime    while accumulator >= 1/60 s:            zone "update"
               game.update(&mut ctx)                 (fixed step, deterministic)
               record input (if recording), clear pressed/released
runtime    game.render(&mut ctx)                   zone "render"
render         frustum-cull objects (bounding spheres)    "render::cull"
render         transform each mesh's vertices once        "render::transform"
render         backface-cull, clip to the frustum         "render::clip"
render         rasterize triangles, depth-test, shade     "render::raster"
debug      draw overlay + debug-draw queue         zone "debug_overlay"
platform   upscale framebuffer → window, present   zone "present"
runtime    push alloc counts as counters; trace.end_frame()
```

Simulation (`update`) and drawing (`render`) are separate. The simulation
runs at a fixed 60 ticks per second whatever the frame rate. That keeps
physics stable and makes replays exact.

## Who owns what

Rust needs every piece of data to have exactly one owner. That rule shapes
engine design more than anything else, so it is decided up front:

| Data | Owner | Others get |
|---|---|---|
| Window and surface | `platform` | nothing |
| Framebuffer and depth buffer | `runtime` | `&mut` during render, `&` (colour only) during present |
| Meshes and textures | an asset store (`Vec`s) | `MeshHandle(u16)` / `TextureHandle(u16)` |
| Camera | the game | `&` passed to the renderer each frame |
| InputState | `runtime` | `&` during update |
| Debug-draw queue | `runtime` | `&mut` during update and render |
| The game's own state | the game (`impl Game`) | nothing |
| Tracer | thread-local global | `zone!()` from anywhere |
| Allocation counts | global allocator | `kiln_alloc::stats()` |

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
- **Names are `&'static str`** (string literals) for zones, counters and
  assets. They cost nothing to pass around.
- **Errors:** startup code that can fail (creating the window, loading a
  file) returns `Result`. Per-frame code does not fail. It uses
  `debug_assert!` for "this should never happen" checks, which are removed
  in release builds.
- **`unsafe` is fenced.** The workspace denies it. The exceptions, each
  reviewed and commented with `// SAFETY:`, are `kiln-alloc` (an allocator
  is unsafe by nature) and one line in `kiln-trace` that reads the CPU's
  cycle counter (docs/DECISIONS.md, D9).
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
| `kiln-math` | almost everything (nearly every crate uses math) |

That is why the bottom layers should be small and settle early, while the
code you change most often (the game) sits at the top. It is the same idea
as a JavaScript monorepo where changing a shared `utils` package rebuilds
everything that imports it.

Outside crates (winit, softbuffer, mimalloc) compile once and are then cached until you
change their version, or until `cargo clean`.

Ways to keep the edit-compile loop fast:
- **`cargo check`** type-checks without building a program. It is much faster
  than `cargo build`. Your editor (rust-analyzer) runs it on every save.
- **Few dependencies.** Most slow Rust builds come from big dependency trees.
  Each outside crate needs a measured reason, recorded in
  `docs/DECISIONS.md`: so far mimalloc (D16) and, behind an off-by-default
  feature, backtrace (D18). Phase 4 decides the windowing and GPU ones.
- **Linking** reruns on every build of the final program. Rust on x86-64
  Linux already uses the fast LLD linker by default.
- **Later idea (Phase 10+):** hot-reload the game crate as a dynamic library,
  so game-code changes apply without restarting.
