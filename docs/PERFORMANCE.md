# Writing fast, lean Rust

Rules for this project, in order of importance. Each comes with the reason,
because a rule you understand is one you can tell when to break.

## 0. The golden rules

1. **Measure in release.** `cargo run -p sandbox --release`. Debug builds can
   be 10–50x slower, and their timings point at the wrong problems. (The
   `fast` profile is for running day to day, not for recorded numbers.)
2. **Measure before and after.** Use the overlay or a Perfetto trace. If the
   number didn't move, the "optimization" was only extra complexity.
3. **Simple first.** Straightforward Rust is already fast. Most slowness
   comes from a few habits (allocating per frame, scattered memory, hashing
   in hot loops), not from missing clever tricks.
4. **No hash lookups in per-frame code.** Not for memoizing, not for finding
   assets, not for anything. Speed comes from not needing a lookup at all:
   compute at build or load time, compute once per frame, recompute only on
   change, step from the neighbour's result, or index a `Vec` with a handle
   you already have (§4). `HashMap` is allowed only at startup and load
   time, for example to turn a name into a handle once.

## 1. Rough costs worth knowing

Approximate, modern desktop CPU. These shift by machine, but the ratios hold.

| Operation | Rough cost |
|---|---|
| Add two numbers | < 1 ns |
| Read from L1 cache | ~1 ns |
| Read from main memory (cache miss) | ~80–100 ns |
| Heap allocation + free | ~20–100+ ns, worse under contention |
| `Instant::now()` on Linux | ~20 ns |
| `HashMap` lookup | ~20–50 ns |
| Frame-arena allocation (`ctx.arena`, D70) | ~1 ns |
| A job on the pool, workers awake (`ctx.jobs`, D73) | ~1 µs, plus ~15 ns a chunk |
| Waking a sleeping worker: the call / until it runs | 1.4 µs / ~10 µs on Windows; 16 µs under WSL2 |
| Frame budget at 60 FPS | 16,600,000 ns |

Lesson: **memory access patterns and allocations dominate.** One cache miss
costs about as much as a hundred additions.

## 2. Memory: use less, allocate rarely

**Allocate once, reuse forever.**
```rust
// Slow: allocates a fresh Vec every frame
fn visible(&self) -> Vec<EntityId> { self.all.iter().filter(..).collect() }

// Fast: caller owns a buffer that keeps its capacity between frames
fn visible_into(&self, out: &mut Vec<EntityId>) {
    out.clear();                      // length 0, capacity kept
    out.extend(self.all.iter().filter(..));
}
```

**Reserve when you know the size:** `Vec::with_capacity(n)`. A growing `Vec`
reallocates and copies every time it doubles.

**Borrow instead of cloning or taking ownership.** Take `&[T]` not `Vec<T>`,
and `&str` not `String`, unless the function needs to keep the data.
`.clone()` on a `Vec` or `String` is a full copy plus an allocation.
Clippy's `needless_pass_by_value` lint (on in this workspace) catches many.

**Make small types `Copy`.** `Vec2`, `Color`, `Rect`, ids and handles are a
few bytes. `Copy` passes them in registers with no ownership bookkeeping.

**Use the smallest integer that fits.** An index that never exceeds 65,535
can be `u16` instead of `usize` (8 bytes). Ten thousand entities with four
such fields: 80 KB vs 320 KB, which is the difference between fitting in
cache or not.

**Use `&'static str` for names.** Zone, counter and asset names are string
literals that live forever. They cost nothing to pass, and comparing them is
cheap.

**Watch struct sizes and padding.** Rust reorders fields to reduce padding,
but sizes still add up. Check hot structs with an assertion that fails the
build if they grow:
```rust
const _: () = assert!(std::mem::size_of::<ZoneEvent>() == 12);
```

**Prefer enums to `Box<dyn Trait>` for a closed set of variants.** An enum
is stored inline. A `Box` is a separate heap allocation plus a pointer to
follow.
```rust
enum DebugShape { Line(Vec2, Vec2, Color), Rect(Rect, Color) } // inline, no heap
```

**Scratch that lives one frame goes in the frame arena.** `ctx.arena` is a
bump allocator reset at every frame's start (D70): ~1 ns an allocation
against the heap's 5–7, nothing to free, and a whole `Vec` fits in it
(`ctx.arena.vec()`). Inside a job, use `job.arena`. Only `Copy` values go
in directly (an arena never runs destructors).
```rust
let near = ctx.arena.vec_with_capacity(64);   // gone at the next frame
```

