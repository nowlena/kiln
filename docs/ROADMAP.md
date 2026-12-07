# Roadmap

The engine is built bottom-up, one crate at a time. Each phase teaches a set
of Rust concepts and engine concepts together, and ends with something you
can run or test.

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

## Phase 1: `kiln-math` (3–5 days)

Your first crate. Pure logic, no window. Everything can be unit tested.

**Rust you'll learn:** structs, `impl` blocks, `#[derive]`, the `Copy` trait,
operator overloading with `std::ops::{Add, Sub, Mul}` (Book ch. 5, ch. 20
"Advanced Traits"), unit tests (ch. 11), `pub` and modules (ch. 7).

**Steps:**
1. Make `crates/math/src/vec2.rs` with
   ```rust
   #[derive(Clone, Copy, Debug, PartialEq, Default)]
   pub struct Vec2 { pub x: f32, pub y: f32 }
   ```
   and declare it in `lib.rs` with `mod vec2; pub use vec2::Vec2;`.
2. Implement `Add`, `Sub`, `Mul<f32>`, plus `length()`, `normalized()`,
   `dot()`. Mark small functions `#[inline]`.
3. `Rect { pos: Vec2, size: Vec2 }` with `overlaps(&self, other: Rect) -> bool`.
   This is the AABB test, the basis of nearly all 2D collision.
4. `Color(pub u32)` with `const fn rgb(r: u8, g: u8, b: u8) -> Color`
   packing `0x00RRGGBB`, plus a few constants (`Color::BLACK`, `WHITE`, ...).
5. `Rng`: a xorshift64 or PCG32 generator (each about 10 lines; look them up),
   seeded explicitly, with `next_u32()`, `next_f32()` (0..1) and `range()`.
   Never seed it from the clock inside the engine: same seed, same game.
6. Write tests for each: `cargo test -p kiln-math`.

**Measure it:** `size_of::<Vec2>()` must be 8 and `size_of::<Rect>()` 16.
Add `const _: () = assert!(std::mem::size_of::<Vec2>() == 8);`.

**Done when:** tests pass, clippy is clean (`cargo clippy -p kiln-math`),
and you know why `Vec2` is `Copy` but a `Vec<Vec2>` isn't.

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

## Phase 5: `kiln-render`, drawing (1–2 weeks)

**Rust you'll learn:** slices and sub-slices (`&mut pixels[a..b]`),
`chunks_exact_mut`, iterators vs index loops, integer casts (`as`), clipping
with `min`/`max`, `const` arrays, `include_bytes!`.

**Engine ideas:** rasterization (turning shapes into pixels), clipping,
blitting, why memory order matters (rows are contiguous, columns are not).

**Steps:**
1. `Framebuffer::new(w, h)` allocates once. `clear(color)` is one
   `self.pixels.fill(color.0)`.
2. `fill_rect(rect, color)`: clip the rectangle to the screen **once**,
   then for each row take `&mut pixels[row_start + x0 .. row_start + x1]`
   and `.fill()` it. No per-pixel `if`.
3. `draw_line` with Bresenham's algorithm (integer-only, no floats).
4. `fill_circle`: per row, compute the half-width once and fill a span.
5. Bitmap font: an 8x8 font where each glyph is a `u64` (8 rows of 8 bits).
   The public-domain `font8x8` set (search "dhepper font8x8") is a good
   source. Copy the basic ASCII table into a `const FONT: [u64; 96]`.
   `draw_text(x, y, &str, color)` tests bits and writes pixels.
6. `blit(sprite, x, y)`: copy a rectangle of pixels with clipping. Treat one
   colour as transparent ("colour key").
7. A zone in every public function.

**Measure it:** draw 10,000 random rects per frame in the sandbox and watch
the zone times. Try an index loop (`for x in x0..x1 { p[i] = c }`) against
`.fill()` and compare. Look at the assembly with `cargo-show-asm`
(see `docs/PERFORMANCE.md`) if you're curious why.

**Done when:** you can draw shapes and text, and know which of your
functions is slowest and why.

---

## Phase 6: `kiln-input` + `kiln-runtime`, the game loop (1–2 weeks)

**Rust you'll learn:** defining your own traits, generics with trait bounds
(`fn run<G: Game>(game: G)`), `#[repr(u8)]` enums, bit operations, borrowing
several things into one context struct (lifetimes, ch. 10.3).

**Engine ideas:** fixed timestep, interpolation, separating simulation from
rendering. Read Glenn Fiedler's "Fix Your Timestep!" (gafferongames.com).

**Steps:**
1. `kiln-input`: the `Key` enum, a `KeySet([u64; 2])` bitset with
   `set`/`clear`/`contains`, and `InputState { down, pressed, released }`.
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
5. Sandbox becomes a game: a rectangle moved by the arrow keys at a speed in
   pixels per second.

**Measure it:** zones `update`, `render`, and the existing platform zones.
Print ticks per second. It must be exactly 60 regardless of frame rate.

**Done when:** the rectangle moves at the same speed whether the window
draws at 30 or 300 FPS.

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
4. `DebugDraw`: a queue of `enum DebugShape { Line(..), Rect(..), Text(..) }`
   in a reused `Vec`, filled during `update`, drawn after `render`, cleared.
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

**Done when:** a recorded session replays identically, and the test proves
it.

---

## Phase 9: the first real game, `games/pong` (1–2 weeks)

`cargo new games/pong`, depend on `kiln`, and build Pong with everything so
far: paddles, ball, AABB collision, score text, seeded serve angles.

**Budgets to hold:**
- 0 allocations per frame after startup
- CPU frame time under 2 ms in release (p99)
- Deterministic replays pass

Engine code you find yourself writing inside the game is a sign of what
belongs in the engine. Move it down a layer when you've needed it twice.

---

## Phase 10 and beyond (pick by interest)

Each is a new crate, or a module inside an existing one.

| Feature | Crate | What you'll learn | External help |
|---|---|---|---|
| Image loading | `kiln-assets` | Binary parsing: write a decoder for the QOI image format (one-page spec at qoiformat.org) | none |
| Audio | `kiln-audio` | Audio callbacks on a separate thread, lock-free queues, mixing samples yourself | `cpal` (sound device only) |
| Entities | `kiln-world` | Data-oriented design: struct-of-arrays, generational-index handles, an ECS | none |
| Frame arena | `kiln-alloc` | A bump allocator reset each frame (more `unsafe`) | none |
| Multithreading | `kiln-jobs` | `std::thread::scope`, splitting the framebuffer into row bands per core | none |
| GPU rendering | `kiln-gpu` | Shaders, buffers, render passes | `wgpu` |
| Hot reload | `kiln-runtime` | Loading the game as a dynamic library, changing code without restarting | none |
| External profiler | `kiln-trace` | Sending zones to the Tracy profiler as well | `tracy-client` |
| SIMD | `kiln-render` | Processing 4–8 pixels per instruction with `std::arch` | none |
