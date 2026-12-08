# Decisions

Every choice that affects speed, correctness or the public API, with the
evidence behind it. Newest at the bottom. Each phase adds its research here
*before* its code is written.

Measurements are from the development machine unless noted: AMD Ryzen 7
9800X3D (8 cores, AVX-512, 96 MB L3), WSL2, Rust 1.100, release builds.
Absolute numbers will differ on other machines; the comparisons are what
count.

---

## D1. No hash lookups in per-frame code

*2026-12-07, before Phase 1.*

**Question:** pure functions return the same output for the same input. Can
we memoize them (cache results in a hash map) to go faster?

**Evidence** (4M calls, 4,096 distinct inputs, every lookup a hit):

| Case | Approach | ns/call |
|---|---|---|
| Transform a point by a `Mat4` | recompute | **0.65** |
| | `HashMap` (std hasher) | 7.2 |
| | `HashMap` (fast hasher) | 2.1 |
| | precomputed `Vec` indexed by known id | 0.40 |
| ~300 `sin` calls | recompute | 3,068 |
| | `HashMap` (fast hasher) | **1.2** |
| `proj * view` per vertex | rebuilt every time | 3.7 |
| | built once per frame | **0.47** |

**Decision:** caching only pays when the work is expensive, inputs really
repeat, and the cache stays in CPU cache. Per-vertex and per-pixel maths
fails the first test. Kiln avoids repeated work by computing at build time,
load time, once per frame, only on change, or incrementally, never by hash
lookup in per-frame code. Enforced by clippy (`disallowed_types` in
`clippy.toml`). Details: `docs/PERFORMANCE.md` §4.

---

## D2. Compile for the machine's own CPU

*Phase 1 research.*

**Evidence** (transform 10,000 points by a `Mat4`, ns/point):

| Layout | default `x86-64` | `x86-64-v3` (AVX2) | `native` (AVX-512) |
|---|---|---|---|
| `Vec3` (12 B), plain code | 0.82 | 0.51 | 0.23 |
| `Vec3A` (16 B padded), plain code | 0.81 | 0.58 | 0.24 |
| `Vec3A`, hand-written SSE | 0.61 | 0.34 | 0.33 |
| Struct of arrays, plain code | 0.39 | 0.21 | 0.13 |
| `Vec3`, `f32::mul_add` | 20.4 | 0.41 | 0.22 |

Determinism check: a chain of 1M matrix, divide, `sqrt` and trig results,
hashed bit for bit, was **identical** under all three targets. Rust never
fuses `a * b + c` into an FMA instruction on its own, and auto-vectorization
doesn't reorder float operations, so changing the target can't change
results.

