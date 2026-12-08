# Roadmap

Kiln is a **3D engine with a software renderer**: every pixel is computed on
the CPU, by code you write. That is the from-scratch way to learn 3D. You end
up knowing exactly what a GPU does, because you will have done it yourself.
The trade-off is scene size: expect low-poly, low-resolution scenes (a 480x270
internal resolution, tens of thousands of triangles), which is plenty for real
games. Moving to the GPU later is an option (see "Beyond"). It would replace
`kiln-render` and part of `kiln-platform`, and leave the rest of the engine
alone.

The engine is built bottom-up, one crate at a time, and each phase ends with
something you can run or test.

**How it's built (since Phase 1):** Claude writes the code and you direct:
you decide what to build, try what each phase produces, and steer. **Every
phase starts with research:** current best practice for that phase, and
benchmarks on this machine for any choice that affects speed. Each decision
and its evidence goes into `docs/DECISIONS.md` before the code is written.
The "Rust you'll learn" lines remain as a reading guide if you ever want to
follow along in the code.

Every phase has the same parts:
- **Rust you'll learn:** with chapters of *The Rust Programming Language*
  ("the Book", <https://doc.rust-lang.org/book/>) to read first
- **Engine ideas:** what the phase is for
- **Steps:** the actual work
- **Measure it:** how you'll know it's fast
- **Done when:** the finish line

Times are rough guesses for evenings and weekends. Go slower if you need to:
understanding beats speed here.

When you're stuck, ask Claude to explain a compiler error, review a file, or
walk through a concept. Pasting the whole error message helps the most.

**Overview**

| Phase | What | You get |
|---|---|---|
| 0 | Rust basics | Optional now: Claude writes the code |
| 1 | `kiln-math` | Vectors, matrices, the camera math. **Done** |
| 2 | `kiln-trace` | Zones, frame stats, Perfetto timelines |
| 3 | `kiln-alloc` | Allocation counting |
| 4 | `kiln-platform` | A window with pixels |
| 5 | `kiln-render` part 1 | 2D drawing, text, and a spinning wireframe cube |
| 6 | `kiln-input` + `kiln-runtime` | The game loop and a fly-through camera |
| 7 | `kiln-debug` | The in-game overlay |
| 8 | Determinism | Record, replay, single-step |
| 9 | `kiln-render` part 2 | Solid triangles and a depth buffer |
| 10 | Clipping and culling | Fly through anything without glitches |
| 11 | `kiln-assets` + scenes | Load models, place objects |
| 12 | First game | A small complete 3D game |
| 13 | Lighting | Shading, normals, fog |
| 14 | Textures | Image decoding, perspective-correct UVs |
| 15 | Multithreaded rendering | Every CPU core drawing at once |

Useful references for the 3D phases (all free online):
- **tinyrenderer** (search "ssloy tinyrenderer"): a software renderer in
  about 500 lines, built step by step. Its order is close to this roadmap.
- **Scratchapixel** (scratchapixel.com): the math of projection and
  rasterization, explained from first principles.
- **Fabian Giesen, "Optimizing the basic rasterizer"** and **"The barycentric
  conspiracy"** (on his blog, "The ryg blog"): how fast rasterizers work.

---

## Phase 0: Rust basics (1–2 weeks)

No engine code yet. Get comfortable enough to read and write simple Rust.

**Do:**
1. Read the Book, chapters 1–6 (basics, ownership, structs, enums/match).
2. Do the matching Rustlings exercises (<https://github.com/rust-lang/rustlings>):
   `cargo install rustlings`, then `rustlings init` in a scratch folder, *not*
   in this project.
3. Read chapters 7–10 (modules, collections, errors, generics/traits).
4. Skim `docs/RUST_PRIMER.md`. It's written for this project and maps Rust
   to web-dev concepts you already know.

**Editor setup:** install the **rust-analyzer** extension. In VS Code with
WSL, install it on the WSL side. It shows types inline, catches errors as
you type, and jumps to definitions, including into the standard library.

**Done when:** you can explain the difference between `String` and `&str`,
and between `&T` and `&mut T`, and you know what `?` does.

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
- `cargo clippy`: bans `std`'s `sin`/`cos`/`tan`/`sin_cos` and `HashMap`,
  and requires docs on every public item.

---

## Phase 2: `kiln-trace`, observability before pixels (1–2 weeks)

The heart of "measurement from the start". Build it before there's anything
to draw, and test it on a busy loop in the sandbox.

**Rust you'll learn:** `std::time::Instant`, the `Drop` trait (ch. 15.3),
`thread_local!` with `RefCell` (ch. 15.5), `macro_rules!` (ch. 20 "Macros"), cargo
features, fixed-size ring buffers, writing files (`std::fs::File`,
`std::io::Write`).

**Engine ideas:**
- A **zone** is a named span of time. Zones nest: `frame > update > physics`.
- A **ring buffer** keeps the last N items in a fixed array, overwriting the
  oldest. Memory stays bounded forever.
- **p99 frame time** means "99% of frames were faster than this". It catches
  the stutters averages hide.

**Steps:**
1. **Frame stats.** `FrameStats` holding `[f32; 512]` frame times plus a
   write index. Methods: `push(ms)`, `p50()`, `p99()`, `worst()`. For the
   percentiles, copy into a preallocated scratch array and sort it (no
   allocation).
2. **Name interning.** Zone names are `&'static str`. Keep a small table
   (`Vec<&'static str>`, allocated once) and give each name a `u16` id, so a
   recorded zone stores 2 bytes instead of a 16-byte string reference.
3. **The zone event.** About 12 bytes:
   ```rust
   #[derive(Clone, Copy)]
   struct ZoneEvent { name: u16, depth: u8, _pad: u8, start_ns: u32, end_ns: u32 }
   ```
   Times are nanoseconds since the frame started, so `u32` is enough.
4. **The tracer.** Owns a ring of the last ~240 frames, each with room for a
   fixed number of zones (e.g. 256). Store it in a `thread_local!` so
   `zone!` works from anywhere without passing it around.
5. **The guard.** `ZoneGuard::begin(name)` records the start and nesting
   depth. Its `Drop` impl records the end. Rust runs `Drop` automatically at
   the end of the scope.
6. **The macro.** Define it twice, once per feature setting:
   ```rust
   #[cfg(feature = "enabled")]
   #[macro_export]
   macro_rules! zone {
       ($name:expr) => { let _zone = $crate::ZoneGuard::begin($name); };
   }
   #[cfg(not(feature = "enabled"))]
   #[macro_export]
   macro_rules! zone { ($name:expr) => {}; }
   ```
   Two traps hide in those lines:
   - It must be `let _zone`, **not** `let _`. `let _ = x` drops `x`
     immediately, so the zone would measure nothing.
   - The `#[cfg]` must be on the macro *definitions*. A `#[cfg]` written
     *inside* the macro body would check the features of the crate that
     *calls* it.
7. **Counters.** `counter("allocs", value)` stores a per-frame number next to
   the zones.
8. **Export.** `export_chrome_trace(path)` writes the recorded frames as JSON
   in the Chrome Trace Event format, by hand with `write!`:
   ```json
   {"traceEvents":[
     {"name":"update","ph":"X","ts":1200.5,"dur":310.2,"pid":1,"tid":1}
   ]}
   ```
   `ts` and `dur` are microseconds. `"ph":"X"` means "complete event".
9. **Try it in the sandbox:** loop 300 times, with zones around some fake
   work (summing a big array, sorting), end a frame each loop, export, and
   open the file at <https://ui.perfetto.dev>.

**Measure it:** time 1,000,000 empty zones and divide. Aim for under ~50 ns
per zone in release (`Instant::now()` is roughly 20 ns on Linux). Then build
with the feature off and check the cost drops to zero.

**Done when:** you can see your sandbox's zones as a timeline in Perfetto.

---

## Phase 3: `kiln-alloc`, counting allocations (2–4 days)

**Rust you'll learn:** what the heap is, the `GlobalAlloc` trait, `unsafe`
and what it promises, atomics (`AtomicU64`, `Ordering::Relaxed`), statics.

**Engine idea:** allocating heap memory costs tens to hundreds of
nanoseconds, can take a lock, and fragments memory over time. Games allocate
up front and then reuse. You can't keep that promise without measuring it,
so this crate measures it.

**Steps:**
1. The allocator. This one is written out for you, because `unsafe` is easy
   to get subtly wrong:
   ```rust
   use std::alloc::{GlobalAlloc, Layout, System};
   use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

   static ALLOCS: AtomicU64 = AtomicU64::new(0);
   static BYTES: AtomicU64 = AtomicU64::new(0);

   pub struct CountingAlloc;

   // SAFETY: every call is forwarded unchanged to the system allocator,
   // which upholds GlobalAlloc's contract. We only add counting.
   unsafe impl GlobalAlloc for CountingAlloc {
       unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
           ALLOCS.fetch_add(1, Relaxed);
           BYTES.fetch_add(layout.size() as u64, Relaxed);
           // SAFETY: same layout the caller gave us.
           unsafe { System.alloc(layout) }
       }
       unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
           // SAFETY: ptr came from System.alloc with this layout.
           unsafe { System.dealloc(ptr, layout) }
       }
   }
   ```
   Then extend it yourself: count deallocations, track live bytes and peak
   live bytes, and add a `stats()` function returning a `Copy` struct.
2. Install it in the game binary (not a library):
   ```rust
   #[global_allocator]
   static GLOBAL: kiln::alloc::CountingAlloc = kiln::alloc::CountingAlloc;
   ```
3. Sandbox experiment: print allocations per loop iteration for
   (a) `let v: Vec<i32> = (0..100).collect();` inside the loop, then
   (b) one `Vec::with_capacity(100)` outside the loop with `v.clear()` inside.
   (a) allocates every time, (b) never does. That difference is the single
   most important performance habit in this project.
4. Try `format!("{}", n)` in a loop and watch it allocate. Then write into a
   reused `String` with `use std::fmt::Write; s.clear(); write!(s, "{}", n)`.

**Done when:** you can predict, before running, whether a line of code
allocates.

---

## Phase 4: `kiln-platform`, a window with pixels (1 week)

**Rust you'll learn:** adding outside crates (`cargo add`), reading docs on
docs.rs, implementing a library's trait, `Rc`, `NonZeroU32`, `Result` and
`?` for startup errors, callbacks with generics.

**Engine idea:** the OS owns the window and decides when you get events. You
don't write the main loop; winit runs it and calls you.

**Steps:**
1. `cargo add -p kiln-platform winit softbuffer`. Open both crates'
   documentation on docs.rs **for the version you just installed** and read
   their `examples/` folders on GitHub. winit's API changes between major
   versions, so follow its current docs over any tutorial.
2. Implement winit's application-handler trait: create the window when the
   app starts, then create a softbuffer `Context` and `Surface` for it.
3. On each redraw: resize the surface if needed, get its buffer (a
   `&mut [u32]`), fill it with one colour, and present.
4. Add a `Framebuffer`-sized source buffer at low resolution (480x270), and
   write the **integer nearest-neighbour upscale** into the window buffer:
   - compute `scale = min(win_w / 480, win_h / 270)` and centre the image
   - for each source row, write one scaled destination row (each source
     pixel `.fill()`s `scale` destination pixels), then copy that finished
     row down `scale - 1` times with `copy_within`. Don't recompute it.
5. Translate winit key events into `kiln_input::Key` (just Escape and the
   arrow keys for now). Escape quits.
6. Define a `FrameHandler` trait that the runtime will implement:
   ```rust
   pub trait FrameHandler {
       fn frame(&mut self, input: &kiln_input::InputState, pixels: &mut [u32], width: u32, height: u32);
   }
   ```
7. Zones: `platform::upscale`, `platform::present`.

**WSL2 note:** windows appear through WSLg. If no window shows up, or it has
no title bar, try forcing X11: `WAYLAND_DISPLAY= cargo run -p sandbox`.

**Measure it:** export a trace and compare upscale vs present at 1080p.
Then try the naive upscale (compute every destination pixel independently)
and compare. You should see the row-copy version win clearly.

**Done when:** a window shows a colour you choose, scales cleanly when
resized, and closes with Escape.

---

## Phase 5: `kiln-render` part 1, 2D drawing and a wireframe cube (1–2 weeks)

A 3D engine still needs 2D drawing: the debug overlay, text and HUDs are 2D,
drawn on top of the 3D scene. So the 2D tools come first, and the phase ends
with your first 3D image, drawn with nothing but lines.

**Rust you'll learn:** slices and sub-slices (`&mut pixels[a..b]`),
`chunks_exact_mut`, iterators vs index loops, integer casts (`as`), clipping
with `min`/`max`, `const` arrays.

**Engine ideas:** rasterization (turning shapes into pixels), clipping,
why memory order matters (rows are contiguous, columns are not), and the
**3D pipeline** in its smallest form:
```text
model space ──model──► world ──view──► camera ──proj──► clip space
  ──divide by w──► NDC (-1..1) ──viewport──► pixels
```

**Steps:**
1. `Framebuffer::new(w, h)` allocates once. `clear(color)` is one
   `self.pixels.fill(color.0)`.
2. `fill_rect(x, y, w, h, color)`: clip the rectangle to the screen **once**,
   then for each row take `&mut pixels[row_start + x0 .. row_start + x1]`
   and `.fill()` it. No per-pixel `if`.
3. `draw_line` with Bresenham's algorithm (integer-only, no floats). Clip the
   line to the screen first (Cohen–Sutherland, about 40 lines), so the loop
   never checks bounds.
4. Bitmap font: an 8x8 font where each glyph is a `u64` (8 rows of 8 bits).
   The public-domain `font8x8` set (search "dhepper font8x8") is a good
   source. Copy the basic ASCII table into a `const FONT: [u64; 96]`.
   `draw_text(x, y, &str, color)` tests bits and writes pixels.
5. **The wireframe cube.** In the sandbox: the cube's 8 corners as a
   `const [Vec3; 8]` and its 12 edges as `const [(u8, u8); 12]`. Each frame:
   - build `mvp = proj * view * model` **once** (model rotates a bit each
     frame), then transform the 8 corners into a reused `[Vec4; 8]`
   - divide each by its `w` to get NDC, then map to pixels:
     `px = (x + 1) * 0.5 * width`, `py = (1 - y) * 0.5 * height`
     (Y flips, because screen rows count downward)
   - `draw_line` for each edge. For now, skip any edge with a corner where
     `w <= 0` (behind the camera). Phase 10 handles that properly.

   Note that the corners are transformed once and shared by 3 edges each.
   That is real caching: compute once, use many times. A cube is tiny; for
   a 10,000-vertex model it is the difference between 10,000 transforms
   and 60,000.
6. A zone in every public function.

**Measure it:** draw 10,000 random lines and 1,000 random rects per frame and
watch the zone times. Try an index loop (`for x in x0..x1 { p[i] = c }`)
against `.fill()` and compare. Look at the assembly with `cargo-show-asm`
(see `docs/PERFORMANCE.md`) if you're curious why.

**Done when:** a cube spins on screen with text over it, and you can explain
each arrow in the pipeline diagram above.

---

## Phase 6: `kiln-input` + `kiln-runtime`, the game loop (1–2 weeks)

**Rust you'll learn:** defining your own traits, generics with trait bounds
(`fn run<G: Game>(game: G)`), `#[repr(u8)]` enums, bit operations, borrowing
several things into one context struct (lifetimes, ch. 10.3).

**Engine ideas:** fixed timestep, interpolation, separating simulation from
rendering. Read Glenn Fiedler's "Fix Your Timestep!" (gafferongames.com).
A **fly camera**: a position plus two angles, yaw (turn left/right) and
pitch (look up/down), turned into a view matrix each frame.

**Steps:**
1. `kiln-input`: the `Key` enum, a `KeySet([u64; 2])` bitset with
   `set`/`clear`/`contains`, and `InputState { down, pressed, released,
   mouse_delta }`. Back in `kiln-platform`, add W/A/S/D/Q/E and the
   arrow keys, and fill `mouse_delta` from winit's raw mouse-motion device
   events.
2. `kiln-runtime`: the `Game` trait and context structs, for example
   ```rust
   pub struct UpdateCtx<'a> { pub input: &'a InputState, pub dt: f32, pub tick: u64, pub debug: &'a mut DebugDraw }
   ```
   `'a` says these borrows last as long as the context does. That is the
   one place this project puts references inside a struct.
3. The fixed-timestep loop inside `FrameHandler::frame`:
   ```rust
   const DT: f64 = 1.0 / 60.0;
   self.accumulator += frame_seconds.min(0.25); // cap to avoid a "spiral of death"
   while self.accumulator >= DT {
       self.game.update(&mut ctx);
       self.input.end_tick(); // clear pressed/released
       self.accumulator -= DT;
       self.tick += 1;
   }
   let alpha = self.accumulator / DT; // how far between ticks, for smooth drawing
   ```
4. `kiln::run(config, game)` as the one function a game calls.
5. `Camera { pos: Vec3, yaw: f32, pitch: f32, fov_y: f32, near: f32, far: f32 }`
   in `kiln-render`, with `forward()`, `right()`, `view() -> Mat4` and
   `proj(aspect) -> Mat4`. Clamp pitch just short of ±90°, or `look_at`
   breaks when forward and up point the same way.
6. Sandbox becomes a scene: a 10x10 grid of wireframe cubes. W/S move along
   `forward()`, A/D along `right()`, Q/E down and up, at a speed in units
   per second. Mouse or arrow keys turn. Mouse capture under WSLg can be
   unreliable, so keep the arrow keys working too.

**Measure it:** zones `update`, `render`, and the existing platform zones.
Print ticks per second. It must be exactly 60 regardless of frame rate.

**Done when:** you can fly through the cube grid, at the same speed whether
the window draws at 30 or 300 FPS.

---

## Phase 7: `kiln-debug`, the overlay (1 week)

**Rust you'll learn:** reading data from another crate's API, `std::fmt::Write`
into reused buffers, mapping numbers to pixels.

**Steps:**
1. Frame graph: one 1-pixel-wide bar per recent frame, height proportional
   to milliseconds, green under 8 ms, yellow under 16.6 ms, red over. Text
   for p50 / p99 / worst.
2. Flame chart: the last frame's zones as nested bars (x = time, y = depth)
   with their names.
3. Counter list: allocs/frame, bytes/frame, ticks this frame, zone count.
4. `DebugDraw`: a queue of `enum DebugShape { Line(..), Rect(..), Text(..),
   Line3(Vec3, Vec3, Color), Box3(Aabb, Color) }` in a reused `Vec`, filled
   during `update`, drawn after `render`, cleared. The 3D shapes go through
   the camera like the wireframe cube did. Add an axis gizmo at the origin
   (red X, green Y, blue Z) so you can always tell which way is which.
5. F1 toggles the overlay. F12 exports a Perfetto trace of the last ~4 s.
6. Turn the `unused_dependencies` lint back on (see the root `Cargo.toml`).

**Measure it:** the overlay times itself with zone `debug_overlay`. It
should cost well under 1 ms.

**Done when:** the overlay shows 0 allocs/frame in steady state, and you've
used it to find one real slowdown.

---

## Phase 8: determinism, record, replay, step (1 week)

The biggest debugging tool in game development: any bug you can record, you
can replay exactly, as often as you like.

**Rust you'll learn:** writing binary files, `#[cfg(test)]` integration
tests, hashing by hand.

**Engine idea:** given the same starting state, same seed and same inputs
per tick, a fixed-timestep simulation produces exactly the same result. So
"record the inputs" means "record the whole game".

**Steps:**
1. F5 starts/stops recording `InputState` per tick into a preallocated
   `Vec`. Save it to a file with the RNG seed.
2. F6 restarts the game with that seed and feeds recorded inputs instead of
   real ones.
3. F9 pauses the simulation (rendering continues). F10 steps one tick. The
   overlay can then show any single frame's zones.
4. **Checksum:** after each tick, hash the game state (FNV-1a is about 5
   lines: look it up). Record the hashes. On replay, compare them every
   tick; the first mismatch tells you exactly which tick diverged.
5. Make it a test: `cargo test` runs a recorded replay twice and asserts the
   checksums match. Determinism is now checked automatically.

**Floats and determinism:** the same program on the same machine gives the
same `f32` results every time, so replays work. Across different machines or
compilers, functions like `sin` can differ in the last bit, which can make a
replay drift. That's fine for a debugging tool; just know it. Rendering never
affects the simulation, so only `update` code matters here.

**Done when:** a recorded session replays identically, and the test proves
it.

---

## Phase 9: `kiln-render` part 2, solid triangles and a depth buffer (2–3 weeks)

The core of a 3D renderer. After this phase the cube is solid, and near
faces hide far ones.

**Rust you'll learn:** integer vs float math, fixed-point numbers (integers
that hold fractions), `i32`/`i64` overflow, struct-of-arrays, more slices.

**Engine ideas:**
- **Edge functions.** For a triangle edge from `a` to `b`, the function
  `E(p) = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)` is positive
  on one side of the edge and negative on the other. A pixel is inside the
  triangle when it is on the inside of all three edges. Divided by the
  triangle's area, the three values are also the pixel's **barycentric
  weights**: how much of each corner it is made of. They are used to blend
  depth, colour and texture coordinates.
- **The depth buffer (z-buffer):** one `f32` per pixel holding the depth of
  the nearest thing drawn so far. A new pixel is drawn only if it is nearer.
  It makes draw order irrelevant for correctness.
- **Backface culling:** with consistent winding (corners listed
  counter-clockwise when seen from the front), the sign of a triangle's
  on-screen area says whether it faces the camera. Back faces of a closed
  model are skipped before any pixel work: half the triangles, for free.
- **The fill rule:** when two triangles share an edge, pixels exactly on the
  edge must be drawn by exactly one of them, or you get cracks and
  double-drawn seams. The standard answer is the "top-left rule".

**Steps:**
1. `DepthBuffer`: a `Vec<f32>` the size of the framebuffer, allocated once,
   cleared to `0.0` (infinitely far) each frame. Depth is reversed (Phase 1):
   a pixel passes the test when its depth is **greater** than the stored one.
2. `fill_triangle(v0, v1, v2, color)` with screen-space positions plus depth:
   - compute the bounding box, clipped to the screen **once**
   - for each pixel in the box: evaluate the three edge functions; if all
     are inside, blend depth with the barycentric weights, depth-test,
     write colour and depth
   - cull the triangle up front if its area has the back-facing sign. Which
     sign that is depends on the Y flip in your viewport mapping: find out
     with one test triangle, then pin it with a unit test.
3. **Step the edge functions incrementally.** `E` is linear: moving one pixel
   right always changes it by `-(b.y - a.y)`, and one pixel down by
   `(b.x - a.x)`. So evaluate it once at the box's top-left corner, then just
   **add a constant** per pixel. Depth steps the same way. This is the kind of
   caching that does pay off in a renderer (see `docs/PERFORMANCE.md` §4):
   work is reused from the neighbouring pixel, with no lookup at all.
4. **Fixed-point sub-pixel positions.** Snap vertex positions to 1/16 of a
   pixel as `i32` (multiply by 16, round). Edge functions become exact
   integer math, so the top-left rule works exactly and there are no
   cracks. At 480x270 the products fit easily in `i32`. At much larger sizes,
   switch to `i64`.
5. The top-left rule: for each edge that is not a top or left edge, subtract
   1 from its starting value, so pixels exactly on it count as outside.
   (Giesen's rasterizer posts explain this well.)
6. `draw_mesh(positions: &[Vec3], indices: &[u16], colors: &[Color], mvp)`:
   transform every vertex **once** into a reused `Vec<Vec4>`, then walk the
   index list three at a time and draw each triangle. Shared vertices are
   transformed once, not once per triangle.
7. Counters: `tris_in`, `tris_backface`, `tris_drawn`, `pixels_tested`,
   `pixels_written`. `pixels_written / pixels_on_screen` is your
   **overdraw**: how many times each pixel was painted.

**Measure it:**
- Naive (evaluate `E` fully per pixel) vs incremental. Write the numbers down.
- Fill rate: two triangles covering the whole screen. How many nanoseconds per
  pixel?
- **Correctness test:** draw two triangles sharing an edge into a buffer that
  *counts* writes per pixel instead of storing colour. Every covered pixel
  must be exactly 1. This catches fill-rule bugs automatically, forever.

**Done when:** the cube grid is solid, faces hide each other correctly, the
seam test passes, and backface culling is visible in the counters (about
half of all triangles).

---

## Phase 10: clipping and culling (1–2 weeks)

Fly the camera into a cube from Phase 9 and things go badly wrong: vertices
behind the camera have `w < 0`, dividing by it flips them, and triangles
stretch across the screen. Clipping fixes that. Culling then skips work
that can't be seen.

**Rust you'll learn:** fixed-size arrays as scratch space (no allocation),
returning small arrays, `#[derive(Clone, Copy)]` on bigger structs and when
it stops being worth it.

**Engine ideas:**
- **Clip space** is the space right after the projection matrix and *before*
  dividing by `w`. With kiln's reversed, infinite projection, a point is
  visible when `-w <= x <= w`, `-w <= y <= w` and `z <= w` (in front of the
  near plane). Those five inequalities are the five planes of the **view
  frustum**, a pyramid with its tip cut off. There is no far plane: it is at
  infinity.
- **Clipping** a triangle against a plane cuts it into a polygon of up to 4
  corners. Clipped against all five planes it can grow to 8. The algorithm is
  Sutherland–Hodgman: walk the edges, keep inside points, add a new point
  where an edge crosses the plane. Then split the polygon into triangles
  (a "fan" from the first corner).
- **Frustum culling:** before touching a mesh's triangles, test its
  **bounding sphere** against the five frustum planes. If it's fully outside
  any one plane, skip the whole mesh.

**Steps:**
1. In `draw_mesh`, after transforming to clip space: if all three corners
   are inside all planes, rasterize as before (the common case, keep it fast).
   Otherwise clip.
2. `clip_triangle(tri) -> ([ClipVert; 8], usize)`: Sutherland–Hodgman in clip
   space, using a fixed array and a count, so it never allocates. Start with
   only the near plane (`z <= w`), the one you can't do without. Then add
   the four side planes: they stop huge off-screen triangles overflowing the
   fixed-point maths.
3. Bounding spheres: compute each mesh's centre and radius once, when it is
   created (precomputed, never per frame).
4. Frustum planes: extract them from the `proj * view` matrix once per frame
   (search "Gribb Hartmann plane extraction", a short classic paper).
   Test each object's sphere against them.
5. Counters: `meshes_culled`, `tris_clipped`.

**Measure it:** a scene of 1,000 cubes. Look away from most of them and
compare frame time with frustum culling on and off. The counters should
show most meshes skipped.

**Done when:** you can fly through and inside geometry with no glitches,
and off-screen meshes cost almost nothing.

---

## Phase 11: `kiln-assets` and scenes (1–2 weeks)

Up to now every mesh was typed in by hand. This phase loads models from
files and puts many objects in a scene.

**Rust you'll learn:** a new crate (`cargo new --lib crates/assets`, then
name it `kiln-assets` in its `Cargo.toml`), parsing text with `str::lines`,
`split_whitespace` and `parse`, error enums and `Result` with line numbers,
`std::fs::read_to_string`.

**Engine ideas:**
- **Load time vs frame time.** Allocating and parsing are fine at load time.
  Turn files into compact arrays once, so per-frame code only reads them.
- **Handles:** a `MeshHandle(u16)` indexes a `Vec<Mesh>`. Game objects hold
  handles, not references (see `docs/RUST_PRIMER.md`).
- **Dirty flags:** an object's world matrix only changes when it moves.
  Keep it, and recompute only when its transform was changed.
- **Quaternions:** the standard way to store a rotation in 4 numbers, free
  of the "gimbal lock" that yaw/pitch/roll angles suffer from.

**Steps:**
1. `Quat` already exists (built early, in Phase 1). Add `slerp` here if
   animation needs exact constant-speed blending (`nlerp` is usually enough).
2. `kiln-assets`: an OBJ parser for the lines `v` (position) and `f` (face),
   splitting faces with more than 3 corners into triangles. Ignore other lines
   for now. Return `Result<Mesh, ObjError>` with the line number on errors.
3. `Mesh { positions: Vec<Vec3>, indices: Vec<u16>, bounds: Sphere }`.
   Use `u32` indices only for meshes over 65,535 vertices.
4. A scene in the runtime or a new module: `Object { mesh: MeshHandle,
   pos: Vec3, rot: Quat, scale: f32, world: Mat4, dirty: bool }`. Uniform
   scale only, which keeps lighting maths simple in Phase 13.
5. Each frame: update dirty world matrices, frustum-cull, fill a reused
   draw list, draw.
6. Try sorting the draw list front to back by distance. Near objects fill
   the depth buffer first, so far pixels fail the depth test early. Measure
   `pixels_written` before and after.

**Measure it:** time the load of a large model (the Stanford Bunny, a free
scanned model of about 70,000 triangles, is the classic test). Compare
transform vs raster zone time per frame.

**Done when:** you can load a model file and fly around a scene of many
objects.

---

## Phase 12: the first real game (1–3 weeks)

`cargo new games/<name>`, depend on `kiln`, and build a small complete game
with flat colours: no lighting or textures yet. A good first pick is a
paddle-and-ball game set inside a box or tunnel: the camera looks down the
tunnel from behind your paddle, an AI paddle guards the far end, and the
ball bounces off the walls. It needs collision (sphere against box), a
score, seeded serve angles, and depth cues: draw a ring on the walls where
the ball is, so the player can judge its distance.

**Budgets to hold:**
- 0 allocations per frame after startup
- CPU frame time under 4 ms in release (p99) at 480x270
- Deterministic replays pass

Engine code you find yourself writing inside the game is a sign of what
belongs in the engine. Move it down a layer when you've needed it twice.

---

## Phase 13: lighting (1 week)

**Engine ideas:**
- A **normal** is the direction a surface faces. The **face normal** of a
  triangle is `cross(b - a, c - a).normalized()`.
- **Diffuse (Lambert) light:** brightness = `max(0, dot(normal, to_light))`,
  plus a little ambient so shadows aren't pure black.
- **Flat shading:** one brightness per triangle. **Gouraud shading:** compute
  it at each vertex and blend it across the triangle with the barycentric
  weights. Vertex normals are the average of the normals of the faces around
  the vertex.
- **Fog:** blend towards a fog colour by depth. It hides the far plane and
  adds a lot of atmosphere cheaply.

**Steps:**
1. Compute face normals and vertex normals **at load time** in
   `kiln-assets`. They never change for a rigid mesh: never compute them
   per frame.
2. Rotate normals by the object's rotation only (not its position). Because
   scale is uniform, no extra matrix maths is needed.
3. Flat shading first, then Gouraud. Blend brightness incrementally per pixel,
   like depth.
4. Fog through a **lookup table**: 256 precomputed fog amounts indexed by
   quantized depth. Small (fits in L1 cache), heavily reused: the right
   place for a table.

**Measure it:** frame time flat vs Gouraud vs Gouraud + fog.

**Done when:** your game looks lit, and you know which shading cost what.

---

## Phase 14: textures (1–2 weeks)

**Rust you'll learn:** binary parsing with byte slices, `u8`/`u32` bit
manipulation, `include_bytes!`.

**Engine ideas:**
- **UV coordinates** say which point of an image each vertex maps to.
- **Perspective-correct interpolation:** blending UVs linearly across the
  screen is wrong for a triangle that goes into the distance (textures
  visibly bend and swim, the look of some early 3D consoles). Values divided
  by `w` *do* blend linearly on screen. So blend `u/w`, `v/w` and `1/w`, and
  divide them back per pixel.
- **Power-of-two textures** (64, 128, 256 pixels) let you wrap coordinates
  with a bit mask (`u & (size - 1)`) instead of a modulo.

**Steps:**
1. In `kiln-assets`, write a decoder for the QOI image format (its spec is
   one page, at qoiformat.org). Convert images to `Color` arrays at load.
2. Read `vt` lines and the `v/vt` face syntax in the OBJ parser.
3. Affine (plain linear) UV blending first, with a checkerboard texture on a
   floor plane. See the bending. Then do it perspective-correct and see it
   fixed.
4. Nearest-neighbour sampling (pick the closest texel). It suits the low
   resolution, and it is fast.

**Measure it:** the per-pixel divide is the new cost. Try computing the exact
value only every 8 or 16 pixels and blending linearly in between, and
compare speed and look.

**Done when:** textured models look right from any angle.

---

## Phase 15: multithreaded rendering (1–2 weeks)

This CPU has 8 cores, and so far the renderer uses one.

**Rust you'll learn:** `std::thread::scope`, `Send` and `Sync`,
`chunks_mut` to split one buffer into pieces that each thread owns, and why
the borrow checker can prove there are no data races.

**Engine idea:** split the screen into horizontal **bands**. Each thread
draws every triangle, clipped to its own band, into its own slice of the
framebuffer and depth buffer. All threads read the same triangle list (`&`)
and write disjoint pixels (`&mut`), so no locks are needed. This is where
writing pure, side-effect-free functions pays off most (see
`docs/PERFORMANCE.md` §4).

**Steps:**
1. Do the vertex transform and clipping once on the main thread, into a
   reused screen-space triangle list.
2. `std::thread::scope` with one thread per band, each given
   `framebuffer.chunks_mut(band_rows * width)` and the matching depth chunk.
3. Skip triangles whose bounding box misses the band (cheap test, big win).
4. Tracing is thread-local, so each thread records its own zones. Export
   them with a different `tid` per thread so Perfetto shows one lane per
   core.
5. Later improvement: keep a pool of threads alive between frames instead of
   spawning them every frame. Measure the spawning cost first to see if it
   matters.

**Measure it:** frame time with 1, 2, 4 and 8 bands. Expect good, but not
perfect, scaling. Perfetto will show you where threads wait for each other.

**Done when:** rasterization runs on all cores, and the Perfetto trace shows
why the speedup is what it is.

---

## Beyond (pick by interest)

Each is a new crate, or a module inside an existing one.

| Feature | Crate | What you'll learn | External help |
|---|---|---|---|
| Collision and physics | `kiln-physics` | Ray casts, sphere sweeps, a spatial grid to avoid testing everything against everything | none |
| SIMD rasterizer | `kiln-render` | Test 8–16 pixels per instruction. First write the pixel loop so the compiler auto-vectorizes it (safe). Only if that's measured short, use `std::arch` intrinsics: they need one `unsafe` entry point, fenced in one module with `// SAFETY:` comments (`std::simd` is still nightly-only as of Rust 1.100) | none |
| Shadows | `kiln-render` | Render depth from the light, then test against it (shadow maps) | none |
| Mipmaps and bilinear filtering | `kiln-render` | Smaller, pre-blurred copies of textures to stop distant shimmer | none |
| Skeletal animation | `kiln-anim` | Bones, skinning, blending between animations | none |
| Audio | `kiln-audio` | Audio callbacks on a separate thread, lock-free queues, mixing samples yourself | `cpal` (sound device only) |
| Entities | `kiln-world` | Data-oriented design: struct-of-arrays, generational-index handles, an ECS | none |
| Frame arena | `kiln-alloc` | A bump allocator reset each frame (more `unsafe`) | none |
| Hot reload | `kiln-runtime` | Loading the game as a dynamic library, changing code without restarting | none |
| External profiler | `kiln-trace` | Sending zones to the Tracy profiler as well | `tracy-client` |
| GPU rendering | `kiln-gpu` | Shaders, buffers, render passes: the same pipeline, done by hardware | `wgpu` |
