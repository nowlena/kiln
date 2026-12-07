# Writing fast, lean Rust

Rules for this project, in order of importance. Each comes with the reason,
because a rule you understand is one you can tell when to break.

## 0. The golden rules

1. **Measure in release.** `cargo run -p sandbox --release`. Debug builds can
   be 10–50x slower, and their timings point at the wrong problems.
2. **Measure before and after.** Use the overlay or a Perfetto trace. If the
   number didn't move, the "optimization" was only extra complexity.
3. **Simple first.** Straightforward Rust is already fast. Most slowness
   comes from a few habits (allocating per frame, scattered memory, hashing
   in hot loops), not from missing clever tricks.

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
profiler points at it (Phase 10, `kiln-world`).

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

**Integer math for pixels.** Positions in the world can be `f32`; once you
are drawing pixels, convert to integers once and stay in integers.

## 4. Anti-patterns: when you're tempted, do this instead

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

## 5. Tools

| Tool | What for | How |
|---|---|---|
| The overlay (Phase 7) | Per-frame zones, allocs, frame times | F1 in game |
| Perfetto | Timeline of many frames | F12 export, open at ui.perfetto.dev |
| `cargo clippy` | Lints for slow or suspicious code | `cargo clippy --workspace` |
| `samply` | Whole-program sampling profiler | `cargo install samply`, `cargo build --profile profiling`, `samply record target/profiling/sandbox` |
| `perf` | The Linux kernel profiler | May need extra setup under WSL2; try samply first |
| `cargo-show-asm` | See the machine code a function becomes | `cargo install cargo-show-asm`, `cargo asm -p kiln-render --release kiln_render::...` |

The engine's own tracing shows **which zone** is slow. samply then shows
**which line inside it**. Use them in that order.

## 6. Checklist before calling a feature done

- [ ] Ran it in `--release` and looked at its zone time
- [ ] Overlay still shows 0 allocs/frame in steady state
- [ ] Hot structs have size assertions
- [ ] `cargo clippy --workspace` is clean
- [ ] No new `clone()`, `format!`, `collect()` or `Box` in per-frame code
      without a reason
- [ ] Deterministic replay test still passes (from Phase 8 on)