**Decision:** `.cargo/config.toml` sets `target-cpu=native`: 3.5x faster with
no code change and no effect on results. Builds given to other people should
use `x86-64-v3`. Library code must not *depend* on the flag (a dependent
project doesn't inherit our `.cargo/config.toml`), only benefit from it.

---

## D3. `Vec3` is 12 plain bytes; no hand-written SIMD

*Phase 1 research. Evidence: the D2 table.*

- Padding `Vec3` to 16 bytes (glam's `Vec3A`) gave nothing for plain code.
- Hand-written SSE won only on the old default target, lost under `native`,
  and needs `unsafe`. `std::simd` (portable SIMD) is still nightly-only in
  Rust 1.100, and calling `std::arch` intrinsics requires `unsafe` at the
  entry point (verified by compiling both).
- `f32::mul_add` is a slow library call (25x) whenever FMA isn't enabled.

**Decision:** plain `f32` arithmetic in `kiln-math`, no alignment tricks, no
intrinsics, no `mul_add`. Write simple loops over slices and let the compiler
vectorize them. Revisit explicit SIMD only for the rasterizer's pixel loop,
and only if measured short (roadmap "Beyond").

---

## D4. Struct-of-arrays: not for vertices yet

*Phase 1 research. Evidence: the D2 table.*

Struct-of-arrays (all x's, then all y's, then all z's) was about 2x faster
under every target. But at 0.13–0.23 ns per vertex, 50,000 vertices cost
6–12 µs: under 1% of a 4 ms frame budget. The time goes into pixels.

**Decision:** meshes start as plain `Vec<Vec3>` (simpler to load, index and
debug). Struct-of-arrays is reserved for the pixel loops, where it pays.
Revisit in Phase 11 if the transform zone ever shows up in a profile.

---

## D5. Reversed depth with an infinite far plane

*Phase 1 research.*

**Evidence:** the smallest depth difference an `f32` depth buffer can tell
apart, in world units, with the near plane at 0.1 m:

| Distance | Classic 0..1, far = 1000 m | Reversed, far = infinity |
|---|---|---|
| 1 m | 0.6 µm | 0.08 µm |
| 10 m | 60 µm | 0.9 µm |
| 100 m | 6.0 mm | 12 µm |
| 500 m | 149 mm | 36 µm |
| 990 m | **584 mm** | **71 µm** |

The classic layout puts almost all of the float's precision near the camera,
so distant surfaces flicker through each other ("z-fighting"). Reversing it
lines up the float's fine precision near zero with the far distance, which
cancels the problem out. An infinite far plane costs nothing in this layout.

**Decision:** `Mat4::perspective_infinite_reverse_rh` is kiln's only
projection. Depth = `near / distance`; the depth buffer clears to 0; greater
is closer. Frustum clipping needs 5 planes, not 6.

**Sources:** Nathan Reed, "Depth Precision Visualized" (NVIDIA, 2015):
<https://www.reedbeta.com/blog/depth-precision-visualized/>; the technique
dates to Lapidous & Jiao, SIGGRAPH 1999.

---

## D6. Kiln's own deterministic `sin` / `cos` / `tan`

*Phase 1 research.*

**Problem:** IEEE 754 makes `+ - * /` and `sqrt` bit-identical everywhere.
`sin`, `cos` and the like come from each platform's math library and differ
in the last bit between Linux, macOS, Windows and the web. A recorded replay,
or a lockstep multiplayer game, can drift apart across machines. Rust game
math libraries such as Bevy's offer a `libm` option for this, and crates
exist solely to provide bit-exact trig.

**Evidence** (Cephes-style polynomials with three-part Cody–Waite range
reduction, written branch-free):

| | kiln | `std` (glibc) |
|---|---|---|
| Worst error over [-100, 100] | 1.68 ulp | 0.56 ulp |
| `sin` + `cos` over a slice | **0.56 ns** | 2.30 ns |
| Single call | ~15% slower | |
| Same bits on every platform | yes | no |

A first version with a `match` on the quadrant didn't vectorize and lost to
`std`. Rewriting the quadrant fix-up as bit masks made it 3–4x faster than
`std` in loops.

**Decision:** `kiln_math::{sin, cos, sin_cos, tan}`. The `std` versions are
banned by clippy (`disallowed_methods`). A golden-hash test pins the exact
output bits, so a platform where they differ fails `cargo test`. Add more
functions (`atan2`, `acos`, `exp`, ...) the same way when needed.

**Sources:** Cephes math library (S. Moshier) for coefficients; Bevy's
`bevy_math::ops` and the `alice-det-math` crate for the cross-platform
problem: <https://docs.rs/bevy_math/0.17.3/src/bevy_math/ops.rs.html>,
<https://docs.rs/alice-det-math>.

---

## D7. Random numbers: SplitMix64

*Phase 1 research.*

**Evidence** (100M `u32` draws):

| Generator | ns/number | Statistical quality (published) |
|---|---|---|
| xorshift64 | 1.26 | fails BigCrush |
| PCG32 | 0.83 | passes |
| wyrand | 0.63 | passes |
| xoshiro128++ | 0.54 | passes |
| **SplitMix64** | **0.08** | passes BigCrush |

SplitMix64's state is a simple counter, so the CPU can work on several draws
at once, and any position in the sequence can be computed directly
(`hash64`), which suits parallel and "random but repeatable" uses.

**Decision:** `Rng` is SplitMix64. Floats take the top 24 bits (every value
in `[0, 1)` equally likely and exact). Bounded integers use Lemire's method
(unbiased, usually no division), not `% n`, which is biased. A test checks
the output against the reference sequence.

**Sources:** Steele, Lea & Flood, "Fast Splittable Pseudorandom Number
Generators" (OOPSLA 2014); Lemire, "Fast Random Integer Generation in an
Interval" (ACM TOMACS 2019).

---

## D8. Phase 1 baseline benchmarks

*Phase 1 result. `cargo bench -p kiln-math`.*

| Operation | ns/op |
|---|---|
| `Mat4 * point` to clip space (batch of 10k) | 0.22 |
| `Mat4::transform_point3` (batch) | 0.16 |
| `Quat * Vec3` (batch) | 0.20 |
| `Mat4 * Mat4` (dependent chain) | 6.4 |
| `Mat4::inverse` | 13.5 |
| `Mat4::from_scale_rotation_translation` | 2.1 |
| `sin_cos` (batch) | 0.56 |
| `Rng::next_u32` | 0.10 |
| `Rng::below(6)` | 0.89 |

Rerun after any change to `kiln-math`. A slowdown here is a bug.