**Formatting allocates.** `format!` and `.to_string()` create a new
`String` every call. In per-frame code, write into a reused buffer:
```rust
use std::fmt::Write;
self.text.clear();
write!(self.text, "{:.2} ms", ms).unwrap(); // no allocation once capacity is reached
```

## 3. Speed: feed the CPU what it likes

**Keep data contiguous and walk it in order.** A `Vec<T>` is one block of
memory. Looping over it front to back lets the CPU prefetch. Following
pointers (a `Vec<Box<T>>`, linked lists, trees of `Rc`) jumps around memory
and misses cache.

**Let the compiler use your whole CPU.** By default Rust builds for a
generic x86-64 CPU from about 2003, which has only 128-bit SIMD and no fused
multiply-add. `.cargo/config.toml` tells it to target this machine instead
(`target-cpu=native`). Then the compiler can **auto-vectorize** plain loops:
it rewrites them to process 8–16 floats per instruction, with no change to
your code and no `unsafe`.

Measured on this machine (Ryzen 7 9800X3D), transforming 10,000 points by a
`Mat4` (ns per point, lower is better):

| Layout | default target | `x86-64-v3` (AVX2) | `native` (AVX-512) |
|---|---|---|---|
| `Vec3` (12 bytes), plain code | 0.82 | 0.51 | 0.23 |
| `Vec3A` (padded to 16 bytes), plain code | 0.81 | 0.58 | 0.24 |
| `Vec3A`, hand-written SSE (`unsafe`) | 0.61 | 0.34 | 0.33 |
| Struct of arrays (`x[]`, `y[]`, `z[]`), plain code | 0.39 | 0.21 | **0.13** |
| `Vec3`, using `f32::mul_add` | **20.4** | 0.41 | 0.22 |

What the table says:
- **The compiler flag beats every layout change.** Same code, 3.5x faster.
- **Padding `Vec3` to 16 bytes buys nothing** in plain code. Some libraries
  (glam's `Vec3A`) do it for hand-written SIMD. Kiln's `Vec3` stays 12 bytes.
- **Hand-written SIMD lost** to plain code under `native`: the compiler's
  auto-vectorized code was better. It also needs `unsafe`.
- **Struct of arrays is fastest under every flag**, about 2x, because the
  compiler can process 8 or 16 points at once instead of one.
- **`f32::mul_add` is a trap without FMA hardware enabled:** it becomes a
  slow library call (25x slower). With `native` it's fine, but plain
  `a * b + c` is nearly as fast, so prefer that.

Keep the absolute numbers in view: 50,000 vertices at 0.23 ns is about
12 µs per frame, under 1% of a 4 ms budget. On the GPU renderer the
per-vertex work moves into shaders anyway; the CPU's per-frame loops are
over *objects* (culling, sorting, filling instance buffers), and the same
table applies to them.

**These numbers are this machine's.** `native` here means AVX-512. A build
given to players uses `x86-64-v3` (the middle column), so from Phase 10 on
benchmarks are recorded for both, and budgets are set against `x86-64-v3`.

**Struct of arrays when a hot loop uses few fields.**
```rust
// Array of structs: a physics loop touching only pos/vel still drags
// name, sprite, health... through the cache.
struct Entity { pos: Vec2, vel: Vec2, name: &'static str, sprite: u16, health: i32 }
let entities: Vec<Entity>;

// Struct of arrays: the physics loop reads exactly the bytes it needs.
struct Entities { pos: Vec<Vec2>, vel: Vec<Vec2>, sprite: Vec<u16>, health: Vec<i32> }
```
Start with array-of-structs: it's simpler. Switch a hot path when the
profiler points at it (`kiln-world`, in the roadmap's "Beyond" list).

**Let iterators and slices remove bounds checks.** `v[i]` checks `i < len`
every time. Iterating, or slicing once, proves the bounds up front:
```rust
for p in &mut pixels[start..end] { *p = color; }  // one check for the whole range
pixels[start..end].fill(color);                      // better: becomes memset
```

**Hoist work out of loops.** Clip a rectangle once, then loop. Compute
`row_start = y * width` once per row, not once per pixel.

**Generics are fast; `dyn` is flexible.** `fn draw<T: Shape>(s: &T)` is
compiled once per type and can be inlined. `fn draw(s: &dyn Shape)` makes an
indirect call every time. Use generics in hot paths and `dyn` where
flexibility matters more than nanoseconds (startup, editor tools).

**`#[inline]` on small functions used across crates.** Without it, a tiny
function like `Vec2::add` in `kiln-math` may not inline into
`kiln-render`. (The `lto = "thin"` release setting also helps.)

**Use indices or handles instead of hash maps in hot code.** Look an asset up
by name once at load time, keep the `u16` handle, and index a `Vec` every
frame.

**Batch what goes to the GPU.** A draw call costs about 0.15 µs of CPU in
wgpu, and one instanced draw of 10,000 objects costs 14 µs in total
(docs/DECISIONS.md D21). Fill one instance buffer and draw once.

**Use every core for work over many items** (`ctx.jobs`, D66–D73):
- Hand the pool a slice, never one job per item: `for_each`,
  `for_each_chunk`, `map_into`. Each chunk costs ~15 ns to claim.
- **Several chunks per thread** (at least 4: 32+ chunks on 8 threads), so
  a thread the OS pauses doesn't hold the rest up. Light work (a few ns an
  item) runs best in chunks of 1,024–4,096; heavy work (100+ ns) in 256.
- **Not worth it below ~20 µs of work**: a job costs ~1 µs with the
  workers awake and up to 16 µs when they have to be woken.
- **Results by chunk number** (`map_chunks_into`, `reduce`), never in the
  order chunks finish, and **a fixed chunk size**: then a float sum is the
  same on every machine (D69). Never derive a chunk size from the thread
  count.

## 4. Caching, precomputing and pure functions

A **pure function** returns the same output for the same inputs and changes
nothing else. It's tempting to conclude that you can memoize everything that
is pure: remember results in a table and skip the work next time, like
`useMemo` or an HTTP cache. In a game engine that is usually a mistake,
for one reason: **a modern CPU computes faster than it remembers.** A lookup
has to build a key, hash it, and read memory. The maths it replaces often
costs less than that.

**Measured on this machine** (Ryzen 7 9800X3D, release build, 4,000,000
calls, 4,096 different inputs, so every lookup hits):

| Case | Approach | ns per call |
|---|---|---|
| Cheap: transform a point by a `Mat4` | recompute every time | **0.65** |
| | memoize in `HashMap` (std hasher) | 7.2 (11x slower) |
| | memoize in `HashMap` (fast hasher) | 2.1 (3x slower) |
| | precomputed `Vec`, indexed by a known id | 0.40 |
| Expensive: ~300 `sin` calls | recompute every time | 3,068 |
| | memoize in `HashMap` (fast hasher) | **1.2** (2,600x faster) |
| Hoisting: `proj * view` per vertex | rebuilt for every vertex | 3.7 |
| | built once per frame, reused | **0.47** (8x faster) |

The first version of this benchmark used a homemade "fast" hasher that mixed
bits badly, and it came out *slower* than the default (27 ns). A cache is
only as fast as its key handling, and float keys (`-0.0` vs `0.0`, `NaN`)
have extra traps.

**When caching pays: all three must be true.**
1. Computing is much more expensive than looking up (hundreds of ns, not 1).
2. The same inputs really do repeat.
3. The cache is small enough to stay in CPU cache. A lookup that misses to
   main memory costs ~80–100 ns, more than most of the maths it would save.

Per-pixel and per-vertex maths almost never meets rule 1. Pathfinding,
loading, or generating a level often does.

**The kinds of caching that do pay in a 3D engine**, cheapest first. Most
of them need no lookup at all, because you already know where the answer is:

| Kind | When it runs | Examples in kiln |
|---|---|---|
| **Compile time** | Never at runtime | `const` tables, `const fn`, and the compiler folding pure code on constants. The 8x8 font is a `const` array |
| **Bake time** | Never at runtime, and not in the game's build either | Mesh optimization, normals, bounds, mipmaps, texture compression, done by `kiln-bake` (D32) |
| **Load time** | Once per asset | Uploading baked data to the GPU; building lookup tables from it |
| **Once per frame (hoisting)** | Once, then reused thousands of times | `proj * view`, frustum planes, the sorted instance list |
| **Only when changed (dirty flags)** | When an object moves | World matrices of objects (Phase 12) |
| **Incremental** | Reuse the neighbour's result | Stepping a value by *adding a constant* instead of recomputing it; updating a spatial grid only for objects that moved |
| **Small lookup tables** | Tiny domain, constant reuse | A 256-entry sRGB-to-linear table indexed by a byte: fits in L1 cache |

**What purity really buys in this engine is not memoization. It is:**
- **Parallelism.** A function that reads shared inputs (`&`) and writes only
  its own output (`&mut` slice) can run on 8 cores at once with no locks, and
  the borrow checker proves it's safe. On this CPU that is up to 8x, far more
  than memoization can ever give (`ctx.jobs`: 7.9–8.5× on 8 threads, D73).
- **Determinism.** Same inputs, same outputs, which is why record and replay
  works (Phase 8).
- **Compiler optimization.** In Rust, a `&mut` can't overlap anything else,
  so the compiler can keep values in registers and use SIMD instructions
  that would otherwise be unsafe.
- **Testability.** A pure function needs no setup to test.

**Take the functional ideas, not the functional data structures.** Returning
a new copy of the state instead of changing it means an allocation each
frame. Persistent trees mean pointer chasing and cache misses. The Rust
version of "functional" for hot code is: **pure logic, caller-owned output
buffers.**
```rust
// Pure in every way that matters: the output depends only on the inputs,
// there is no hidden state, and it is safe to run on many threads.
// But it writes into memory the caller reuses, so it never allocates.
fn transform_into(m: &Mat4, points: &[Vec3], out: &mut Vec<Vec4>) {
    out.clear();
    out.extend(points.iter().map(|&p| *m * Vec4::from_point(p)));
}
```
Iterator chains (`map`, `filter`, `zip`, `sum`) are the functional style Rust
does for free: they compile to the same loop you'd write by hand.

## 5. Anti-patterns: when you're tempted, do this instead

| Tempted to… | Instead |
|---|---|
| `Rc<RefCell<T>>` so two things can share data | One owner; others hold an index or handle |
| `.clone()` to quiet the borrow checker | Restructure the borrow (see `docs/RUST_PRIMER.md`) |
| `Vec<Box<dyn Trait>>` of game objects | An `enum`, or one `Vec` per type |
| `format!` in per-frame code | `write!` into a reused `String` |
| `HashMap<String, _>` looked up per frame | Handle (`u16`/`u32`) into a `Vec` |
| `unsafe` to "make it faster" | Measure first; usually slices or iterators get the same speed safely |
| Collecting into a new `Vec` per frame | `_into(&mut Vec)` with `.clear()` |
| Optimizing code that isn't in a hot zone | Leave it simple |
| `f32::mul_add` for speed | Plain `a * b + c`. `mul_add` is only fast when FMA is enabled (`.cargo/config.toml`) |
| Hand-written SIMD intrinsics | Plain loops over slices with `target-cpu=native`: the compiler vectorizes them, safely |
| Memoizing cheap maths in a `HashMap` | Recompute it; hoist it out of the loop; or step it incrementally |
| Recomputing per-vertex what is fixed per frame or per asset | Compute once at that level and reuse (§4) |

## 6. Tools

| Tool | What for | How |
|---|---|---|
| The overlay | Frame graph, p50/p99/worst (frame, CPU, GPU), the slowest frame's zones, allocs, draws | On at start in the sandbox; F1 toggles, F2 freezes the flame chart |
| Perfetto | Timeline of many frames | F12 in game (writes `kiln-….pftrace`), or `kiln::trace::write_perfetto(path)`; open at ui.perfetto.dev |
| `cargo clippy` | Lints for slow or suspicious code | `cargo clippy --workspace` |
| `samply` | Whole-program sampling profiler | `cargo install samply`, `cargo build --profile profiling`, `samply record target/profiling/sandbox` |
| `perf` | The Linux kernel profiler | May need extra setup under WSL2; try samply first |
| `cargo-show-asm` | See the machine code a function becomes | `cargo install cargo-show-asm`, `cargo asm -p kiln-render --release kiln_render::...` |

The engine's own tracing shows **which zone** is slow. samply then shows
**which line inside it**. Use them in that order.

**Compare CPU costs in uncapped runs** (`KILN_UNCAPPED=1`) or benchmarks,
not at vsync. While a core waits ~15 ms for vsync it clocks down, and the
next frame's code all runs up to 1.8× slower (D56). Vsync numbers are what
a player gets, but they hide small wins and losses in that noise.

## 7. Checklist before calling a feature done

- [ ] Ran it in `--release` and looked at its zone time
- [ ] Overlay still shows 0 allocs/frame in steady state
- [ ] Hot structs have size assertions
- [ ] `cargo clippy --workspace` is clean
- [ ] No new `clone()`, `format!`, `collect()` or `Box` in per-frame code
      without a reason
- [ ] No `HashMap`/`HashSet` in per-frame code (golden rule 4)
- [ ] Deterministic replay test still passes (from Phase 8 on)
