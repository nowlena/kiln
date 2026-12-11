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


**Amended (D91):** the reduction above is exact only up to 12,288 rad (the review measured 0.8% off at 131,072 rad and results past 1 from ~3.3e7). `sin_cos` now reduces larger angles exactly; the old code lives on as `sin_cos_fast`, the same bits below the limit, for hot loops.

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

---

## D9. Read time from the CPU's cycle counter (`rdtsc`)

*Phase 2 research.*

**Evidence** (development machine, under WSL2):

| | Cost |
|---|---|
| `Instant::now()` (the OS clock, via the kernel's vDSO) | 18.1 ns |
| `rdtsc` (the CPU's time-stamp counter) | 7.9 ns |
| `rdtscp` (waits for earlier instructions to finish) | 14.7 ns |
| Complete zone, `Instant`-based | 39.8 ns |
| Complete zone, `rdtsc`-based | **15.8 ns** |

The `rdtsc` zone costs exactly its two clock reads, so there is no
overhead left to remove. Tracy, the leading game profiler, also uses plain
`rdtsc`, not `rdtscp`, because waiting for earlier instructions would skew
the measurements of the enclosing zones. The CPU reports `constant_tsc`,
`nonstop_tsc` and `tsc_reliable`: the counter ticks at a fixed rate whatever
the CPU's speed or power state, and Linux under WSL2 uses it as its clock
source. Across 8 threads, tick-derived times matched `Instant` within 0.25 µs.

**Decision:** zones read `rdtsc` on x86-64 and fall back to `Instant`
elsewhere. `_rdtsc` requires `unsafe` in Rust (checked by compiling it), so
`kiln-trace` holds the workspace's second `unsafe` block: one line, with a
`// SAFETY:` comment, in `crates/trace/src/clock.rs`.

**Sources:** Tracy's switch from `rdtscp` to `rdtsc` (commit discussion,
mirrored at <https://gitea.hak8or.com/mirrors/tracy/commit/c774534b47756544802b87b69673217a1769d5d6>);
<https://en.wikipedia.org/wiki/Time_Stamp_Counter>.

---

## D10. Measure the tick rate continuously; never assume it

*Phase 2 research.*

**Evidence:** the kernel reports a 4.6999 GHz processor, but the counter
measured against `Instant` runs at **4.4657 GHz**, so assuming the reported
frequency would make every timing 5% wrong. The measured rate is stable to 6
digits across 10 ms to 1 s windows. Over 3 s it reads 0.1% lower, because
WSL2 continually adjusts `Instant`'s clock to stay in sync with Windows.

**Decision:** `Calibration` records a tick/`Instant` pair at startup and
re-derives the rate from the full span at every `end_frame` (one `Instant`
read per frame). Timings are accurate to about 0.1%, which is plenty for
profiling. Raw ticks are stored; conversion happens only when reading or
exporting.

---

## D11. Recording design: per-thread buffers, flushed once per frame

*Phase 2 design, informed by Tracy and puffin.*

- **Hot path:** a zone opens with one atomic load (its name id, a plain `mov`
  on x86) and a thread-local depth increment. Then the clock is read. On
  close, the clock is read first, then 16 bytes are appended to the
  thread's own buffer. No locks, no allocation, no shared cache lines.
  Measured: **15.5 ns per zone**, flat with nesting depth.
- **Records are 16 bytes:** a 64-bit start tick plus 40 bits of duration
  (about 4 minutes, so long loading hitches still fit), a 16-bit interned
  name and an 8-bit depth.
- **Names** are interned to `u16` ids once per call site (a `static` inside
  the `zone!` expansion), deduplicated by string.
- **Flush:** each thread hands its batch to a global collector once per frame
  (the main thread inside `end_frame`, which measured **0.17 µs** for 1,000
  zones). The collector keeps fixed-size rings: 262,144 zones per thread
  (about 4 s at 1,000 zones per frame) and 1,024 frames. Memory never grows.
- **Short-lived threads:** a thread's slot is freed when the thread exits,
  and reused by the next thread with the same name. Without this, a game
  starting a fresh worker each frame would leak 4 MB per frame (caught
  while writing the sandbox).
- **Overflow:** if a thread records more than 65,536 zones between flushes,
  extra zones are counted as dropped (`FrameStats::dropped_zones`), never
  allocated.

---

## D12. Export: Perfetto's native protobuf format, hand-written

*Phase 2 research.*

**Evidence:** Perfetto's documentation calls the Chrome JSON format legacy,
supported "best effort", and recommends its native `TrackEvent` protobuf
format. The same synthetic capture (70,080 zones, 240 counter samples) was
written both ways:

| Format | Size | Time to encode |
|---|---|---|
| Chrome JSON | 5.37 MB | 7.45 ms |
| Perfetto protobuf | **2.63 MB** | **3.72 ms** |

Both loaded in Perfetto's `trace_processor` (v59.1) with identical slice
counts, depths and durations. Protobuf also keeps exact integer
nanoseconds, where JSON uses floating-point microseconds.

**Decision:** export Perfetto protobuf, written by hand (about 250 lines,
no dependency). Field numbers come from Perfetto's `.proto` files. Every
export was checked with `trace_processor`: the sandbox's 300-frame trace
loads with 0 import errors and correct zones, depths, threads and counters.
The integration test decodes the output with a small protobuf reader, so
`cargo test` checks the format without the external tool.

**Sources:** <https://perfetto.dev/docs/getting-started/other-formats>;
<https://perfetto.dev/docs/getting-started/converting>.

---

## D13. Phase 2 baseline benchmarks

*Phase 2 result. `cargo bench -p kiln-trace --features enabled`.*

| Operation | Cost |
|---|---|
| Empty zone | 15.5 ns |
| Zone nested 3 deep (per zone) | 15.5 ns |
| `counter!` | 7.9 ns |
| `end_frame` (handing over 1,000 zones) | 0.17 µs |
| `frame_stats` (512 frames) | 0.98 µs |
| `last_frame_zones` (1,000 zones) | 3.4 µs |
| Export everything kept (262k zones, 11 MB) | 40 ms |

With the `enabled` feature off, `zone!` and `counter!` expand to nothing:
zero cost.

---

## D14. Rendering direction: production-grade, probably GPU

*2026-12-07, after Phase 2.* **Settled by D21 (wgpu); the WSL2 OpenGL note
below is corrected by D23** (OpenGL there runs on the CPU by default).

**Change of goal:** kiln should become a production-grade engine, which in
practice means GPU rendering. The software-rasterizer phases (9–15) are on
hold. **The renderer is decided in the Phase 4 research**, because Phase 4
is where the paths split: `softbuffer` (CPU pixels) or a GPU surface.
Options to research then: `wgpu` (the standard cross-platform Rust GPU
library, on Vulkan, DirectX 12, Metal and WebGPU; a large dependency), raw
Vulkan (`ash`), or keeping the CPU renderer. A CPU renderer could still earn
its place as a *reference renderer*, producing golden images for tests on
machines without a GPU.

**Already GPU-compatible** (checked against the decisions so far):
- `Mat4` is `repr(C)` and column-major: the same memory layout as WGSL, GLSL
  and HLSL (column-major) matrices, so it uploads as raw bytes.
- Reversed depth with an infinite far plane (D5) and the 0..1 depth range are
  the standard GPU setup: a `Depth32Float` buffer, compare `Greater`, clear
  to 0.
- Normalized device coordinates have +Y up, as in wgpu, DirectX and Metal.
- `Vec3` (12 bytes) is exactly the `Float32x3` vertex format.
- `Color`'s `0x00RRGGBB` is the byte order of the common `Bgra8Unorm`
  surface format.
- Simulation, tracing, input, determinism and replay never depended on the
  renderer.

**To design for from now on:**
- **GPU-side structs are separate `repr(C)` types.** In WGSL uniform buffers a
  `vec3` is aligned to 16 bytes, so `Vec3` fields need padding there. Use
  dedicated GPU structs; don't change `Vec3`.
- **Colour space.** `Color` is sRGB-encoded 8-bit, the format for storage and
  display. Lighting maths must happen in *linear* `f32` and be encoded to
  sRGB at the end (by the GPU, via an `*Srgb` surface format). This applies
  to either renderer.
- **Overlay, debug drawing and HUD are command queues** (lines, rects, text),
  not direct pixel writes, so either renderer can draw them.

**Development machine:** an NVIDIA RTX 5070 Ti (driver 621.40) is visible in
WSL2 through `/dev/dxg`. OpenGL there runs on Direct3D 12 via Mesa's `d3d12`
driver. No Vulkan-on-D3D12 driver (`dzn`) is installed, so Vulkan in WSL2
falls back to `llvmpipe`, which runs on the CPU. Native Windows builds would
reach DirectX 12 and Vulkan directly. Phase 4 research decides the GPU
development workflow (WSL2 vs native Windows).

---

## D15. Count allocations per thread, never in shared atomics

*Phase 3 research.*

**Question:** a counting `GlobalAlloc` must bump counters on every
allocation and free. Where should those counters live?

**Evidence:** a 64-byte allocate-and-free pair, on glibc. "8 threads" is
the same loop on 8 threads at once, timed per thread (slowest thread).

| Counting | 1 thread | 8 threads |
|---|---|---|
| None (baseline) | 3.9 ns | 4.4 ns |
| **Per-thread slots** | **4.5 ns** (+0.6) | **5.2 ns** (+0.8) |
| Per-thread + one shared "live bytes" atomic (for an exact peak) | 12.1 ns | 180 ns |
| Every counter a shared `AtomicU64`, `Relaxed` | 28.1 ns | **410 ns** |

The same pattern held on mimalloc (2.5 → 2.9 ns per-thread; 420 ns shared
at 8 threads) and on a random-size churn workload. Even `Relaxed` atomics
make every core fight over one cache line: at 8 threads, shared counters
make allocation **100× slower**. One shared atomic is enough to cost 40×.

**Design:**
- A static table of 256 cache-line-sized slots. A thread claims a free slot
  on its first allocation (a `const` `thread_local!` `Cell` holds the
  index). Only the owner writes its slot, with a plain load and store, no
  locked instruction. Readers add up all slots, which takes **0.1 µs**:
  cheap enough to read every frame.
- **Slots are recycled.** Without recycling, a program that keeps starting
  threads ran out of slots within a second and fell back to the shared
  path (caught while benchmarking). A second thread-local, which has a
  destructor, hands the slot back when its thread exits. Registering that
  destructor from inside the allocator is safe: std's destructor list
  allocates through `System`, and glibc's `__cxa_thread_atexit_impl` through
  its own `calloc`, so neither comes back into our allocator (checked in
  std's source for Rust 1.100).
- **Counts never reset.** A slot's totals carry over from one owner to the
  next, so the sums only grow and frame-to-frame differences are always
  exact. Checked: 2,000 short-lived threads gave 208,000 allocations,
  208,000 frees, 0 net bytes, 0 overflows.
- Slot 0 is a shared overflow slot, updated atomically, for threads beyond
  255 running at once. That path is slow but still correct.
- **Peak live bytes is sampled, not exact:** live bytes are computed each
  time the stats are read (once per frame) and the peak is the highest value
  seen. An exact peak needs the shared atomic measured above (40× slower).
  A spike that starts and ends within one frame is missed. For the true
  high-water mark of the process, the OS's peak resident memory is the
  better source.

---

## D16. Base allocator: mimalloc v3

*Phase 3 research.* **Revised by D26:** v3 measured slow on Windows, so
kiln now uses mimalloc v2 everywhere.

**Evidence:** no counting, best of 15 runs. Per-operation times in ns.

| Workload | glibc 2.39 | mimalloc v2.3.2 | **mimalloc v3.3.2** |
|---|---|---|---|
| 64-byte alloc + free pair | 3.9 | 4.2 | **2.5** |
| Random sizes 8–1024 B, 4,096 live, 1 thread | 13.7 | **6.2** | 9.0 |
| Same, 8 threads | 15.0 | **6.4** | 10.8 |
| Allocate 200,000 blocks (heap growing) | 12.4–16.6 | 2.8 | **2.3** |
| Free them on another thread | **6.7** | 7.3 | 12.2 |
| `Vec<u64>` grown to 4M by `push` | 9.2 ms | **1.4 ms** | **1.4 ms** |
| "Asset load": 8 threads build strings and meshes | 13.0 ms | **6.5 ms** | 7.0 ms |
| Peak memory for that load | **~200 MB** | 280 MB | 240 MB |

Both mimalloc versions are about **2× faster than glibc at loading**, and
6.6× faster at growing large `Vec`s (glibc maps fresh pages from the OS
each time a large block grows). Between the two mimalloc versions it is
close: v2 wins random churn, v3 wins small pairs and heap growth, and they
tie on loading. v3 uses a third less extra memory and is the mimalloc crate's
default.

**Cost:** a C dependency (`mimalloc` 0.1.52 → `libmimalloc-sys` → `cc`),
built in **3 s**. It needs a C compiler, which Rust on Windows already
requires through MSVC. Memory use is about 20% above glibc.

**Decision** (the user approved the C dependency): `kiln-alloc` wraps
mimalloc v3 behind a `mimalloc` feature
that is on by default. With the feature off, it wraps `std::alloc::System`,
so the two can always be compared. **Not measured:** native Windows, where
the system allocator is typically slower than glibc. Re-measure there when
Windows builds start (D14).

**Sources:** <https://github.com/microsoft/mimalloc>;
<https://github.com/purpleprotocol/mimalloc_rust> (the `v2` feature;
v3 is the default from 0.1.49).

---

## D17. What `kiln-alloc` counts

*Phase 3 design.*

- **Totals since start:** allocations, frees, reallocations, bytes
  allocated, bytes freed. Live bytes = allocated − freed. Peak live bytes is
  sampled (D15).
- **Bytes are the requested sizes** (`Layout::size()`), not what the
  allocator actually reserved. Asking for the real size is an extra call
  per allocation, and the requested size is what the code controls.
- **`realloc` is its own event**, forwarded to the base allocator's
  `realloc` (which can grow in place), never treated as an alloc plus a free.
  Its byte change counts as allocated or freed.
- **Per frame:** `stats()` returns a `Copy` snapshot. The frame loop keeps
  last frame's snapshot and subtracts. The runtime (the sandbox until Phase
  6) sends allocations, bytes and live bytes per frame to
  `kiln_trace::counter!`, so they appear in Perfetto next to the zones.
  `kiln-alloc` stays independent of `kiln-trace` (both are layer 0).

---

## D18. "Who allocated?": raw stack capture, names resolved later

*Phase 3 research.*

**Question:** when a frame allocates, which line of code did it? Capturing
a call stack inside the allocator must not allocate itself, take a lock,
or crash.

**Evidence:** cost per capture, about 10 frames deep.

| Method | Cost | Allocations it makes | Problem |
|---|---|---|---|
| `std::backtrace::Backtrace::force_capture()` | 2.0 µs | 1 | Takes std's global backtrace lock and allocates while holding it: if the allocator captures while a panic or an error library (such as `anyhow`) is capturing on the same thread, it **deadlocks**. Its frames can't be read in stable Rust (`frames()` is unstable). |
| …and turning it into text | 19 µs | 104 | |
| `_Unwind_Backtrace` called directly | 1.1 µs | 0 | Platform-specific `unsafe` FFI |
| **`backtrace` crate, `trace_unsynchronized`** | **1.1 µs** | **0** | none |
| Walking frame pointers | 0.01 µs | 0 | **Crashed** in a normal build: it needs `-C force-frame-pointers=yes` everywhere, or it reads garbage |

Turning addresses into function names and lines (`backtrace::resolve`)
allocates hundreds of times, so it runs only when a report is printed, never
inside the allocator.

**Decision:** an optional `backtraces` cargo feature (off by default; it
adds the `backtrace` crate, which the Rust project maintains and std uses
internally). Once armed at runtime, each allocation records its raw return
addresses (up to 24 frames) into a fixed table of up to 128 distinct
stacks, with a count and bytes for each. A thread-local re-entrancy flag
skips nested captures. A report function resolves the names afterwards.
Cost: 1.1 µs per allocation while armed. Compiled in but not armed:
**+0.1 ns** per allocation.

It worked first time on the sandbox: it named all six allocations made each
frame (D19). Prior art: `assert_no_alloc` (thread-local flags, optional
backtrace), Tracy's callstack allocation events (depth capped at 62),
`dhat-rs` (uses the `backtrace` crate).

**Sources:** <https://github.com/Windfisch/rust-assert-no-alloc>;
<https://docs.rs/tracy-client>; <https://github.com/rust-lang/backtrace-rs>.

---

## D19. Zero allocations per frame: persistent worker threads

*Phase 3 research.* **Amended by D22:** wgpu's own per-frame allocations
are counted separately; kiln's code stays at zero.

**Evidence:** the sandbox's frame loop, run with the counting allocator and
the "who allocated?" capture (D18):

| Sandbox version | Allocations per frame (steady state) | Bytes per frame |
|---|---|---|
| Scoped thread spawned every frame (Phase 2) | 6 | 1.15 MB |
| **One persistent worker** | **0** | **0** |

The six allocations, by stack: four are std's thread machinery (scope data,
result packet, thread handle, boxed closure). Two are `kiln-trace`'s
per-thread buffers (`local.rs`, 1 MB of zones and 96 KB of counters),
allocated afresh for every new thread. With a persistent worker, **kiln-trace
allocates nothing per frame**: only frame 0 allocates (7 allocations, setup).

Handing work to a thread each frame (p50 / p99, 20,000 rounds):

| Method | Round trip | Allocations |
|---|---|---|
| `thread::scope` + `spawn` each frame | 94 / 272 µs | 4 |
| Persistent worker, `Mutex` + `Condvar` | 54 / 109 µs | 0 |
| Persistent worker, `sync_channel(1)` each way | 57 / 129 µs | 0 |
| Persistent worker, unbounded `channel` | 57 / 121 µs | 0.06 (one block every 31 messages) |
| Persistent worker, atomics + `park`/`unpark` | 54 / 110 µs | 0 |
| Both threads spinning | 0.11 / 0.14 µs | 0 |

**Waking a sleeping thread costs about 27 µs each way under WSL2** (native
Linux is usually a few µs). So any handoff where a thread sleeps costs
about 54 µs. That is fine once per frame, but a job system (Phase 15) must
spin briefly before sleeping, as rayon and most engines do.

**Decision:**
- The sandbox uses **one persistent worker** (a `sync_channel` pair, in
  safe Rust), which calls `kiln_trace::flush_thread()` after each job.
- **`kiln-trace` recycles thread buffers.** When a thread exits, its
  buffers go to the collector, and the next thread to reuse its slot takes
  them over. Short-lived threads then cost no extra 1 MB allocation.
- **An end-to-end test asserts 0 allocations per frame** in steady state,
  so a regression fails `cargo test` instead of waiting to be noticed.

---

## D20. Phase 3 baseline benchmarks, and what building it taught

*Phase 3 result. `cargo bench -p kiln-alloc` (add `--features backtraces`
for the capture rows, `--no-default-features` for the system base).* Each
row calls the allocators directly; ns per operation, best of 15 runs.

| Operation | glibc | mimalloc | **`CountingAlloc`** over mimalloc | `CountingAlloc` over glibc |
|---|---|---|---|---|
| 64-byte alloc + free pair, 1 thread | 4.06 | 2.47 | **2.90** (+0.43) | 4.51 (+0.45) |
| Same, 8 threads at once (slowest thread) | 4.79 | 3.00 | **3.73** (+0.73) | 5.40 (+0.82) |
| Random sizes 8–1024 B, 4,096 live (free + alloc) | 13.6 | 8.43 | **9.45** (+1.0, two calls) | 15.5 |

| Reading or capturing | Cost |
|---|---|
| `stats()` (adds up all 256 slots) | 0.17 µs |
| `thread_stats()` | 0.8 ns |
| `backtraces` compiled in, disarmed | +0.0 ns (within noise) |
| `backtraces` armed: one stack capture per allocation | 0.69 µs |

Counting costs what D15 predicted: under half a nanosecond per call, and
mimalloc plus counting is still faster than bare glibc. `stats()` measured
0.17 µs rather than D15's 0.1 µs (it now also updates the sampled peak); at
one call per frame that is 0.001% of a 60 FPS frame.

**The sandbox** (`cargo run -p sandbox --release`): frame 0 makes 9
allocations (5.75 MB: the worker thread's trace history and buffers, and
std's channel state on first use); **frames 1–299 make none**.
`games/sandbox/tests/zero_alloc.rs` runs the real frame loop for 200 frames
and fails on any allocation or free; a `format!` planted in frame 50 made
it fail with the frame number and counts. kiln-trace's buffer recycling
(D19) cut a short-lived thread's cost from 1,048,701 bytes to 125
(`crates/trace/tests/recycling.rs`, which also fails without recycling).
`kiln-trace`'s own benchmarks are unchanged from D13.

**Learned while building:**
- **Release builds name inlined frames without their module path**
  (`alloc`, not `kiln_alloc::...::alloc`), so the report can't find the
  allocator's own frames by name prefix. It cuts the stack below the
  `__rust_alloc` / `__rust_realloc` shim instead, which every heap request
  passes through, and falls back to name prefixes when the allocator was
  called directly.
- **One line of source can be several call stacks.** The compiler unrolled
  a three-iteration loop into three call sites, each recorded separately.
  The report lists them all; tests add up every stack that names a
  function rather than expecting one.
- **The printed report shows only your code plus, for each run of
  standard-library frames, the one call your code made** (`recv`,
  `reserve_exact`, `from_elem` for `vec![]`), with generic arguments
  dropped. Unfiltered, a single `recv` was 20 lines of std internals.
- **`harness = false` for allocation tests.** Process-wide counts are only
  exact when nothing else runs: the libtest harness runs tests on several
  threads. Unit tests use `thread_stats()`, which no other thread touches;
  the end-to-end tests are plain programs.

---

## D21. Renderer: wgpu (Vulkan and DirectX 12), not raw Vulkan or softbuffer

*2026-12-08, Phase 4 research.* Settles D14.

**Evidence 1: CPU cost of one frame of 10,000 small triangles.** Offscreen
1920x1080 target, RTX 5070 Ti (driver 621.40), native Windows build, p50 of
300 frames, two runs each. "CPU" is recording plus submitting; the GPU
finishes each frame in under 0.2 ms, so the CPU is the limit.

| Way of drawing | wgpu 31, Vulkan | wgpu 31, DX12 | Raw Vulkan (`ash`) |
|---|---|---|---|
| One draw per triangle (dynamic uniform offset) | 1.12–1.31 ms (0.11–0.13 µs/draw) | 1.76–1.87 ms (0.18–0.19 µs/draw) | **0.22 ms (0.022 µs/draw)** |
| The same draws prerecorded (render bundle) | 0.29 ms | 0.25 ms | (no equivalent measured) |
| One instanced draw of all 10,000 | 14 µs | 18 µs | **9 µs** |
| Rust heap allocations per frame | 43–80 | 36–73 | **0** |

On WSL2's CPU Vulkan (llvmpipe), 1,000 draws: wgpu 0.24 µs/draw, ash
0.12 µs/draw. So **raw Vulkan submits draws 5–8× cheaper than wgpu**, and
allocates nothing.

**Evidence 2: build weight.** Clean builds, 8 threads, a program that only
links winit plus the renderer:

| Renderer | Crates (Linux / Windows) | Dev build | Release build | Windows release |
|---|---|---|---|---|
| winit alone | 75 / 15 | 19 s | 18 s | 5 s |
| `softbuffer` 0.4.8 | 86 / 18 | 23 s | 16 s | 5 s |
| `ash` 0.38 | 77 / 19 | 21 s | 18 s | 7 s |
| `wgpu` 31, kiln's features | 123 / 87 | 40 s | 25 s | 26 s |
| `wgpu` 31, all default features | 125 / 94 | 43 s | 26 s | 27 s |

**Why wgpu despite the per-draw gap:**
- **`unsafe` is denied in kiln.** Every Vulkan call through ash is `unsafe`,
  and mistakes in GPU synchronisation or memory are undefined behaviour or
  a lost device, not a panic. A raw Vulkan renderer means thousands of lines
  of `unsafe`. wgpu is a safe API: misuse is a validation error.
- **The gap only exists per draw call, and modern renderers don't issue one
  draw per object.** Instancing makes the whole difference 5 µs; render
  bundles bring wgpu (0.25–0.29 ms) level with raw Vulkan's per-draw path
  (0.22 ms). Even unbatched, 10,000 draws cost 1.1–1.9 ms of a 16.7 ms
  frame.
- **Portability and features for free.** wgpu runs on DX12, Vulkan, Metal
  and the web. Version 31 already has binding arrays (bindless), plus
  experimental mesh shaders, ray queries and ray-tracing pipelines. Raw
  Vulkan needs MoltenVK on macOS and no web at all.
- **Maintenance.** wgpu releases a breaking version about every quarter
  (v25–v31 since April 2025), with 5–9 mostly mechanical changes each. ash
  is maintained on GitHub but has published nothing since April 2024
  (Vulkan 1.3.281).
- `softbuffer` is CPU pixels: right for the reference renderer D14 left
  open, not for a production renderer.

**Decision:**
- `kiln-render` uses **wgpu 31**, with features `std`, `wgsl`, `vulkan`,
  `dx12`, `metal` and `gles`. `gles` lets kiln run in WSL2 (D23); `metal`
  only compiles on Apple targets. Shaders are WGSL.
- **Rule: batch draws.** Use instancing, render bundles or indirect draws
  whenever there are many objects. Don't issue one `draw` per object in a
  loop. Budget: a draw call costs about 0.15 µs of CPU in wgpu.
- **Escape hatch:** if a profile ever shows submission dominating a frame,
  re-measure ash for that path. wgpu exposes its backend objects (`as_hal`)
  for exactly this.

**Sources:** <https://github.com/gfx-rs/wgpu/blob/trunk/CHANGELOG.md>;
<https://docs.rs/wgpu/31.0.1/wgpu/>; <https://github.com/ash-rs/ash>;
Blade vs wgpu overhead study: <https://arxiv.org/abs/2607.26506>.

---

## D22. wgpu allocates every frame; the zero-allocation rule covers kiln's code

*Phase 4 research.* Amends D19.

**Evidence:** Rust heap allocations per frame in a real window (clear plus
present, 600 frames, counting allocator):

| Path | Allocations per frame |
|---|---|
| wgpu, DX12 (Windows) | 61 |
| wgpu, Vulkan (Windows) | 79 |
| wgpu, GL (WSL2) | 72 |
| wgpu, DX12, 10,000 draws | 104 |
| softbuffer (Windows / WSLg Wayland) | 1 / 7.5 |
| raw Vulkan (offscreen) | 0 |

The counts are the same every frame: wgpu doesn't leak or grow, it just
allocates and frees its command bookkeeping each frame. At mimalloc's
~4 ns per allocation, that is about 0.3–0.4 µs a frame (0.002% of a
60 FPS frame). The time cost is nothing. The cost is to the rule: D19's
test would fail.

**Decision:**
- kiln's own frame code stays at **zero** allocations, and D19's test stays.
- Calls into wgpu run inside a `kiln-alloc` scope whose allocations are
  counted **separately** as "renderer" allocations, shown as their own
  trace counter.
- The end-to-end test asserts that kiln's count is 0 and that the renderer's
  count is steady after warm-up (the same every frame, under a fixed
  budget). A leak or a per-frame growth in wgpu still fails the test.
- To measure in the build: the scope adds one thread-local flag check per
  allocation. Target under 0.5 ns, like the counting itself (D15).

---

## D23. Development workflow: build in WSL2, run GPU work as native Windows programs

*Phase 4 research.* Corrects D14's note on WSL2 OpenGL.

**Evidence: what each path actually reaches** (1920x1080 window, clear
only):

| Path | GPU used | Vsync | Present call | Notes |
|---|---|---|---|---|
| WSL2, Vulkan | llvmpipe (CPU) | | | no Vulkan-on-D3D12 driver |
| WSL2, OpenGL, default | **llvmpipe (CPU)** | | | D14 assumed the GPU; it isn't |
| WSL2, OpenGL, `GALLIUM_DRIVER=d3d12` | AMD Radeon iGPU | | | Mesa picks the CPU's built-in GPU |
| …plus `MESA_D3D12_DEFAULT_ADAPTER_NAME=NVIDIA`, X11 | RTX 5070 Ti (GL 4.6, GLES 3.1) | **no**: 228 fps on a 60 Hz screen | 3.6 ms | frames go to Windows over RDP; `Fifo` is the only mode |
| WSL2, same, Wayland | wgpu can't create the EGL surface | | | |
| WSL2, softbuffer, Wayland | (CPU pixels) | paced to 60 by WSLg | 29 µs | 1080p fill 115 µs |
| **Native Windows, DX12** | RTX 5070 Ti | **yes**: 60.0 fps, p99 17.1 ms | 0.16 ms | modes: Fifo, Mailbox, Immediate |
| **Native Windows, Vulkan** | RTX 5070 Ti | **yes**: 60.0 fps, p99 17.1 ms | 0.09 ms | adds FifoRelaxed |
| Native Windows, softbuffer | (CPU pixels) | no | 0.36 ms | GDI copy |

WSL2 X11 also needs `libxkbcommon-x11-0` and `libxcb-xkb1`, which aren't
installed (they need `sudo apt install`).

**Cross-compiling:**
- Target `x86_64-pc-windows-gnullvm` (Tier 2 with host tools), linked by
  **llvm-mingw** 20261202 (clang 23.1.7). It downloads as one archive and
  needs no root and no Microsoft licence.
- The `.exe` imports only DLLs that ship with Windows 10+ (UCRT).
- It runs straight from the WSL filesystem through WSL interop, so a cargo
  `runner` makes `cargo run --target x86_64-pc-windows-gnullvm` work.
- The **whole kiln test suite** (all features, mimalloc built by clang)
  compiled and ran natively on Windows. Everything passed (math
  determinism, `zero_alloc`, trace recycling) except one flaky test,
  below.

**Found on Windows:**
- **Smart App Control** blocked most freshly built unsigned `.exe` files at
  random (it let one of three through). The user turned it off on
  2026-12-08. It must stay off for this workflow.
- **`kiln-trace`'s `recording` test is flaky:** 17/30 failures on Windows,
  1/30 on Linux. It asserts that a zone around a 1 ms spin measures at
  least 1,000,000 ns, with no margin. Measured zones were 999,993–1,000,154
  ns, so the tracer is accurate to 0.01% and the test is wrong. Fix it in
  the Phase 4 build with a tolerance.

**Not chosen yet: the MSVC target.** wgpu's built-in DirectX shader compiler
(`static-dxc`, for Shader Model 6: subgroups, 64-bit and 16-bit types, mesh
shaders, ray queries) only works on `x86_64-pc-windows-msvc`. On other
targets DX12 falls back to FXC (Shader Model 5.1) unless `dxcompiler.dll`
ships beside the game. Cross-compiling to MSVC needs `cargo-xwin`, which
downloads Microsoft's CRT and SDK under Microsoft's licence: **the user
must accept that licence.** Defer until a feature needs Shader Model 6. The
Vulkan backend has no such limit.

**Decision:**
- Code is built in WSL2. **GPU work runs as a native Windows program**,
  cross-compiled to `x86_64-pc-windows-gnullvm` and launched through the
  cargo runner.
- The Linux target stays for unit tests, headless runs and CI.
- WSL2 OpenGL (the two Mesa variables above) is a fallback for a quick look
  only. **Never time anything there:** presenting goes through RDP.

---

## D24. Windowing: winit 0.30, the standard callback loop

*Phase 4 research.*

**Facts:**
- winit 0.30.13 is the current stable release.
- 0.31 has been in beta since November 2025 (beta.4, October 2026), its
  milestone has no due date, and wgpu's own examples pin 0.30.
- 0.31 renames a lot (window surfaces, `Box<dyn Window>`, pointer events).
  Moving later is mechanical.
- `pump_app_events` (the engine owns the loop and asks winit for events)
  exists, but winit's docs say "you almost certainly shouldn't use this
  API". It isn't portable (no web or iOS), and macOS expects rendering
  inside its callback.

**Decision:**
- **winit 0.30.13.** kiln-platform implements `ApplicationHandler` and
  creates the window in `resumed`.
- It runs with `ControlFlow::Poll`, renders in `RedrawRequested`, and calls
  `request_redraw` after each frame.
- Revisit 0.31 when it is stable.

**Sources:** <https://docs.rs/winit/0.30.13/winit/application/trait.ApplicationHandler.html>;
<https://github.com/rust-windowing/winit/blob/master/winit/src/changelog/v0.31.md>.

---

## D25. Frame pacing: vsync (`Fifo`), and acquire the next frame early

*Phase 4 research.*

**Evidence:** native Windows, 1080p window, `Fifo`, p50 of 600 frames.
"Input age" is the time from the start of the frame callback (when that
frame's input has been delivered) to the frame being handed to the
display.

| Order | Backend | Input age at present | Frame interval p99 | FPS |
|---|---|---|---|---|
| Acquire at frame start (the usual way) | DX12 | 16.6 ms | 17.1 ms | 60.0 |
| **Acquire the next frame right after presenting** | DX12 | **0.31–0.38 ms** | 16.9 ms | 60.0 |
| Acquire at frame start | Vulkan | 16.6 ms | 17.0–17.1 ms | 60.0 |
| **Acquire the next frame right after presenting** | Vulkan | **0.15–0.17 ms** | 17.0–17.3 ms | 60.0 |

**Why it works:**
- With vsync, the wait for a free screen buffer happens inside
  `get_current_texture`. On DX12, wgpu waits there on DXGI's frame-latency
  object.
- Called at the start of the frame callback, that wait comes *after* winit
  has delivered the frame's input, so the input is a whole refresh old
  before the game even sees it.
- Acquiring the next frame's texture at the *end* of the previous frame
  moves the wait to between frames. winit then delivers whatever arrived
  during the wait, and the simulation runs on input under a millisecond
  old.
- This is the order Microsoft recommends (wait, then input, then render),
  achieved inside winit's portable callback model, in safe code.

**Other measurements:**
- **Unpaced modes:** `Mailbox` and `Immediate` ran clear-only frames at
  8,900 fps (DX12) and 7,000 fps (Vulkan).
- **Maximum frame latency 1 vs 2:** no measurable difference at this load.
  The time from present to the screen isn't observable through wgpu (no
  present statistics).
- **Surface formats:** both DX12 and Vulkan offer `Bgra8UnormSrgb`; WSL2 GL
  offers `Rgba8UnormSrgb`. D14's plan (linear maths, encoded by an `*Srgb`
  surface) works as designed.

**Decision:**
- **`Fifo` (vsync) by default**, with an "uncapped" option (`Immediate`,
  falling back to `Mailbox`) for benchmarks.
- **Pre-acquire:** the platform acquires the next surface texture right
  after presenting. It drops the held texture before any reconfigure
  (resize).
- `desired_maximum_frame_latency` = **2** (wgpu's default). 1 can halve the
  frame rate when CPU plus GPU time exceeds a frame, and here showed no
  gain. It stays a setting. Revisit with GPU timestamps.
- Use the first `*Srgb` format the surface reports.

**Sources:** <https://learn.microsoft.com/en-us/windows/uwp/gaming/reduce-latency-with-dxgi-1-3-swap-chains>;
<https://docs.rs/wgpu/31.0.1/wgpu/enum.PresentMode.html>.

---

## D26. Base allocator: mimalloc v2 on every platform

*Phase 4 research.* Revises D16, which chose v3 and left Windows unmeasured.

**Evidence:** the same program on both systems, best of 15 per row (two
runs, ranges shown), ns per operation unless noted. Windows is native, not
WSL.

| Workload | Windows system heap | Windows mimalloc v3 | **Windows mimalloc v2** | Linux glibc | Linux mimalloc v3 | **Linux mimalloc v2** |
|---|---|---|---|---|---|---|
| 64-byte alloc + free pair | 20.2–20.6 | **2.0–2.2** | 4.1 | 7.5 | **2.7** | 4.3 |
| Random sizes 8–1024 B, 4,096 live, 1 thread | 36.1–36.6 | 17.6–17.7 | **7.0** | 15.6 | 10.1–10.2 | **7.7–7.8** |
| Same, 8 threads (slowest) | 57.7–60.8 | 60.7–62.5 | **8.4–9.0** | 18.5 | 14.5–14.9 | **8.5–9.3** |
| Allocate 200,000 blocks (heap growing) | 16.7–16.8 | 12.3–14.7 | **2.0–3.4** | 13.0 | 2.3 | 2.2–2.9 |
| Free them on another thread | 9.3–9.4 | 12.6–13.0 | **6.0** | 7.6 | 11.5–11.6 | **6.9** |
| `Vec<u64>` grown to 4M by `push` | 7.9 ms | 8.0–8.2 ms | **6.3–6.5 ms** | 10.9 ms | 1.4 ms | 1.4 ms |
| Asset load: 8 new threads build strings and meshes | **2.4–2.9 ms** | 8.4–9.0 ms | 4.8–5.4 ms | 4.4–5.1 ms | 0.95–1.05 ms | **0.71–0.77 ms** |
| Same load on 8 persistent threads | 2.9 ms | 7.9–8.8 ms | **1.1–1.3 ms** | 0.40 ms | 0.32–0.33 ms | 0.34–0.39 ms |

- **On Windows, mimalloc v3 is no faster than the system heap** under
  threads, and 3× slower at loading.
- v2 is fastest on 7 of 8 rows on Windows. The exception is the asset load
  on freshly spawned threads, and kiln loads on persistent threads (D19).
- On Linux, v2 wins 4 rows, v3 wins 1 (the alloc+free pair), and 3 are
  ties.
- **Tried, and none fixed v3 on Windows:**
  - `MIMALLOC_PURGE_DELAY=-1` (8-thread churn 62 → 40 ns only);
  - eager arena commit;
  - large OS pages off;
  - the crate's `win_direct_tls` feature.
- **Not tested:** an MSVC build of mimalloc (only clang via llvm-mingw).
  mimalloc's tracker has open issues about a performance regression (#920)
  and Windows vs Linux differences (#921).

**Decision:**
- `kiln-alloc` turns on the mimalloc crate's **`v2`** feature, on every
  platform: one allocator with one behaviour everywhere.
- **Cost:** a 64-byte alloc + free pair is ~1.6 ns slower than v3. D16
  measured v2 using about 15% more memory than v3 on a big load (280 vs
  240 MB).
- Re-run D20's `kiln-alloc` benchmarks in the build, and re-measure v3
  when mimalloc updates.

**Sources:** <https://github.com/microsoft/mimalloc>;
<https://github.com/purpleprotocol/mimalloc_rust>.

---

## D27. Who owns the GPU: kiln-render owns wgpu, kiln-platform owns winit

*Phase 4 research.* Updates `docs/ARCHITECTURE.md`.

**Decision:**
- **`kiln-render` owns all of wgpu:** instance, adapter, device, queue and
  surface. It accepts any window through wgpu's raw-window-handle traits.
  It never depends on winit, so it can be tested headless (offscreen
  targets, as in D21's benchmark).
- **`kiln-platform` owns winit:**
  - it creates the window and translates OS events into `kiln-input`;
  - it runs the frame loop in the order D25 sets (pre-acquire, input,
    frame, present);
  - it calls the runtime through a `FrameHandler` trait.
  - It doesn't know how to draw. "Only kiln-platform touches OS or
    windowing crates" still holds: wgpu is a GPU library, not a windowing
    one.
- **GPU-side structs** are `#[repr(C)]` types converted to bytes with
  **`bytemuck`**, which is already in wgpu's tree (its derive adds one
  crate). kiln's maths types stay as they are (D14).
- `softbuffer` is dropped. A CPU reference renderer for golden-image tests
  (D14) can come back later as its own crate.

---

## D28. Build profiles: trimmed debug info, and a `fast` profile for everyday runs

*2026-12-08, review before the Phase 4 build.*

**Question:** kiln is about to link wgpu and winit (123 crates, D21). What
does one edit cost, from saving a file to a runnable program?

**Evidence:** a scratch workspace shaped like kiln: an "engine" crate using
wgpu 31 (kiln's features) and winit 0.30.13, and a "game" crate that calls
it. Linux target, 8 threads, best of 3 rebuilds after changing one line.

| Profile | Clean build | Rebuild after a game edit | After an engine edit | Program size |
|---|---|---|---|---|
| `dev` as it was (`opt-level = 1`, full debug info) | 45 s | 0.35 s | 0.46 s | 193 MB |
| **`dev` with `debug = "line-tables-only"`** | 36 s | **0.25 s** | **0.33 s** | 59 MB |
| `dev` with no debug info | 33 s | 0.21 s | 0.29 s | 9 MB |
| **`fast`: release without LTO, 16 codegen units, incremental** | 25 s | **0.23 s** | **0.30 s** | 55 MB |
| `release` (thin LTO, 1 codegen unit) | not timed | 6.6 s | 8.0 s | 23 MB |

The scratch crates are a few lines each, so these rebuilds are almost all
link time: they are the floor, and real code adds compile time on top.
**Not measured:** the Windows cross-link (llvm-mingw's lld), and how much
slower `fast` code runs than `release` code. Measure both in the Phase 4
build, on the sandbox.

**Decision:**
- **`dev` keeps file and line numbers only** (`debug = "line-tables-only"`).
  Panics, backtraces, "who allocated?" (D18) and profilers still name the
  line. A debugger can't show local variables; turn full debug info back on
  for a debugging session if one is ever needed.
- **A `fast` profile** (`cargo run -p sandbox --profile fast`): fully
  optimized, but each crate compiled on its own and incrementally. It is the
  everyday "run it at full speed" build.
- **`release` is unchanged** and remains the only profile benchmarks are
  recorded from, and the one to ship.
- **Edit-to-run time is a benchmark.** From Phase 4 on, each phase records
  the sandbox's rebuild time after a game edit and after an engine edit, in
  `dev` and `fast`, on both targets. Budget: under 2 s for a game edit,
  under 5 s for an engine edit. A phase that breaks the budget researches
  why before it is called done.
- **Rules that keep it fast as the engine grows** (each to be measured when
  its phase arrives):
  - the engine calls the game through `dyn Game`, not `run<G: Game>`, so
    the engine's loop isn't recompiled inside the game crate on every game
    edit (Phase 6);
  - no wgpu or winit type appears in a signature a game sees;
  - shaders and assets load at runtime and hot-reload, so changing one
    needs no Rust build at all;
  - asset importers and their libraries live in the offline baker, never in
    the game (D32);
  - a crate's integration tests share one test program where they can:
    every extra test program is another link against wgpu.

---

## D29. One pinned compiler, and CI

*2026-12-08, review before the Phase 4 build.*

**Problem:**
- The lints are warnings and nothing failed a build on them: the rules in
  CLAUDE.md held only because every session ran clippy by hand.
- D15 depends on standard-library internals "checked for Rust 1.100", and
  every benchmark in this file was measured with 1.100. Nothing stopped a
  different compiler being used.
- The Windows results (D23) came from one manual run.

**Decision:**
- `rust-toolchain.toml` pins **Rust 1.100.1** with rustfmt and clippy.
  Upgrading is a deliberate change: bump it, re-run tests and benches,
  re-check D15's assumption, note it here.
- `.github/workflows/ci.yml` runs on every push to `main`:
  - Linux: `cargo fmt --check`, clippy with and without all features with
    **warnings as errors**, the tests both ways, and `cargo doc` with
    warnings as errors;
  - Windows: the tests with all features, on GitHub's MSVC toolchain. That
    also exercises mimalloc built by MSVC, which D26 never ran.
- **Verified:** its first run (the Phase 4 push, c88cbfb) passed on both
  Linux and Windows. GitHub's machines are shared, so the timing-based tests
  may still need wider margins there if one flakes.
- **Later:** run Miri (Rust's undefined-behaviour checker; it needs a nightly
  compiler) over `kiln-alloc` with the system allocator, to check its
  `unsafe` code; add `cargo-deny` (licence and security-advisory checks)
  when kiln's licence is chosen.

**Found while setting it up:**
- `cargo doc` without `--all-features` fails on a link to the `backtraces`
  module in `kiln-alloc`'s docs. CI documents with all features.
- **A second flake in `crates/trace/tests/recording.rs`**, separate from
  D23's: the test failed 5 runs in 40 on Linux. `std::thread::scope`
  returns when its threads' closures return, which can be before a thread
  has finished exiting, and kiln-trace flushes a thread's zones (and frees
  its slot) on exit. So a worker's zone sometimes landed in the next frame,
  or its slot wasn't free yet for the next worker. The tracer is right; the
  test now joins its threads by hand, and `flush_thread`'s docs say not to
  rely on the exit flush for frame placement. With D23's 1% timing
  tolerance added too: **100 passes in 100 runs**.

---

## D30. Determinism: ban every platform-dependent float function, not four

*2026-12-08, review before the Phase 4 build.* Extends D6.

**Problem:** D6 banned `f32::sin`, `cos`, `tan` and `sin_cos`. But std
documents *every* transcendental function as having "unspecified precision"
that can differ between platforms and compiler versions: `asin`, `acos`,
`atan`, `atan2`, the hyperbolics, `exp`, `exp2`, `exp_m1`, `ln`, `ln_1p`,
`log`, `log2`, `log10`, `powf`, `powi`, `cbrt` and `hypot`. One `atan2` in a
camera or `powf` in a damping curve would have broken cross-machine replays
with no warning. The `f64` versions were never banned at all.

**Decision:**
- `clippy.toml` bans all of them, for `f32` and `f64`. `+ - * /` and `sqrt`
  are exact under IEEE 754 and stay allowed.
- When code needs one, **add a deterministic version to `kiln-math` first**,
  the way D6 did (polynomial, branch-free, golden-hash test, benchmark
  against std). Likely first: `atan2` and `acos` (cameras, animation) and
  `exp`/`powf` (smoothing, audio curves, colour).
- `f32::mul_add` and `f64::mul_add` are banned as well: they *are*
  deterministic, but a 25× slow library call without FMA (D3). The rule was
  in CLAUDE.md; now clippy enforces it.
- Code that never feeds the simulation can opt out per item with
  `#[allow(clippy::disallowed_methods, reason = "...")]`. Today that is one
  test and one benchmark, both comparing kiln's trig against std.
- Phase 8's old note that cross-machine drift is "fine" is gone: bit-exact
  replays across machines are the goal.

**Source:** the "Platform-specific precision" notes on each function at
<https://doc.rust-lang.org/std/primitive.f32.html>.

---

## D31. mimalloc v2 is in; Phase 3 benchmarks re-run

*2026-12-08.* Carries out D26; replaces D20's first table.

`kiln-alloc` now turns on the mimalloc crate's `v2` feature.
`cargo bench -p kiln-alloc`, Linux, two runs, ns per operation:

| Operation | glibc | mimalloc v2 | **`CountingAlloc`** over v2 | D20 (over v3) |
|---|---|---|---|---|
| 64-byte alloc + free pair, 1 thread | 3.81–3.83 | 3.83–3.87 | **4.48–4.53** (+0.65) | 2.90 |
| Same, 8 threads at once (slowest thread) | 4.45–4.55 | 4.37–4.75 | **5.03–5.14** | 3.73 |
| Random sizes 8–1024 B, 4,096 live (free + alloc) | 12.6–12.8 | 5.39–5.45 | **6.36–6.55** | 9.45 |

| Reading or capturing | Cost |
|---|---|
| `stats()` | 0.16 µs |
| `thread_stats()` | 0.8 ns |
| `backtraces` compiled in, disarmed | +0.0 ns |
| `backtraces` armed, per allocation | 0.67 µs |

As D26 predicted: the tiny alloc + free pair is 1.6 ns slower than on v3
(now level with glibc), and realistic mixed-size churn is **a third
faster** (6.4 vs 9.5 ns). Counting still costs about 0.65 ns per pair. The
sandbox still makes 0 allocations per frame after frame 0 (which makes 11
while it sets up).

---

## D32. Assets are baked offline; outside libraries may live in the baker

*2026-12-08, decided by the user.*

**Question:** a production engine reads glTF models, PNG and JPEG images,
GPU-compressed textures, fonts and audio. The old roadmap hand-wrote an OBJ
and a QOI parser inside the engine and loaded source files at startup.

**Options put to the user:**
1. **An offline baker.** A separate tool, `kiln-bake`, turns source files
   into kiln's own flat binary format. The tool may use outside libraries;
   the game links none of them.
2. From scratch everywhere: kiln hand-writes every parser and decoder.
3. Outside libraries linked into the game, parsing source files at load.

**Decision: option 1.**
- **The game reads only kiln's baked format:** arrays laid out exactly as
  the engine (and the GPU) wants them, so loading is reading bytes, not
  parsing. This is a web bundler step: source files in, optimized bundles
  out, and the browser never sees the source.
- **The runtime stays from scratch.** Its outside crates remain the ones
  already decided (wgpu, winit, bytemuck, mimalloc) plus an audio device
  crate when audio arrives.
- **The baker may depend on libraries** (a glTF reader, image decoders, a
  texture compressor, a font rasterizer). Each still gets a measured reason
  here, but its compile time and size never reach a game.
- **Work that can be done once is done at bake time:** vertex-cache
  optimization, normals and tangents, bounds, mipmaps, texture compression,
  shader validation.
- **Hot reload:** in development the baker watches the source folder and
  re-bakes on change; the running game swaps the asset in behind its
  handle.
- **To research in the assets phase:** the baked format's layout and
  versioning, which libraries, compressed-texture formats (BC7 on desktop),
  and bake times.

---

## D33. Windows builds from WSL2: a setup script, a cargo runner, short aliases

*2026-12-08, Phase 4 build.* Carries out D23.

**What exists:**
- `scripts/setup-windows.sh` (run once):
  - adds `x86_64-pc-windows-gnullvm` to the pinned toolchain;
  - downloads **llvm-mingw 20261202**, checks its SHA-256 (pinned in the
    script, from the GitHub release's digest), and unpacks it **outside the
    repository**, in `~/.local/share/kiln/`;
  - links it into the repository as `.toolchains/llvm-mingw` (git ignores
    `.toolchains/`).
- `.cargo/config.toml` points the target's linker at that link, and sets
  `CC_`/`AR_x86_64_pc_windows_gnullvm` (mimalloc is C) through `[env]` with
  `relative = true`. Cargo resolves both relative to the repository root, so
  they work from any subfolder. Nothing changes for Linux or for CI.
- `scripts/win-runner.sh` is the target's cargo `runner`: it starts the
  `.exe` through WSL interop and passes on the environment variables kiln
  and wgpu read (Windows programs only see those `WSLENV` lists).
- Aliases: `cargo win` (run), `cargo wtest` (test), `cargo wbuild`.

**Checked:**
- The whole suite, all features, passes natively on Windows:
  `cargo wtest --workspace --all-features`. Doctests run there too.
- The headless GPU tests pass on the RTX 5070 Ti under both DX12 and
  Vulkan, with the same exact pixels as on Linux's llvmpipe.

**Why a link and not a path in the config:** cargo's config can't expand
`~` or environment variables in a linker path, and the toolchain (84 MB
download, 600 MB unpacked) doesn't belong in the repository.

---

## D34. Allocation scopes: wgpu's and winit's allocations counted apart

*2026-12-08, Phase 4 build.* Carries out D22.

**Design:**
- `kiln_alloc::Scope` is `Kiln` (the default: kiln's code and the game's),
  `Renderer` or `Platform`. `kiln_alloc::enter(scope)` returns a guard that
  restores the previous scope when dropped, so scopes nest. A scope belongs
  to its thread (the guard isn't `Send`).
- Each scope has its own 256 per-thread counter slots (D15), all in **one
  flat table**. The thread-local that already held the thread's slot index
  now also holds the scope in its spare high bits, and `scope << 8 | slot`
  *is* the index into the table, so the counting path needs no extra
  thread-local read and no decoding.
- `stats()` still counts everything. `scoped_stats()` returns the total and
  each scope's share from one pass; `scope_stats(scope)` reads one.
- `kiln-render` wraps every call into wgpu in `Scope::Renderer`.
- `kiln-platform` puts the whole winit event loop in `Scope::Platform` and
  switches back to `Kiln` at the top of each of its callbacks, so winit's
  own work between callbacks is counted as platform. Window events are
  matched by reference, so winit's event memory is freed after the callback
  ends, in winit's scope.
- "Who allocated?" (D18) records kiln's own allocations only.

**Evidence:** `cargo bench -p kiln-alloc`, Linux, ns per operation:

| Operation | Before scopes | First try: separate tables, decoded | **Flat table** |
|---|---|---|---|
| 64-byte alloc + free pair, counted | 4.45–4.56 | 4.84–4.85 | **4.55** |
| Same, inside `Scope::Renderer` | | 5.34–5.36 | **4.53–4.55** |
| `enter` + drop the guard | | 4.7 | **4.7** |
| `stats()` | 157 (256 slots) | 369 | 453 (768 slots) |
| `scope_stats(Renderer)` | | 136 | 147 |
| `thread_stats()` | 0.76 | 1.46 | 1.40 |

D22's target was under 0.5 ns per allocation: the flat table's cost is
within the noise of the measurement. Reading every count once per frame
(`scoped_stats`) costs 0.45 µs.

**Per frame, after warm-up** (allocations plus reallocations):

| Where | kiln | renderer (wgpu) | platform (winit) |
|---|---|---|---|
| Sandbox window, Windows, Vulkan, RTX | **0** | 96–101 | 0–3 |
| Sandbox window, WSL2, Vulkan (llvmpipe) | **0** | 96–98 | 5–6 |
| Sandbox window, WSL2, GL on the RTX | **0** | 92 | |
| Offscreen (`zero_alloc` test), Vulkan | **0** | 57, every frame | |
| Offscreen, DX12 | **0** | 50, every frame | |

**Found on the way: a std channel allocates the first time a thread
blocks on it.** The sandbox's first Windows run reported one kiln
allocation in one frame. std's channels give each thread a small "context"
(an `Arc`) the first time it *blocks* (`std/src/sync/mpmc/context.rs`).
The main thread first blocks on the worker's reply whenever the worker
happens to be slow, which can be any frame. Fix: block once at startup
(`recv_timeout` of 1 ms on the empty channel). Rule: **any thread that
will wait on a channel during frames should wait on one once during
setup.** Phase 9's job system should avoid std channels in the frame loop.

---

## D35. Phase 4's renderer and frame loop, as built

*2026-12-08, Phase 4 build.* Carries out D21, D24, D25 and D27.

**`kiln-render`:**
- `Gpu::headless()` (falls back to a software adapter: llvmpipe, WARP) and
  `Gpu::with_window(window, w, h, settings)`. The window is any type with
  raw window and display handles. `kiln-render` never names winit.
- **No wgpu type is public.** Draws go into a `Target<'_>` (a window's held
  buffer, or an `Offscreen`), and pipelines are built for a `TargetFormat`.
  Both wrap wgpu values privately.
- `TriangleRenderer` draws any number of `Triangle`s (32-byte `#[repr(C)]`
  + `bytemuck` instances) in **one** instanced draw, and grows its buffer
  to the next power of two when a frame brings more.
- **Coordinates:** "view units", y from -1 (bottom) to 1 (top), x from
  `-aspect` to `aspect`, so shapes keep their proportions in any window.
  Phase 5's 2D renderer will decide about pixels.
- **Colours** are linear `[f32; 4]`; every target is `*Srgb`, so the GPU
  encodes them. Phase 5 adds a linear colour type to kiln-math (D14).
- The adapter honours `WGPU_BACKEND`, `WGPU_ADAPTER_NAME` (kiln's own
  lookup, which returns an error instead of panicking like wgpu's helper)
  and `WGPU_POWER_PREF`, defaulting to the high-performance GPU. On Windows
  wgpu chooses **Vulkan** by default; DX12 with `WGPU_BACKEND=dx12`.
- The device requests **all the adapter's limits** (`adapter.limits()`):
  later phases need more than wgpu's defaults, and kiln targets desktops.
- wgpu's setup calls are `async`. kiln runs them with a 15-line `block_on`
  (in safe code, via `std::task::Wake`) instead of adding `pollster`.
- `Surface` handles every acquire result: suboptimal or outdated buffers
  reconfigure and retry; a lost surface is recreated from a stored clone
  of the window; a timeout, an occluded window or a zero size skips the
  frame (`Acquired::Skipped`) without panicking.

**`kiln-platform`:**
- `run(config, &mut dyn FrameHandler) -> Result<RunInfo, PlatformError>`.
  winit's types stay inside. `FrameHandler` gets `start(gpu, format)` once,
  then `frame(&mut Frame)` with the input, the GPU, the target, `dt`, the
  frame number and the previous frame's allocations by scope.
- The order is D25's: frame, present, **acquire the next buffer**, then
  allocation counters and `trace::end_frame()`. Escape quits (a setting).
  Keys come from physical key codes, so they don't depend on the keyboard
  layout. Losing focus releases every key.
- `AllocCounters` turns each frame's `scoped_stats` into trace counters
  ("heap allocs per frame" is kiln's, and must be 0; "renderer…",
  "platform…") and ends the trace frame. The headless test uses it too.
- Minimized (zero size) or skipped frames wait in 16 ms steps instead of
  spinning.

**The vsync fallback limiter.** On Windows the sandbox sometimes ran at
**1,000 fps in `Fifo`**: `platform::acquire` took 8–15 µs instead of
14 ms. That happened on both DX12 and Vulkan, in `fast` and `release`, and
even with the window forced on top. Earlier runs on the same code, while the
user was at the machine, paced at 16.67 ms (60 Hz) and once at 6.98 ms
(144 Hz). The window's monitor reported ~139–144 Hz while WMI listed the
RTX driving a 59 Hz 4K display. The likely cause is a second monitor that
was asleep or off: with no vblank, the driver doesn't wait. The user has
since confirmed a second (~144 Hz) monitor is attached, which fits.
Whatever the cause, a vsynced loop that stops being paced must not burn a
CPU core and the GPU. So, in vsync mode only:
- a frame that ends (after the acquire) in under half a refresh is
  "unpaced";
- after 3 unpaced frames in a row, the loop sleeps out the rest of the
  refresh (zone `platform::limit`, counter "vsync fallback limiter");
- the first frame vsync paces again switches it off.
- The refresh comes from winit's monitor (re-read when the window moves),
  falling back to 60 Hz.

Measured in the unpaced state: frames went from 1.0 ms to **7.2 ms**
(the monitor's 139 Hz), with the limiter active in 297 of 300 frames.
When vsync paces, the limiter never triggers: a paced frame always lasts
close to a refresh. `std::thread::sleep` uses a high-resolution timer on
Windows (Rust 1.75+), accurate enough for a hidden window. Unit and
randomized tests cover the decision (`pace` in kiln-platform).

**Not done (deliberately):**
- `focus_window()` on open: Windows blocks a program started in the
  background from taking focus, so it did nothing here.
- Device-lost recovery and the policy for runtime errors: Phase 6, as
  ARCHITECTURE.md says.

---

## D36. Phase 4 measurements

*2026-12-08.* Windows numbers are native `.exe`s on the RTX 5070 Ti
(driver 621.40 Vulkan / 32.0.16.2140 DX12); Linux numbers are WSL2 with
llvmpipe.

**Draw submission** (`cargo bench -p kiln-render`, D21's test rewritten:
10,000 triangles, 1920×1080 offscreen, CPU time to record and submit, p50
of 300 frames, two runs on Windows):

| Way of drawing | Windows Vulkan | Windows DX12 | Linux llvmpipe | D21 (research) |
|---|---|---|---|---|
| One draw per triangle | 1,147–1,162 µs (0.115 µs/draw) | 1,823–1,887 µs (0.185) | 1,292 µs | 1.12–1.31 ms / 1.76–1.87 ms |
| Render bundle | 291 µs | 252–262 µs | 636 µs | 0.29 / 0.25 ms |
| One instanced draw (raw wgpu) | 14.5 µs | 18.5 µs | 38 µs | 14 / 18 µs |
| **kiln `TriangleRenderer::draw`** (instanced, + 320 KB upload) | **30–32 µs** | **43 µs** | 50 µs | |
| wgpu allocations per frame (per-draw / bundle / instanced / kiln) | 80 / 39 / 43 / 57 | 73 / 32 / 36 / 50 | 80 / 39 / 43 / 57 | |

The research numbers hold. kiln's renderer adds the per-frame upload of
every instance (`queue.write_buffer`) to the raw instanced draw: about
16–25 µs for 10,000 triangles.

**The sandbox at vsync** (Windows, Vulkan, 1280×720, 4,096 triangles,
fake work on, 600 frames, `fast`): p50 frame **16.67 ms** (60.0 fps), p99
17.35–19.3 ms. In the frame: update 0.85 ms, render 0.13 ms (encode 56 µs,
submit 57 µs), present 67 µs, then **`platform::acquire` waits 14.0 ms**:
the vsync wait falls between frames, as D25 designed. Input age (frame
start to present) is about 1.1 ms, almost all of it the fake work.

**Uncapped** (`KILN_UNCAPPED=1`, `Immediate`): about 1,100 fps.

**`fast` against `release`** (uncapped p50 frame, two runs each): `fast`
0.903 and 0.922 ms, `release` 0.887 and 0.953 ms: **no measurable
difference** in this program. The heavy work (a sort, wgpu) is in
dependencies, which both profiles optimize fully. Keep `fast` for
everyday runs; record numbers from `release`.

**Edit-to-run** (D28: rebuild the sandbox after a one-line edit, best of
3; launch excluded):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.39 s | 0.37 s | 0.39 s | 0.41 s | 2 s |
| Engine (`crates/render/src/triangles.rs`) | 0.56 s | 0.54 s | 0.50 s | 0.54 s | 5 s |

The Windows cross-link (llvm-mingw's lld), which D28 left unmeasured,
costs no more than Linux's.

**WSL2:**
- Vulkan through WSLg (Wayland, llvmpipe): runs and is paced at 60 Hz
  (p50 16.2 ms); 0 kiln allocations.
- OpenGL on the RTX (`GALLIUM_DRIVER=d3d12
  MESA_D3D12_DEFAULT_ADAPTER_NAME=NVIDIA WGPU_BACKEND=gl`): fails on
  Wayland (wgpu can't create the EGL surface, as D23 found); **runs under
  X11** (`WAYLAND_DISPLAY` unset) once `libxkbcommon-x11-0` and
  `libxcb-xkb1` are installed, at 2.5 ms per frame with no vsync (RDP, as
  D23 found).

**Startup:** the first frame lasts 0.5–0.8 s, from opening the window and
the GPU to the first present (`worst` in the sandbox's frame stats).

---

## D37. 2D drawing: one instance format, one pipeline, one draw

*2026-12-08, Phase 5 research.* Extends D21 (batch draws) to 2D.

**Question:** how should rects, lines and text reach the GPU? One format
or several, lines as the GPU's line primitive or as quads, colours as
bytes or floats, and how to upload them?

**Evidence:** a scratch benchmark drew into a 1920×1080 `Rgba8UnormSrgb`
target. Each frame turns a command list into instances, uploads them,
records and submits; then it waits for the GPU (not timed). "CPU" is that
work; "GPU" is the render pass's own time from timestamp queries (D41).
p50 of 300 frames after 30 warm-up, three runs (the spread is shown).
Native Windows on the RTX 5070 Ti:

| Case (formats below) | CPU Vulkan | CPU DX12 | GPU (both) |
|---|---|---|---|
| 10k rects 16×16, `fat48` (f32 colour) | 55–59 µs | 69–76 µs | 34.4 µs |
| 10k rects, `packed28` (u8 colour) | 43–49 µs | 58–65 µs | 34.4 µs |
| 10k rects, **`seg32`** (u8 colour) | 48–52 µs | 63–70 µs | 34.5 µs |
| 10k rects, `seg32`, no texture sample | 49 µs | 63 µs | 34.1 µs |
| 10k rects, `seg44` (f32 colour) | 57–62 µs | 72–74 µs | 34.5 µs |
| 10k lines ~28 px, `LineList` primitive (1 px, no AA) | 43 µs | 58 µs | 10.4–10.8 µs |
| 10k lines, `seg32` quads 1 px | 48 µs | 64 µs | 12.0–12.6 µs |
| 10k lines, `seg32` quads 3 px | 50 µs | 64 µs | 14.9–15.4 µs |
| 5k glyphs 16×16, `seg32` | 43 µs | 58 µs | 13.8 µs |
| **Phase 5 load** (10k rects + 10k lines + 5k glyphs), `seg32`, one draw, `write_buffer` | 96–99 µs | 113–115 µs | 52.1 µs |
| same, **`StagingBelt` upload** | 95–96 µs | **105 µs** | 52.1 µs |
| same, `seg44` (f32 colour) | 118–120 µs | 134–136 µs | 52.3 µs |
| same, `packed28` + `LineList`, two pipelines | 93–95 µs | 110 µs | 50.4 µs |

Formats: `fat48` = position, size, uv (all f32), colour f32×4: 48 bytes.
`packed28` = position, size (f32), uv `Unorm16x4`, colour `Unorm8x4`.
`seg32` = endpoints `a`, `b`, half-width (f32), uv `Unorm16x4`, colour
`Unorm8x4`: 32 bytes. `seg44` = `seg32` with an f32×4 colour. llvmpipe
(WSL2) ran every case too, but it rasterizes on the CPU (5–14 ms of "GPU"
per case), so its numbers don't decide anything.

**What the numbers say:**
- **The GPU side doesn't care** about the format, the texture sample or
  the colour encoding: the cost is pixels. All of Phase 5's load is
  52 µs of GPU time, 0.3% of a 60 Hz frame.
- **CPU cost is bytes.** f32 colours cost 20 µs more per 25k instances
  than u8 colours on both APIs (`seg44` against `seg32`). `packed28` is
  4 µs per 10k cheaper than `seg32`, but can't draw a line.
- **The `LineList` primitive** is 1.8 µs (GPU) cheaper per 10k lines than
  quads, but it is always 1 pixel wide, has no anti-aliasing, and its
  exact pixels are left to each driver (WebGPU §23.2.5.2). The two-pipeline
  version is 2–5 µs faster on the CPU, but then every line draws over
  (or under) every rect, whatever order the game drew them in. Keeping
  order would mean a new draw at every switch between lines and rects.
- **`StagingBelt`** (wgpu's reusable staging buffers) is 9–10 µs faster
  than `queue.write_buffer` on DX12 in every run, and ties on Vulkan.
  `write_buffer` makes a new staging buffer each call (its docs say so).

**What others do** (research summary): egui and Dear ImGui send 20-byte
vertices with u8 colours; glyphon sends 28-byte instances with u8
colours; Bevy UI sends 104-byte vertices with f32 colours. All keep
submission order as draw order and break a batch only when the texture
or clip changes; egui and ImGui keep a white texel in the font atlas so
solid shapes need no texture switch.

**Decision:**
- **Every 2D primitive is one 32-byte "segment" instance:** a quad from
  `a` to `b`, `half_width` either side, a uv rectangle (`Unorm16x4`) and
  a colour (`Unorm8x4`, sRGB bytes plus alpha; D38). A rect is a
  horizontal segment through its middle, a glyph is a rect with the font's
  uv, a line is a segment. Four vertices as a triangle strip, built in the
  vertex shader from `vertex_index`.
- **One pipeline, one instanced draw** for the whole 2D layer. The order
  the game draws in is the order on screen. Solid shapes sample a white
  texel in the font atlas, so text and shapes share a texture. When
  sprites arrive, a texture change will break the batch.
- **Lines are quads, never `LineList`:** any width, the same pixels on
  every API, and anti-aliased edges (the coverage is computed from the
  distance to the line's centre in the fragment shader; the build measures
  it). Rects stay hard-edged so integer rects stay pixel-exact.
- **Upload through `StagingBelt`**, made once and reused.
- **Coordinates are physical pixels, origin at the top-left, y down.**
  That is WebGPU's framebuffer convention, CSS's and every UI toolkit's.
  It differs from the world's +Y up (which still holds for 3D). Pixel
  centres sit at +0.5, so a rect with integer edges covers exactly its
  pixels on every API (D3D12's top-left rule and Vulkan's both agree
  there), and a headless test can check exact pixels. The window's DPI
  scale factor is passed to the game, which decides how big to draw (Dear
  ImGui does the same on Windows).
- **Alpha:** the API takes straight (ordinary) alpha. The shader outputs
  premultiplied colour and blends with `One, OneMinusSrcAlpha`, the
  form that stays correct when textures are filtered (sprites later) and
  that allows additive blending in the same pipeline. It costs nothing
  extra.
- **3D lines** (the wireframe cube; later debug draw) use the same idea
  with `vec3` endpoints: 32 bytes (`a`, `b`, width, colour), their own
  pipeline with the camera's view-projection matrix. Each endpoint is
  projected; if one is behind the near plane (`z > w` with D5's reversed
  depth) it is moved onto the plane in clip space before the perspective
  divide (Bevy gizmos' method); then the quad is widened in screen
  space, so the width is in pixels.

**Sources:** <https://gpuweb.github.io/gpuweb/#line-rasterization>;
<https://gpuweb.github.io/gpuweb/#coordinate-systems>;
<https://wwwtyro.net/2019/11/18/instanced-lines.html>;
<https://github.com/bevyengine/bevy/blob/main/crates/bevy_gizmos_render/src/lines.wesl>;
<https://github.com/emilk/egui/blob/main/crates/epaint/src/mesh.rs>;
<https://github.com/ocornut/imgui/blob/master/backends/imgui_impl_wgpu.cpp>;
<https://github.com/grovesNL/glyphon/blob/main/src/lib.rs>;
<https://learn.microsoft.com/en-us/windows/win32/direct3d11/d3d10-graphics-programming-guide-rasterizer-stage-rules>;
<https://docs.rs/wgpu/31.0.1/wgpu/struct.Queue.html#method.write_buffer_with>.

---

## D38. Colour types: `Color` gains alpha, `LinearRgba` joins it

*2026-12-08, Phase 5 research.* Carries out D14's plan.

**Question:** what colour do the 2D calls take, and how does kiln convert
between sRGB bytes and linear floats when `powf` is banned (D30)?

**Evidence** (Linux, 1M random values, best of 7; exactness checked
against an f64 reference over **every** f32 from 0 to 1, 1.07 billion
values):

| Conversion | Method | ns each | Wrong results |
|---|---|---|---|
| sRGB u8 → linear f32 | `powf` | 2.85 | |
| | **256-entry table** | **0.20** | 0 of 256 |
| linear f32 → sRGB u8 | f32 `powf` and round | 3.11 | **218** |
| | **binary search over 255 thresholds** | **1.70** | **0** |
| | bucketed table (exponent + 3 mantissa bits, then step) | 12.9 | 0 |
| f32 → u8 unorm (no sRGB) | `x * 255 + 0.5` | 0.38 | |

The thresholds are the linear values halfway between neighbouring sRGB
bytes, each stored as the smallest f32 at or above the exact value, so
the search returns the correctly rounded byte. The bucketed version loses
to its unpredictable loop. ryg's table method (used by stb and the
`fast-srgb8` crate) is not exact: its error reaches 0.544 of a byte step.

**Decision:**
- **`Color` becomes sRGB bytes with alpha**, packed `0xAARRGGBB`.
  `Color::rgb` gives alpha 255; `Color::rgba`, `a()` and `with_alpha` are
  added. Nothing else uses `Color` yet. In memory (little-endian) it is
  the bytes B, G, R, A, which the 2D shader reads as `Unorm8x4` and
  swizzles. This is what the 2D calls take: a game passes colours
  straight through, with no conversion per instance (D37: f32 colours cost
  20 µs per 25k instances).
- **`LinearRgba { r, g, b, a: f32 }`** joins kiln-math, for maths on
  colour (blends, fades, lighting). The name follows bevy_color
  (`LinearRgba`), the most used Rust colour type. Conversions:
  `LinearRgba::from(Color)` via the table, `LinearRgba::to_color()` via
  the binary search. Both exact, and deterministic, since they use only
  comparisons and table reads.
- **The tables are constants in the source** (256 + 255 f32 bit
  patterns). A test regenerates them with f64 maths and checks every
  entry; generating them at run time would need `powf`.
- The shader decodes sRGB bytes to linear with its own `pow`. GPU maths
  doesn't need to be deterministic (D6 covers the simulation, not the
  pixels).

**Sources:** <https://gist.github.com/rygorous/2203834>;
<https://docs.rs/bevy_color>; <https://docs.rs/fast-srgb8>.

---

## D39. Text: Spleen 5×8 as the built-in bitmap font

*2026-12-08, Phase 5 research.*

**Candidates**, rendered side by side at 3× and compared by eye:
- **font8x8** (dhepper): 8×8, the bold IBM VGA look. Its header says
  "Public Domain", derived from Marcel Sondaar's data and "IBM (public
  domain VGA fonts)". There is no licence file, and the IBM origin makes
  "public domain" a claim rather than a grant.
- **Spleen 5×8** (Frederic Cambus): 5×8 glyphs on a 6-pixel advance.
  BSD-2-Clause, actively maintained. A third more characters fit on a line,
  and its zero is slashed, which helps in an overlay full of numbers.

**Decision:**
- **Spleen 5×8**, characters 32–126 (all of printable ASCII). Its
  BSD-2-Clause licence only asks that its copyright notice travel with it:
  the notice goes in the font's source file and in a `THIRD-PARTY.md` at
  the root. That is clean if kiln goes public.
- The font is a `const` array of 95 × 8 bytes in kiln-render, converted
  once from Spleen's BDF file (the conversion script is in the commit
  message, not the repo). At startup it becomes a 128×64 `R8Unorm` atlas
  with an all-white cell for solid shapes (D37).
- Text is drawn at whole-number scales (1×, 2×, 3×…), so pixels stay
  sharp. The sampler uses nearest filtering.

**Later (Phase 18, real fonts):** shaping and layout, a rasterizer, and a
glyph cache in an atlas with least-recently-used eviction. UI text is
usually rasterized as coverage at the exact pixel size; SDF/MSDF is for
text that scales or sits in 3D. The Rust options moved recently: egui uses
skrifa + vello_cpu, Bevy parley + swash, glyphon cosmic-text. D32 keeps
font *importers* in the baker, so Phase 18 must decide whether glyphs are
baked ahead or rasterized at run time.

**Sources:** <https://github.com/fcambus/spleen>;
<https://github.com/dhepper/font8x8>;
<https://faultlore.com/blah/text-hates-you/>.

---

## D40. Shaders are files, reloaded by polling

*2026-12-08, Phase 5 research.* Carries out D28 (shader edits need no
Rust build).

**Evidence** (native Windows `.exe` unless noted):

| Measurement | Result |
|---|---|
| `notify` (ReadDirectoryChangesW) watching a WSL folder from the Windows `.exe`; the file appended to from WSL | **0 events** in 8 s; the modification time did change |
| the same, saved by writing a copy and renaming it over (how many editors save) | **0 events** |
| `notify` (inotify), Linux program, same edit | 3 events, at once |
| `metadata().modified()` per file, Windows `.exe` reading `\\wsl.localhost\…` | **1,075 µs** |
| the same on `C:\` | 16 µs |
| the same on Linux | 0.9 µs |
| `read_to_string` of a 4 KB file over `\\wsl.localhost` / `C:\` / Linux | 4,049 / 23 / 3.3 µs |
| naga parse + validate, 87-line shader (no GPU) | 240 µs |
| `create_shader_module` | 0.3 ms (both APIs) |
| `create_render_pipeline` (new source each time) | **9.2 ms** Vulkan, **11.3 ms** DX12 (NVIDIA compiles here); 0.5 ms llvmpipe |
| a broken shader inside `push_error_scope(Validation)` | caught in 0.5 ms, no panic |

A wgpu error caught by the scope only says "parsing error";
`ShaderModule::get_compilation_info()` has the real message with line and
column, and naga's own error prints the line with the mistake underlined.

**Decision:**
- **Shaders are `.wgsl` files** in each crate's `shaders/` folder, always
  built into the program with `include_str!`, so a shipped game reads no
  files.
- **Hot reload in development polls modification times on a background
  thread**, every 250 ms. No `notify`: it never sees an edit made in WSL
  while the game runs on Windows, which is kiln's everyday setup (D23).
  The poll costs ~1 ms per file there, which is why it can't run on the
  frame thread.
- When a file changes, the frame thread rebuilds that pipeline inside an
  error scope. On an error it **keeps the old pipeline** and prints the
  compilation message with file and line, so a typo never crashes the
  game. A rebuild costs ~10 ms on NVIDIA: a one-frame hitch, only when a
  file changes.
- **Finding the files:** the source path is known at build time
  (`CARGO_MANIFEST_DIR`). A Windows `.exe` built in WSL reaches the same
  folder as `\\wsl.localhost\<distro>\…`, with the distro name passed in
  by `scripts/win-runner.sh` (`WSL_DISTRO_NAME`). If the folder isn't
  there (a shipped build on another machine), reloading switches itself
  off.
- **`cargo test` checks every `.wgsl` file in the repository** with naga
  (parse plus validation, no GPU needed, so it runs everywhere). The GPU
  test also builds every pipeline.

**Sources:** <https://github.com/notify-rs/notify/blob/main/notify/src/lib.rs>
(WSL2 cross-filesystem events "may not be produced");
<https://github.com/bevyengine/bevy/blob/main/crates/bevy_asset/src/io/file/file_watcher.rs>;
<https://docs.rs/wgpu/31.0.1/wgpu/struct.Device.html#method.push_error_scope>.

---

## D41. GPU timing: timestamps per pass, a GPU track in the trace

*2026-12-08, Phase 5 research.*

**Evidence:**
- **Support:** `TIMESTAMP_QUERY`, `TIMESTAMP_QUERY_INSIDE_ENCODERS` and
  `_INSIDE_PASSES` are all available on the RTX (Vulkan and DX12) and on
  llvmpipe. The timestamp period is 1 ns on all three.
- **Cost** (4 render passes per frame, a timestamp at the start and end
  of each, resolved and read back through a ring of 3 buffers mapped with
  `map_buffer_on_submit`, never waiting; p50 of 1,800 frames, two runs
  each): **+1.8 µs** CPU per frame on Vulkan (21.9 → 23.7 µs; the very
  first run was still warming up), **+8.1–9.0 µs** on DX12 (29.6 →
  37.7–38.6 µs). 1,997 of 2,000 frames were read back.
- **Matching the GPU clock to the CPU's:** wgpu's
  `Adapter::get_presentation_timestamp` returned an invalid value on
  Windows Vulkan (it reads a CPU clock; it doesn't calibrate). Calibrated
  timestamps (`VK_KHR_calibrated_timestamps`,
  `ID3D12CommandQueue::GetClockCalibration`) are only reachable through
  wgpu's `unsafe` `as_hal`, which kiln denies. A manual sync works: write
  a timestamp, wait, read it, and it must lie between the CPU times
  before submit and after the wait. Taking the tightest of 20 such
  windows pins the offset to **±25 µs**. Repeated every 2 s, the offset
  **drifted 13 µs per second** (13 ppm) on both APIs.

**Decision:**
- **Timestamps at the start and end of each render pass**
  (`timestamp_writes`, the portable feature). Use them when the adapter
  has `TIMESTAMP_QUERY`, and skip GPU timing when it doesn't.
- **A ring of 3 readback buffers; never wait.** A frame's GPU times
  arrive 1–2 frames later.
- **Each frame's GPU time becomes trace counters** ("gpu µs" per pass
  and for the frame), and **slices on a "GPU" track** in the Perfetto
  export, so GPU work shows up under the CPU frame that submitted it.
  Times are converted to kiln-trace's clock before writing (plain
  timestamps on a separate track; no custom Perfetto clock needed).
- **The offset:** measured once at startup (20 round trips, about 1 ms),
  then corrected every frame by one fact: a pass can't start before it
  was submitted. That correction keeps up with the 13 ppm drift without
  ever waiting for the GPU. Durations are exact either way (one clock).
  The build checks the placement against real traces.

**Sources:** <https://github.com/Wumpf/wgpu-profiler>;
<https://docs.rs/wgpu/31.0.1/wgpu/struct.Features.html>;
<https://perfetto.dev/docs/reference/synthetic-track-event>;
<https://docs.vulkan.org/features/latest/features/proposals/VK_EXT_calibrated_timestamps.html>;
<https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12commandqueue-getclockcalibration>.


**Amended (D90, R12):** the start-up sync was not built in Phase 5; it is now, and the per-frame minimum takes only frames that found the GPU idle.

---

## D42. Phase 5's 2D renderer, 3D lines, hot reload and GPU timer, as built

*2026-12-08, Phase 5 build.* Carries out D37–D41.

**A frame is a `FrameEncoder`, and renderers draw into a `Pass`.** Phase
4's `TriangleRenderer::draw` cleared, recorded and submitted by itself.
Two passes (scene, overlay) and several renderers per frame need one
submission, so:
- `FrameEncoder::new(gpu, timer)` starts the frame; `frame.pass(target,
  clear, name)` starts a render pass (clear to a `LinearRgba`, or `None`
  to keep what is there); `frame.submit()` submits everything at once.
- Each renderer's `draw(&mut pass, ...)` records into the pass. Uploads
  go into a separate *upload* encoder, submitted ahead of the passes in
  the same `queue.submit`, so every draw sees its data.
- Every renderer keeps one reused buffer per kind of data (instances,
  uniforms), filled front to back within a frame, so two draws from one
  renderer in one frame don't overwrite each other. It grows to the next
  power of two when needed. Uniforms use dynamic offsets (one bind group).
- `Pass` and `FrameEncoder` wrap wgpu privately: no wgpu type is public
  (D35).

**Staging belts: one per frame being built, from a pool.** D37 said "one
reused `StagingBelt`". The build first shared one belt across the `Gpu`
behind a mutex. The GPU tests, which run in parallel on one `Gpu`, then
failed with "staging buffer is still mapped": a belt serves **one command
encoder at a time**. When two frames' uploads share a belt chunk, the
first frame's submit recalls the chunk and maps it again while the second
frame, not yet submitted, still copies from it. Now the `Gpu` keeps a pool;
each `FrameEncoder` takes a belt and returns it on submit. A single render
thread reuses the same belt every frame (no allocation); frames built on
several threads at once each get their own. A test builds frames on four
threads at once.

**`Canvas` / `CanvasRenderer`** (D37, D39): `rect`, `rect_outline`,
`line` (anti-aliased, any width), `text(pos, scale, color, str) -> end`,
`Canvas::text_size`. Physical pixels, top-left, y down. Integer text
scales keep glyphs crisp. `Canvas` is plain data (a `Vec` of 32-byte
quads) with no GPU in it, so games build it without wgpu.

**`Lines3d` / `LineRenderer`** (D37): `line`, `aabb`, `cube(&transform)`;
widths in pixels. Clipped at the near plane in clip space. No depth test
until Phase 10 adds a depth buffer.

**Hot reload** (D40): `shader_file!("x.wgsl")` embeds the file and
records where it was at build time. If that path is reachable (directly,
or as `\\wsl.localhost\<WSL_DISTRO_NAME>\...` from a Windows `.exe`), one
background thread polls every watched file every 250 ms. Renderers check
an atomic counter at each `draw` (no lock, no allocation when nothing
changed), then rebuild their pipeline inside wgpu error scopes. On error
they keep the old pipeline and print the compiler's message with file,
line and column. `KILN_SHADER_RELOAD=0` turns it off. The watcher's
allocations go in a new `kiln-alloc` scope, **`Scope::Dev`** (development
tools a shipped game doesn't run), so the zero-allocation rule for
`Scope::Kiln` still holds.

**GPU timer** (D41): `GpuTimer::new(gpu)`, passed to `FrameEncoder::new`.
It times every pass (up to `MAX_TIMED_PASSES` = 16). `last_frame_us()`
returns the latest frame's GPU time; zones go on the trace's "GPU" track.
GPU ticks are mapped to trace ticks without D41's separate startup sync:
the gap between the clocks is the smallest "first pass start minus
submit" over the last 64 frames (a pass can't start before its submit).
A rolling minimum follows drift (13 µs/s, D41) by itself.
**A bug found by running the sandbox:** when the GPU fell more than three
frames behind, the frame that found its slot still busy went untimed, but
it also cleared that slot's pass count. When the old results arrived they
were read as zero passes (an index underflow and a panic). Fixed: a busy
slot is left alone. A test now submits bursts of frames without waiting;
it fails without the fix on Windows. llvmpipe keeps up with the CPU, so
it never hits the case on Linux.

**Other changes:**
- `kiln_platform::Frame` gains `scale_factor` (the window's DPI scale). The
  sandbox sizes its overlay text by it.
- The platform reports a "dev allocs per frame" counter.
- `scripts/win-runner.sh` forwards `WSL_DISTRO_NAME` and
  `KILN_SHADER_RELOAD`.
- The zero-allocation test's "wgpu's allocations are steady" check was
  `max - min <= 2`. With the GPU timer and three renderers, Windows showed
  103 allocations every frame, plus one extra every 31 frames and a
  one-off 107 at frame 30: wgpu's own housekeeping. The check now compares
  the median of the run's first and second halves (growth means a leak)
  and allows at most 5% of frames more than 2 off the median.
- Tests: exact pixels for rects and text at scales 1 and 3; line
  coverage across and at the ends; draw order across kinds; linear-space
  alpha; several draws and passes in one frame, with a buffer growing
  mid-frame; 3D projection and near-plane clipping; the timer;
  multithreaded frames; every `.wgsl` in the workspace validated by naga
  (a broken file fails with its line); the watcher picking up an edit; a
  broken shader reported, not panicked.

---

## D43. Phase 5 measurements

*2026-12-08.* Windows: native `.exe`, RTX 5070 Ti (driver 621.40 Vulkan,
32.0.16.2140 DX12). Linux: WSL2, llvmpipe. `cargo bench -p kiln-render`,
1920×1080 offscreen, p50 of 300 frames after 30 warm-up frames. "Fill" is
the game's side (recording the `Canvas`, including the benchmark's random
numbers). "Draw" is kiln's CPU side (upload, record, submit). "GPU" is the
`GpuTimer`'s reading.

| Load | Fill | Draw, Vulkan | Draw, DX12 | GPU, Vulkan | GPU, DX12 | GPU, llvmpipe |
|---|---|---|---|---|---|---|
| 10,000 rects 16×16 | 23 µs | 36–53 µs | 49–115 µs | 28.5 µs | 27.9 µs | 5.8 ms |
| 10,000 lines ~28 px, 1 px wide | 46 µs | 36–44 µs | 50–115 µs | 13.0 µs | 12.6 µs | 4.8 ms |
| 5,000 glyphs at 2× | 7–8 µs | 30–76 µs | 42–109 µs | 7.4 µs | 6.9 µs | 2.7 ms |
| All three (25,000 quads) | 76 µs | 52–100 µs | 76–132 µs | **39.6 µs** | **39.1 µs** | 15.7 ms |
| 10,000 3D lines, 1.5 px | 69 µs | 37–44 µs | 46–61 µs | 31.2 µs | 30.6 µs | 8.0 ms |
| Phase 4: `TriangleRenderer`, 10,000 | | 33–35 µs | 41–49 µs | | | |

wgpu allocations per frame: 85 (Vulkan), 78 (DX12), the same for every
load. kiln: 0. The ranges are the p50s of five runs per API, three
before the belt pool (D42) and two after. The pool changed nothing
measurable.

- **GPU time beats D37's estimate**: the full load takes 39 µs (research
  measured 52 µs for a similar load), about 0.25% of a 60 Hz frame. DX12
  and Vulkan agree on the GPU.
- **CPU "draw" time varies between runs**, and a scene tends to stay at
  one level for all its 300 frames. Vulkan runs 30–100 µs, DX12 41–132 µs:
  bimodal, with levels near 50 and 110 µs. It doesn't follow the amount of
  data. The CPU's cores are all the same kind (not P- and E-cores). Each
  frame ends by sleeping until the GPU is done, as a real game does at
  vsync, so the slower level may simply be a cold core. **Open question**
  for a later phase. Vulkan, wgpu's default on Windows, is the steadier
  API here.
- **Fill costs 2–7 ns per primitive**, most of it the benchmark's random
  numbers.

**The sandbox** (Windows, Vulkan, 1280×720, release, 144 Hz monitor,
3,000 frames): p50 frame 7.24 ms, p99 7.74 ms (vsync at 144 Hz). In the
frame: building the scene 0.3 µs, the overlay 3.0 µs (a few hundred quads),
recording triangles / 3D lines / canvas 6.6 / 0.7 / 1.3 µs, submit 97 µs.
GPU: scene pass 16.5 µs, overlay pass 8.4 µs (averages over 2,997 frames,
from the Perfetto export). Allocations per frame: kiln 0, wgpu 141–160
(three renderers, two passes, timestamps), winit 0.

**The GPU track** (checked with `trace_processor_shell` v59.1): 2,997 scene
and 2,997 overlay passes in 3,000 frames (the last three never read back).
Every pass starts after its frame's submit began, on average 54 µs later.

**Hot reload on Windows** (the `.exe` watching WSL files): an edit to
`canvas.wgsl` while the sandbox ran printed `kiln: reloaded canvas.wgsl`.
A broken edit printed the compiler error (`canvas.wgsl:94:29 ... unknown
identifier`) and the sandbox kept drawing with the old shader. Restoring
the file reloaded it again. The frame that rebuilds a pipeline was the
run's worst: 12.1 ms. Edit-to-screen is the polling period (≤ 250 ms) plus
that frame.

**Zero allocations, end to end** (`games/sandbox/tests/zero_alloc.rs`, 200
frames): kiln 0 on llvmpipe, Vulkan and DX12; wgpu's typical count 103
(llvmpipe), 103 (Vulkan), 92 (DX12).

**Edit-to-run** (D28; rebuild the sandbox after a one-line edit, best of
3; launch excluded):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.39 s | 0.37 s | 0.39 s | 0.37 s | 2 s |
| Engine (`crates/render/src/canvas.rs`) | 0.57 s | 0.55 s | 0.55 s | 0.52 s | 5 s |
| Shader (`*.wgsl`, no build) | ≤ 0.25 s + one frame | | ≤ 0.25 s + one frame | | |

Unchanged from Phase 4: the new renderer code costs nothing measurable to
rebuild.

---

## D44. The engine calls the game through `dyn Game`

*2026-12-08, Phase 6 research.* Checks the rule D28 set in advance.

**Question:** should the loop take the game as `&mut dyn Game` (one
compiled copy of the loop, in the engine) or as `run<G: Game>` (a copy
compiled into each game)? D28 expected `dyn` to make game edits rebuild
faster.

**Evidence:**
- **Rebuild after a one-line game edit** (`games/sandbox/src/lib.rs`, the
  range of 4 rebuilds after a warm-up build): the real `kiln-platform::run` as it is (`&mut dyn
  FrameHandler`) against a copy made generic over the handler, which
  compiles winit's whole event loop and kiln's frame code into the
  sandbox:

  | Variant | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` |
  |---|---|---|---|---|
  | `dyn` | 0.51–0.58 s | 0.55–0.57 s | 0.55–0.56 s | 0.55–0.56 s |
  | generic | 0.50–0.51 s | 0.55–0.59 s | 0.53–0.54 s | 0.56–0.58 s |

- **Calling cost** (release, `target-cpu=native`, 10⁸ frames of one
  `update` and one `render` call that can't be inlined): `dyn` **1.64
  ns** per frame, generic 1.63–1.65 ns. The indirect call is always
  correctly predicted.

**Decision:** **`dyn Game`.** Neither speed nor rebuild time picks a side
at this size: D28's expected saving didn't show up, because winit's own
loop is already behind a `dyn` inside winit. `dyn` wins on everything
else: the engine's types and error messages stay free of a game type
parameter, and it is the only shape that allows loading the game as a
dynamic library later, for hot reload of game code (ROADMAP "Beyond").
Edit-to-run stays a per-phase measurement (D28): if a later phase grows
the engine's generic surface, re-check.

---

## D45. Fixed timestep: 60 ticks a second, exact counting, interpolation, at most 8 ticks a frame

*2026-12-08, Phase 6 research.*

**Evidence:** a replay of frame timings through each strategy (scratch
Python, the same arithmetic the loop will do). The 60 Hz series is the
real sandbox (2,060 frames from the Phase 5 Perfetto export, vsync on the
60 Hz monitor: 16.5–17 ms, with occasional 25 and 33 ms frames). The
others reuse that series' jitter around their own refresh period, with 1%
of frames missing a vsync. "Judder" is how far each frame's on-screen
step of game time differs from the time it is actually on screen: RMS,
and the share of frames off by more than 2 ms.

| Display | Strategy | Ticks/s | Ticks per frame (0 / 1 / 2 / 3+) | Judder RMS | Frames > 2 ms off |
|---|---|---|---|---|---|
| 60 Hz (measured) | no interpolation | 59.994 | 0 / 97 / 3 / 0 % | 2.65 ms | 2.5% |
| | **interpolation** | 59.994 | | **1.17 ms** | 1.9% |
| | interpolation + vsync snapping | 59.938 | | 1.17 ms | 1.9% |
| 144 Hz | no interpolation | 59.994 | 58 / 42 / 0 / 0 % | 8.20 ms | **100%** |
| | **interpolation** | 59.994 | | **0.28 ms** | 0% |
| 120 Hz | no interpolation | 59.985 | 50 / 50 / 0 / 0 % | 8.30 ms | 99% |
| | **interpolation** | 59.985 | | **0.29 ms** | 0% |
| 30 Hz | no interpolation | 59.998 | 0 / 0 / 98 / 2 % | 1.54 ms | 0.9% |
| | **interpolation** | 59.998 | | **0.28 ms** | 0% |
| uncapped (0.3–3 ms) | no interpolation | 59.991 | 90 / 10 / 0 / 0 % | 4.91 ms | 41% |
| | **interpolation** | 59.991 | | **0.00 ms** | 0% |

(At 60 Hz the frames still off by 2 ms are the missed vsyncs themselves.)

**The spiral of death** (each tick costs `c` of CPU, render 2 ms, 60 Hz
vsync, 600 frames):

| Tick cost | No cap | Cap 4 | **Cap 8** | Cap 15 |
|---|---|---|---|---|
| 5 or 14 ms | fine | fine | fine | fine |
| 20 ms (more than a tick) | runaway: a 31 s frame by frame 33 | worst frame 83 ms, game at 80% speed | 167 ms, 80% | 317 ms, 79% |
| 40 ms | runaway by frame 8 | 167 ms, 40% | 333 ms, 40% | 617 ms, 41% |

**Other engines:** Godot 60 ticks/s, at most 8 per frame; Unity 50/s
(`fixedDeltaTime` 0.02), at most 1/3 s of catch-up; Bevy 64/s, at most
250 ms; Fiedler clamps a frame to 0.25 s.

**Decision:**
- **60 ticks a second by default**, as a setting (`ticks_per_second`).
  It matches the common 60 Hz display exactly (97% of frames run one
  tick), and interpolation makes every other rate smooth.
- **Exact counting with integers.** The loop keeps the leftover time in
  nanoseconds × the tick rate, a `u64`, and runs a tick each time it
  passes 10⁹. No rounding, no drift: 60/s means exactly 60/s, at any
  frame rate. The game always sees `dt = 1/60` as a constant `f32`.
- **Interpolation, always on.** `RenderCtx` carries `alpha` (0 to 1), how
  far real time has gone into the next tick. A game draws moving things
  at `previous.lerp(current, alpha)`, so it keeps the previous tick's
  value of anything that moves (for the sandbox's flying camera: position,
  yaw and pitch). It cuts judder from 8 ms to under 0.3 ms on 120 and
  144 Hz screens.
- **The price: drawing shows the world one tick (16.7 ms) behind the
  newest simulated state**, always exactly one tick, since what is drawn
  is `ticks − 1 + alpha` ticks in. A game that needs less (a mouse-look
  camera) can raise the tick rate (120/s halves it), or move things that
  only affect the view (not the simulation) in `render`, which also gets
  the input state and the frame's real `dt`. Record and replay (Phase 8)
  only covers `update`.
- **At most 8 ticks per frame** (Godot's number), as a setting. Time owed
  beyond that is dropped and counted (a "ticks dropped" counter), so a
  game whose ticks are too slow runs slower instead of freezing, and a
  long stall (a debugger break, a window dragged on Windows, a slow
  Wayland frame: D46) costs at most 8 ticks of catch-up.
- **No vsync snapping** (Tyler Glaiel's method): it changed nothing with
  interpolation on (1.17 → 1.17 ms at 60 Hz, 0.28 → 0.27 ms at 144 Hz),
  and snapping to an assumed 60.000 Hz lost 0.06 ticks a second against
  the real clock. Frame time is read from `Instant` right after the
  acquire that waited for vsync, which is as close to the display's own
  rhythm as kiln can get without the `unsafe` presentation statistics.

**Sources:** Glenn Fiedler, "Fix Your Timestep!",
<https://gafferongames.com/post/fix_your_timestep/>; Tyler Glaiel's frame
timer, <https://github.com/TylerGlaiel/FrameTimingControl/blob/master/frame_timer.cpp>;
Godot `physics_ticks_per_second`, `max_physics_steps_per_frame`
(<https://github.com/godotengine/godot/blob/master/doc/classes/ProjectSettings.xml>);
Unity, <https://docs.unity3d.com/Manual/time-handling-variations.html>;
Bevy `Time<Fixed>`, <https://docs.rs/bevy/latest/bevy/time/struct.Fixed.html>.

---

## D46. Failure policy for what happens mid-frame

*2026-12-08, Phase 6 research.* Fills the gap ARCHITECTURE.md left
("decided in Phase 6").

**Evidence:** a probe built into a scratch copy of the sandbox drove the
real window and renderers through each case: native Windows `.exe` on the
RTX (DX12 and Vulkan), and WSLg (Vulkan on llvmpipe).

| Case | Windows (DX12 / Vulkan) | WSLg (Wayland) |
|---|---|---|
| **Minimize** | `Resized(0×0)`, every acquire `Skipped`; frames keep coming every 20–23 ms (the 16 ms retry plus the timer's granularity); restore sends the real size and the next acquire is `Ready` | no resize at all; acquire keeps succeeding but each frame slows to ~115 ms (the compositor stops asking for frames); the program can't restore itself (Wayland has no "unminimize") |
| **Resize** (120 frames, a new size each) | one `Resized` per request; reconfigure + acquire **6.0 ms** p50 (p90 6.9, max 18) on DX12, **2.4 ms** p50 (p90 3.1, max 4.3) on Vulkan. Startup also resizes 2–5 times as the window settles (5–9 ms each) | |
| **Device destroyed** (`Device::destroy`, wgpu's way to test a loss) | the lost-device callback runs at once (`Destroyed`). The next frame **panicked** inside `StagingBelt` ("buffer has been destroyed") when the sandbox drew as usual | same |
| …recreated at the start of the next frame instead | **works**: drop the old surface and GPU (1–16 ms), new `Gpu` + `Surface` 130–136 ms, renderers rebuilt (`start` again) 47–79 ms: a **180–215 ms** hitch, then normal frames | 19 ms + 6 ms |
| …recreated while the old surface still existed | **panicked**: `Surface::configure: Invalid surface` (one swap chain per window) | |
| Cursor grab (`Confined`, `Locked`, `None`) | all `Ok` (8–80 µs) | all `Ok`; whether they do anything over RDP needs a hand test (wslg#376 says they don't) |

From wgpu 31's source: errors caused by a lost device are dropped (they
reach neither error scopes nor the error handler), but any other
uncaught wgpu error **panics** by default (`on_uncaptured_error`
replaces that). `Occluded` is only returned on Metal; `Timeout` means
skip and try again; `Outdated` and `Suboptimal` mean reconfigure; `Lost`
means recreate the surface.

**Decision (the policy):**
- **Resize:** a `Resized` event only records the new size. The surface is
  reconfigured once, at the start of the next frame, for the last size.
  At 2.4–6 ms a reconfigure, several in one frame (a drag on Windows,
  startup) would otherwise stack up.
- **Minimized or zero-size:** keep ticking, skip drawing. Frames are
  retried every 16 ms, so the simulation keeps real time (about one tick a
  frame) while costing almost no CPU. The game is told
  (`minimized`, `focused` in its context) and decides itself whether to
  pause. On Wayland the slowed frames are absorbed by D45's 8-tick cap.
- **Surface outdated, suboptimal or lost:** reconfigure, or recreate the
  surface (as Phase 4 already does); `Timeout`: skip this frame's drawing.
- **Device lost:** the lost-device callback sets a flag. **The frame loop
  checks it before anything touches the GPU.** If set: skip the frame's
  drawing, drop the surface and then the GPU, create both again, and call
  the game's renderer setup again, so every GPU object is rebuilt. If
  creating them fails, try again once a second, ticking meanwhile, and
  give up with an error after 10 s. One known gap: a loss that happens
  *during* a frame, after the check, can still panic inside wgpu's
  `StagingBelt`. Losses are rare and are normally noticed at submit or
  present, which is the end of the frame, so the next frame's check
  catches them.
- **Other wgpu errors** (validation errors: always a bug in kiln): panic
  in debug builds and tests, so they're found; in release builds, log the
  first few and keep running rather than crash a player's game.
- Tests: the probe's cases become tests. Minimize, resize and device loss
  through a hidden window and an offscreen GPU where possible, plus a
  `KILN_FRAMES` sandbox run that destroys the device mid-run.

**Sources:** <https://docs.rs/wgpu/31.0.1/wgpu/enum.CurrentSurfaceTexture.html>;
<https://docs.rs/wgpu/31.0.1/wgpu/struct.Device.html> (`set_device_lost_callback`,
`destroy`, `on_uncaptured_error`); <https://github.com/microsoft/wslg/issues/376>.

---

## D47. Input: the whole keyboard, the mouse, and actions

*2026-12-08, Phase 6 research.* Gamepads: D48.

**Evidence** (from winit 0.30.13's source, and the probe in D46):
- **Raw mouse motion on Windows** (`DeviceEvent::MouseMotion`) comes from
  Raw Input (`WM_INPUT`), before Windows' pointer acceleration: the right
  input for a mouse-look camera. **A winit bug:** it tests
  `usFlags & MOUSE_MOVE_RELATIVE == MOUSE_MOVE_RELATIVE`, and that flag is
  0, so the test always passes. A device that reports absolute positions
  (remote desktop, some VMs, pen tablets) then sends its 0–65,535
  coordinates as if they were movements. Each raw event also becomes
  three winit events (x, y, and both).
- **Cursor capture:** on Windows both `Locked` (winit clips the cursor to
  a 1×1 rectangle where it is) and `Confined` work (both returned `Ok`).
  X11 has only `Confined`; Wayland has both if the compositor offers
  pointer constraints; macOS only `Locked`. Neither hides the cursor:
  `set_cursor_visible(false)` does that.
- **Very fast mice** (4,000–8,000 reports a second) are known to slow
  winit's Windows loop badly (winit #3689, Bevy #12679; Godot fixed its
  own loop in 4.7.2 by reading raw input in batches). kiln can't change
  that inside winit, and it can't be measured without a hand on the
  mouse.
- **WSLg:** both grab modes return `Ok`, but wslg#376 (open) reports
  that the cursor is neither hidden nor locked, and RDP sends only
  absolute positions. WSLg stays a "quick look" (D23).

**Hand test on Windows** (later the same day, the user at the machine;
native `.exe`, release, vsync, a scratch copy of the sandbox logging every
0.5 s; "between frames" is the time winit spends delivering OS messages
from the end of one frame to the start of the next):

| What the user did | Raw motion | Cursor events | Between frames, average |
|---|---|---|---|
| Mouse still | 0 | 0 | 60–90 µs |
| Moving fast, cursor free | **930–1,006 /s** (a 1,000 Hz mouse) | 66–81 /s | **390–470 µs** |
| Moving fast, `Locked` + hidden | 910–999 /s | 0 | **110–150 µs** |
| Moving fast, `Confined` + hidden | 912–999 /s | 0 | 110–150 µs |
| Dragging the window by its title bar | | | 0.6–1.8 ms; 56–60 fps, worst frame 50 ms (crossing monitors) |
| Resizing by the corner | | 16–21 `Resized` per 0.5 s | **8–15 ms**; 31–40 fps |

- **Capture holds.** With `Locked`, the cursor position stayed fixed
  while ~1,000 raw movements a second arrived. With `Confined` plus a
  hidden cursor, winit parks it at the window's centre. The user saw no
  cursor and couldn't reach the taskbar or the other monitor.
- **Alt+Tab frees the cursor and stops raw motion** (raw motion is only
  delivered while the window has focus). Coming back locks it again; the
  cursor moved for up to ~0.5 s after returning, until the click landed.
- **Raw motion is cheap; the visible cursor isn't.** About 3 µs of winit
  time per raw report (three winit events each). The free cursor costs
  ~300 µs a frame more, although Windows reports it only ~70 times a
  second. At 8,000 Hz, captured, that is roughly 400 µs a frame at 60 Hz,
  170 µs at 144 Hz.
- **Dragging and resizing don't stop the loop.** Windows runs its own
  message loop meanwhile, but frames kept coming and the animation kept
  running (the user watched it). Resizing costs a frame rate of 31–40,
  because each `Resized` reconfigures the surface inside the event:
  D46's merged resize applies.
- Moving the window to the 144 Hz monitor ran at 144 fps and back to 60
  on return. No absolute-device garbage (`big` deltas) from a real mouse.
- winit allocated 0.0–0.2 times per frame throughout (`Scope::Platform`).

**Still untested:** capture under WSLg (both grab modes return `Ok`;
wslg#376 says nothing happens), and a mouse faster than 1,000 Hz.

**Decision:**
- **`Key` covers the whole keyboard** (letters, digits, F1–F12, modifiers,
  arrows, the editing keys, the keypad), by physical position like
  winit's `KeyCode` (W is where W is on a QWERTY keyboard, whatever the
  layout), still `#[repr(u8)]` in the 128-bit `KeySet`. Numbers are fixed
  once Phase 8 records them: new keys go at the end.
- **The mouse in `InputState`:** buttons (left, right, middle, back,
  forward) as a small bitset with down / pressed / released like keys;
  the cursor position in physical pixels; the scroll wheel; and **motion
  this tick** as an `f32` pair, summed from every event since the last
  tick.
- **Where motion comes from:** while the cursor is captured, raw motion
  (no acceleration, works at the screen's edge); otherwise the change in
  cursor position, which is also immune to the absolute-device bug above.
- **Capture is `Locked` with `Confined` as the fallback**, plus a hidden
  cursor. Losing focus releases it (and every held key, as now);
  clicking back in captures it again if the game asked for capture.
  The game asks through its context (`ctx.capture_mouse(true)`), never
  through winit.
- **Actions:** a game names its actions (a `u8` each, up to 64 per game,
  e.g. `const JUMP: Action = Action(0)`) and lists bindings: a key or a
  mouse button for a button action, a pair of keys for an axis. Each tick
  the bindings are evaluated into an `ActionSet` bitset plus axis values,
  so `is_down(JUMP)` is one bit test. Bindings are a `Vec` scanned
  in order: no hashing (D1), and a few dozen entries cost well under a
  microsecond a tick (measured in the build's benchmarks).

**Sources:** winit 0.30.13 `src/platform_impl/windows/event_loop.rs`
(`handle_raw_input`) and `window_state.rs`;
<https://docs.rs/winit/0.30.13/winit/window/enum.CursorGrabMode.html>;
<https://github.com/rust-windowing/winit/issues/3689>;
<https://github.com/bevyengine/bevy/issues/12679>;
<https://godotengine.org/article/fixing-high-polling-rate-mice-on-windows/>;
<https://learn.microsoft.com/windows/win32/api/winuser/ns-winuser-rawmouse>.


**Amended (D90, R2):** a key held while the window gets focus back is not a press: winit's synthetic presses are dropped, and so are Windows' auto-repeats of a key that isn't down. Releases on focus loss were already handled.

---

## D48. Gamepads wait for a later phase

*2026-12-08, Phase 6 research.* **The user chose keyboard (and mouse)
only for now**; no gamepad is attached to test with. What was found, so
the phase that takes gamepads up starts here:

- **gilrs 0.11.2** (gilrs-core 0.6.8, May 2026) is the usual crate.
  - **Linux:** it needs `pkg-config` and `libudev-dev` *to build*, with no
    feature to avoid them. Neither is installed in this WSL2, and
    installing needs `sudo`: as a Linux dependency it would break
    `cargo test --workspace` here. WSL2 can't see USB gamepads anyway.
  - **Windows:** its default backend (Windows.Gaming.Input) reads the
    pads on its own thread **every 8 ms** and hands events over a
    channel: up to 8 ms of extra input age, against the < 0.4 ms D25
    worked for. It also only reports while the window has focus.
- **The likely shape:** read Windows.Gaming.Input directly once per frame
  on the main thread (the `windows` crate's WinRT calls are safe Rust, so
  `unsafe` stays denied), in `kiln-platform`, with no extra thread or
  latency; on Linux, gilrs (or reading evdev directly) once a Linux build
  matters, after `libudev-dev` is installed.
- **Kept open now:** `InputState`'s layout and Phase 8's recording format
  must leave room for gamepad buttons and axes.

**Sources:** <https://docs.rs/gilrs/0.11.2/gilrs/>;
<https://gitlab.com/gilrs-project/gilrs> (README: libudev, WGI focus).

---

## D49. Phase 6's game loop, input and failure policy, as built

*2026-12-08, Phase 6 build.* Carries out D44–D48.

**The shape.** A game implements `Game` (`setup_gpu`, `update`,
`render`) and calls `kiln::run(config, &mut game)`. The platform owns
winit's loop and calls a `FrameHandler`; the runtime's `Runner` is that
handler and calls the game through `&mut dyn Game` (D44).

```text
platform  OS events → a fresh InputState per frame; a resize is only noted
platform  GPU lost? rebuild (D46). Resize noted? reconfigure once.
runtime   fold the frame's input into the ticks' input
runtime   clock.advance(dt) → 0..=8 ticks; each: actions.evaluate, game.update, end_tick
runtime   game.render(alpha) if there is a target
platform  present, acquire (the vsync wait), limiter, counters
```

**`kiln-input`** (D47):
- `Key`: 105 keys by physical position (letters, digits, F1–F12, the
  editing block, modifiers, punctuation, the keypad, Intl `\`), from one
  table that also gives `Key::ALL` and English names. The first five
  numbers (Escape and the arrows) are unchanged.
- `MouseButton` (left, right, middle, back, forward) in a `ButtonSet`;
  `InputState` adds mouse down / pressed / released, the cursor
  (`Option<Vec2>`, physical pixels), `motion` and `wheel` (notches).
  80 bytes, `Copy`.
- **Input arrives per frame and is folded per tick.** The platform fills
  a fresh `InputState` each frame; the runtime `accumulate`s it into the
  ticks' state (held keys and the cursor replaced; presses, releases,
  motion and wheel added). A press during a frame that runs no tick (144
  Hz, 60 ticks/s) is seen by the next tick, once. A property test checks
  that folding frames gives exactly what feeding every event straight in
  gives, over random events and 0–3 ticks a frame. `render` gets the
  frame's own input, for view-only things.
- **Actions:** `Action(u8)` (≤ 64) and `Axis(u8)` (≤ 8); `ActionMap`
  is a `Vec` of bindings (`bind(action, key or button)`,
  `bind_axis(axis, negative, positive)`), evaluated once per tick into an
  `ActionState` (three 64-bit sets and 8 axis values). An action is
  *pressed* when it goes from up to down or is tapped within a tick;
  pressing a second bound key while the first is held is not a new press.
  `axis_pair` gives a direction no longer than 1 (diagonals aren't
  faster).

**`kiln-render`:**
- `Camera`: position, yaw (positive turns left), pitch, `fov_y` (70°),
  `near`; `forward`, `right`, `up`, `view`, `proj`, `view_proj`, `lerp`
  (no angle wrapping, so interpolation never takes the long way round).
  Its view matrix matches `Mat4::look_to_rh` within 1e-4 over 1,000
  random cameras.
- `Gpu::is_lost()`: a flag the device-lost callback sets.
  `Gpu::simulate_loss()` destroys the device. **Finding:** wgpu calls the
  lost callback for a *destroyed* device only at a poll once its queue is
  empty (a real loss calls it at once). D46's probe polled an idle device;
  after a frame's submit the queue isn't empty, and once frames stop
  drawing nothing polls again, so the loss was never noticed (found by
  the window test). `simulate_loss` now waits for the queue.
- A wgpu error nothing caught panics in debug builds (a test checks it)
  and is printed, at most 10 times, in release (D46).
- The shader watcher drops files whose renderer is gone. Without that,
  each GPU rebuild added every shader file to the poll list again, at
  about 1 ms per file per poll on Windows (D40).

**`kiln-platform`** (D46, D47):
- `Frame`: `input` (since the last frame), `gpu: Option` (only `None`
  while a lost GPU is being rebuilt), `target: Option`, `window`
  (`WindowState`: size, scale factor, focused, minimized, mouse
  captured), `dt: Duration`, `index`, `allocs`; requests `quit`,
  `capture_mouse`, `request_size`, `set_minimized`. `Frame::headless`
  builds one by hand, so tests and benchmarks run the real `Runner` with
  no window.
- **Merged resizes:** `Resized` only stores the size; the next frame
  reconfigures once.
- **Lost GPU:** checked at each frame's start, before anything touches the
  GPU: drop the surface, then the GPU (`Gfx`'s field order), open both
  again, call `start` (the game's `setup_gpu`) again. Retried every
  second; `PlatformError::DeviceLost` after 10 s. Ticks keep running.
- **Wayland finding:** a frame that presents nothing (minimized, lost GPU)
  is retried, but winit on Wayland delivers `RedrawRequested` only after
  the compositor's "frame done", which never comes when nothing was
  presented. The loop then spun at 100% CPU and never drew again. Now
  `about_to_wait` runs paused retries itself (every 16 ms), and any
  requested redraw that hasn't arrived within 250 ms.
- **Mouse:** buttons, cursor, wheel (a touchpad's pixels count 40 to the
  notch). Capture is `Locked`, else `Confined`, plus a hidden cursor.
  Losing focus frees it and releases every key and button; the first
  click back captures it again and isn't passed to the game. Raw motion
  counts only while captured; otherwise motion is the cursor's movement
  (D47's absolute-device bug can't reach it).
- `WindowConfig::max_fps`: sleeps out the rest of a frame (`KILN_MAX_FPS`).
- The keyboard table is generated from `kiln-input`'s key list; a test
  checks every `Key` has exactly one winit `KeyCode`.

**`kiln-runtime`** (D45): `FixedClock` keeps the leftover in ns × rate
(`u64`), runs a tick per 10⁹, at most 8 a frame, and counts the rest as
dropped; `alpha` is the leftover over 10⁹. `Config` (window, ticks per
second, max ticks per frame, actions, max frames; `with_env` reads
`KILN_FRAMES`, `KILN_UNCAPPED`, `KILN_MAX_FPS`). `UpdateCtx`: tick input,
actions, `dt = 1/60`, tick number, window, `quit`, `capture_mouse`.
`RenderCtx`: GPU, target, `alpha`, real `dt`, frame input, window, frame
number, ticks, allocations. `run` returns ticks run and dropped and the
time covered.

**Sandbox:** fly through a 10×10 grid of spinning wireframe cubes (1,264
line segments): WASD, Q/E or Ctrl/Space, Shift, arrows; click for
mouse-look, Escape frees the mouse, then quits. Camera and spin are
interpolated between ticks. Phase 3's fake work now runs per tick; Phase
4's triangle swarm is behind T. `KILN_LOSE_GPU_AT=n` destroys the GPU
after frame `n`.

**Tests:** clock (exact counts at 30/60/144 Hz and uncapped; a random
property test that ticks run plus dropped always equal the whole ticks
owed; the cap), the runner (the same distance at 30, 60, 144 Hz and
uncapped; a press between ticks seen once; quit, capture and max frames),
input and actions (random-event models), the camera, the key table, the
lost-GPU flag with work in flight, a GPU rebuilt and drawing the same
pixels, a validation error panicking. End to end: `zero_alloc` now runs
the sandbox through the real `Runner` (flying, mouse captured, 144 Hz
frames, 0 or 1 ticks each) and checks 0 kiln allocations, the exact tick
count and the distance flown. `crates/platform/tests/window.rs` (opt-in,
`KILN_WINDOW_TEST=1`: it opens a window) drives the real loop through a
resize every frame, a lost GPU, capture on and off, and on Windows
minimize and restore.

**Known gaps:**
- The frame that rebuilds a lost GPU allocates (~43 kiln allocations:
  new renderers), as setup does.
- `kiln-trace`'s frame statistics count everything before the first
  frame as frame 0, so a short run's "worst" shows startup (601 ms in a
  300-frame run).
- WSLg ignored `request_size` (the window stayed 1280×720).

---

## D50. Phase 6 measurements

*2026-12-08.* Windows: native `.exe`, release, RTX 5070 Ti (Vulkan unless
noted), the 60 Hz monitor. Linux: WSL2.

**Ticks per second** (`KILN_FRAMES` runs of the sandbox; "owed" is the
time covered × 60):

| Pacing | Frames/s | Ticks run | Time | Owed | Dropped |
|---|---|---|---|---|---|
| Vsync (Fifo, 60 Hz) | 60.1 | 898 | 14.974 s | 898.42 | 0 |
| Uncapped (Immediate) | 5,011 | 143 | 2.395 s | 143.67 | 0 |
| `KILN_MAX_FPS=30` | 29.8 | 604 | 10.081 s | 604.87 | 0 |

Every run ran exactly the whole ticks owed. The runner's own test does
10 simulated seconds at 30, 60, 144 Hz and ~1,400 fps: 600 ticks each and
the same position to the bit.

**Input age** (D25; counter "input age ms", from the frame's start to the
present, 900 vsync frames): **p50 1.10 ms**, p99 2.30 ms, max 6.25 ms.
That is the frame's own work (ticks p50 786 µs, of which the sort is most;
drawing 182 µs), so the vsync wait still falls between frames.

**Lost GPU** (`KILN_LOSE_GPU_AT=300`, release):

| | Rebuild (GPU + surface + `setup_gpu`) | of which `setup_gpu` | Longest frame | Ticks dropped |
|---|---|---|---|---|
| Vulkan | 194 ms | 57 ms | 210 ms | 4 |
| DX12 | 229 ms | 87 ms | 248 ms | 6 |
| WSLg (llvmpipe, debug) | 25 ms | | | |

D46 estimated 180–215 ms. The window test's debug build took 584 ms
(Vulkan) and 394 ms (DX12).

**Window test** (`KILN_WINDOW_TEST=1`; Vulkan and DX12 on Windows, WSLg):
all cases pass. A resize requested every frame: p50 18.0 ms on Windows
(both APIs), 35 ms on WSLg. Minimized: 31 frames ran in 0.5 s (one every
16 ms), none drew. Capture with focus worked and was freed.

**Benchmarks** (`cargo bench -p kiln-input`, `cargo bench -p
kiln-runtime`; Linux / Windows):

| Case | Linux | Windows |
|---|---|---|
| `ActionMap::evaluate`, 8 bindings | 11.4 ns | 11.0 ns |
| … 32 bindings | 39.9 ns | 39.1 ns |
| … 64 bindings | 78.1 ns | 76.5 ns |
| … 128 bindings | 161 ns | 157 ns |
| `InputState::key_event` | 2.40 ns | 2.34 ns |
| `InputState::accumulate` | 2.35 ns | 2.29 ns |
| `FixedClock::advance` | 2.3 ns | 2.2 ns |
| `Runner::frame`, idle game, 24 bindings, 60 Hz (1 tick) | 37.6 ns | 37.4 ns |
| … 144 Hz (0 or 1 ticks) | 20.4 ns | 20.4 ns |
| … 30 Hz (2 ticks) | 69.7 ns | 68.9 ns |

The engine's own cost around a game is under 0.1 µs a frame; D47's
"well under a microsecond" for a few dozen bindings holds.

**Allocations:** kiln 0 per frame (window and `zero_alloc`, llvmpipe and
the RTX). wgpu 140–157 per frame in the window (Vulkan); the Phase 5
sandbox, measured the same way, made 142–160. `zero_alloc`: 102–104.
winit 0.

**Edit-to-run** (D28; best of 3, launch excluded):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.46 s | 0.45 s | 0.46 s | 0.48 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.55 s | 0.55 s | 0.54 s | 0.58 s | 5 s |
| Engine (`crates/platform/src/lib.rs`) | 0.67 s | 0.62 s | 0.63 s | 0.59 s | 5 s |

The game edit is 0.07 s slower than Phase 5's (the sandbox grew); D44's
`dyn Game` keeps the loop out of the game's build.

**Hand test** (the user at the machine; release, Vulkan, one 140 s run,
read from the Perfetto export): fly with mouse-look, Alt+Tab while
captured, free the mouse, resize by the corner, minimize and restore,
then fly on the 144 Hz monitor.

| Part | Frames | Ticks | Notes |
|---|---|---|---|
| Flying, 60 Hz monitor | 60/s | 60/s | |
| **Resizing by the corner, 17.4 s** | **80–95/s** (avg 86.8; gap p50 10.2 ms, worst 52 ms) | 60/s | 1,430 resizes, one reconfigure per frame, p50 7.6 ms, worst 32.6 ms. D47 measured **31–40 fps** before merged resizes |
| Minimized, ~5 s | none drawn | 60/s | frames kept ticking |
| 144 Hz monitor, 21 s | 133–144/s | 60.00/s (1,260 in 21 s) | |
| Whole run | 10,674 | 8,420 = the 8,420.13 owed | 0 dropped, kiln 0 allocations |

While resizing, frames run faster than the monitor: after each
reconfigure the first acquire doesn't wait for vsync. The animation kept
running throughout.

---

## D51. One frame encoder per frame, owned by the runtime

*2026-12-08, Phase 7 research.*

**Question:** the overlay is drawn by the engine, after the game. Does it
record into the game's `FrameEncoder` (one submit a frame), or make its
own encoder and submit again (two)? Today the game makes the encoder and
the `GpuTimer` itself, so the engine can't reach either.

**Evidence** (scratch program, 1920×1080 offscreen; a scene pass of 1,200
3D lines and an overlay pass of 2,078 canvas instances; the two ways
alternate frame by frame, so a slow or cold core (D43) hits both alike;
CPU time to record and submit, waiting for the GPU between frames; p50 of
400 frames each, two runs):

| | Vulkan (RTX) | DX12 (RTX) | llvmpipe (WSL2) |
|---|---|---|---|
| One encoder, one submit | 30.6–30.8 µs | 45.9–46.7 µs | 54.8 µs |
| Overlay in its own encoder, second submit | 41.3–41.5 µs | 63.5–64.3 µs | **1,913 µs** |
| wgpu allocations a frame (one / two) | 100 / 151 | 89 / 137 | 100 / 152 |

The p99s are noisy both ways (90–222 µs). A second encoder also needs its
own staging belt from the pool, and its passes miss the game's
`GpuTimer` unless it gets a timer of its own.

**Decision:** **one encoder a frame, made by the runtime.** The runtime
owns the `GpuTimer`, starts a `FrameEncoder` before `Game::render`, lends
it to the game in `RenderCtx`, adds the overlay's pass (keeping what is
drawn) after the game's passes, and submits. The game no longer makes a
`FrameEncoder` or a `GpuTimer`; it opens passes on the one it is lent.
The second submit would cost 11 µs (Vulkan) or 18 µs (DX12) and ~50 wgpu
allocations a frame, and nearly 2 ms on llvmpipe. Owning the timer also
gives the engine the GPU time per frame for the overlay's graph (D52).
The runtime rebuilds the timer after a lost GPU (D46), as the game
rebuilds its renderers. (Lifetimes: `RenderCtx` borrows the encoder,
which borrows the timer; settled in the build.)

---

## D52. The overlay: what it shows, how often, and what it costs

*2026-12-08, Phase 7 research.*

**Question:** what goes on the overlay (ROADMAP Phase 7), how it reads
kiln-trace each frame, and how it keeps under its 0.2 ms budget.

**Evidence, reading the trace** (scratch program; main thread plus a
worker recording nested zones, 1,100 frames of history; p50 per call,
Linux / Windows; 0 allocations in every case):

| Zones a frame | `frame_stats` | `last_frame_zones` | `last_frame_counters` (10) |
|---|---|---|---|
| 30 | 0.94 / 0.80 µs | 0.2 / 0.2 µs | 41 / 100 ns |
| 300 | 0.67 / 0.70 µs | 3.2 / 3.2 µs | 41 / 100 ns |
| 3,000 | 0.79 / 0.80 µs | 44 / 44 µs | 41 / 100 ns |
| 15,000 | 0.95 / 0.80 µs | 292 / 284 µs | 41 / 100 ns |

**`last_frame_zones` is mostly its sort.** Sorting the frame's zones by
(thread, start) alone takes 2.6 / 37 / 267 µs for 300 / 3,000 / 15,000
zones, the same on both systems: about 90% of the call. A stable sort
(Rust's driftsort, which uses runs already in order) is no faster on zones
in the order the rings hold them (2.9 / 43 / 279 µs); sorting on one
`u64` key, 2.4 / 35 / 228 µs.

**Evidence, formatting numbers** (into a reused `String`, ns per number;
Linux / Windows; 0 allocations):

| | p50 | p99 |
|---|---|---|
| `write!(s, "{:.2}", x)`, `f32` | 47.4 / 46.9 | 95 / 91 |
| hand-written fixed point (scale, round to an integer, write digits) | 10.2 / 9.4 | 11 / 13 |
| `write!(s, "{}", n)`, `u64` | 10.6 / 9.4 | 12 / 13 |
| hand-written `u64` | 7.7 / 6.2 | 8 / 9 |

The hand-written version gave the same text for every value tested.

**Evidence, a whole overlay** (the D51 program's overlay pass: two
240-bar graphs, a 100-zone flame chart with a label on each zone, a
20-line text panel, all of it re-formatted every frame with `write!`;
2,078 instances): building the `Canvas` takes **10.9–11.3 µs** on Windows
and 14.3 µs on Linux. The GPU draws scene and overlay together in 9.4 µs
(DX12) to 15.8 µs (Vulkan). D43 measured the sandbox's overlay pass at
8.4 µs of GPU.

**How others do it:**
- Unreal's `stat unit` shows Frame, Game, Draw and GPU, as running
  averages ("stat Raw" for unfiltered numbers), and `stat unitgraph`
  plots them
  ([docs](https://dev.epicgames.com/documentation/en-us/unreal-engine/stat-commands-in-unreal-engine)).
- Bevy's FPS overlay refreshes its text every 100 ms, shows a smoothed
  value, and colours graph bars from green at the target to red at the
  minimum frame rate
  ([fps_overlay.rs](https://github.com/bevyengine/bevy/blob/main/crates/bevy_dev_tools/src/fps_overlay.rs),
  [frame_time_graph.wesl](https://github.com/bevyengine/bevy/blob/main/crates/bevy_dev_tools/src/frame_time_graph/frame_time_graph.wesl)).
- puffin's flame chart shows the latest frame, keeps the 256 slowest
  frames as well, and pauses on Space
  ([profile_view.rs](https://github.com/EmbarkStudios/puffin/blob/main/puffin/src/profile_view.rs)).
  microprofile's old in-game view had a "freeze"
  ([microprofileui.h](https://github.com/jonasmr/microprofile/blob/bafde894/microprofileui.h)).
- GPU times arrive late everywhere. Unity's `FrameTimingManager` holds
  back each frame's whole record four frames so its CPU and GPU numbers
  come out together
  ([manual](https://docs.unity.com/en-us/engine/current/manual/analysis/graphics-performance-profiling/profile-rendering/frame-timing-manager/manager)).
  wgpu-profiler keeps up to 3 frames in flight
  ([profiler_settings.rs](https://github.com/Wumpf/wgpu-profiler/blob/main/src/profiler_settings.rs)).
  kiln's `GpuTimer` reads back 1–2 frames late (D41).

**Decision:**
- **Where:** `kiln-debug` holds the overlay, its renderers and the debug
  draw (D53). `kiln-runtime` owns one overlay, feeds it each frame and
  draws it in the frame's encoder after the game (D51).
- **Frame graph:** the last 240 frames, one bar each: the frame's time
  (end to end). Its colour is set against the **budget**, which is the
  display's refresh interval with vsync and otherwise 1/60 s, unless
  `Config` sets one: green within the budget, yellow up to twice it, red
  beyond. Two lines over the bars: **CPU** (the frame minus the
  platform's waits for vsync, the surface and the frame-rate limiter) and
  **GPU** (the `GpuTimer`, D51). The GPU value is stored by frame number
  when it arrives, 1–2 frames late, so the newest bar or two have no GPU
  line yet. That is simpler than holding the whole graph back as Unity
  does, and shows the CPU at once.
- **Numbers:** p50, p99 and worst for frame, CPU and GPU over the last
  512 frames, as `frame_stats` gives them. Percentiles rather than
  averages, because averages hide stutter. The text is rebuilt **4 times
  a second**: numbers that change every frame can't be read (Bevy uses
  10 a second). Between rebuilds each frame redraws the kept text, about
  1.5 ns a glyph (D43).
- **Formatting:** `kiln-debug` has a small fixed-point writer for floats,
  measured 5× faster than `write!`'s `{:.2}`. Integers use `write!`,
  which is as fast as hand-written code within 3 ns.
- **Flame chart:** the zones of the **slowest frame of the last second**,
  replaced once a second, so a spike stays on screen long enough to read.
  F2 freezes it (puffin's pause). Each frame's duration is known before
  its zones are read, so `last_frame_zones` is called only for a frame
  that is the slowest so far in its second.
- **`last_frame_zones` stops sorting:** zones come grouped by thread, in
  the order they were recorded (by end time). A flame chart needs no
  order, and the call gets about 10× cheaper with many zones (3,000
  zones: 44 µs, of which the sort is 37 µs). The sandbox's printed list
  sorts for itself.
- **Counters:** allocations per frame for kiln (red unless 0), the
  renderer and the platform; draw calls and instances, counted by `Pass`
  (one addition per draw); ticks this frame and ticks dropped; and the
  game's own `counter!` values (`last_frame_counters`, 41–100 ns).
- **Keys:** F1 shows or hides the overlay, F2 freezes the flame chart,
  F12 exports a trace (D54). The runtime takes these keys out of the
  input the game sees; `Config` can change them. Phase 8 adds its keys
  the same way.
- **Expected cost:** about 11 µs to build, plus 1–5 µs reading the trace,
  plus its draw in the shared encoder: well under the 0.2 ms budget. The
  build measures it in the "debug overlay" zone.

---

## D53. Debug draw: per-thread queues, kept until the next tick, compiled out

*2026-12-08, Phase 7 research.*

**Question:** `debug::line(a, b, color)` and friends must be callable
from anywhere during `update` (ROADMAP Phase 7). How are they queued,
how long does a shape stay, and what does a shipping build pay?

**Evidence, queueing** (10,000 lines of 32 bytes; ns per line, p50
(p99); Linux / Windows; 0 allocations once warm):

| Queue | One thread | 4 threads, 2,500 lines each: slowest thread |
|---|---|---|
| `&mut Vec` passed in a context | 3.72 (7.4) / 3.63 (7.3) | |
| `thread_local!` `RefCell<Vec>` | 3.91 (11.2) / 3.82 (7.7) | **15 µs / 77 µs** |
| `static Mutex<Vec>` | 11.7 (29) / 11.7 (23) | **527 µs / 1,105 µs** |

A thread-local queue costs the same as a `&mut Vec` passed around. One
shared lock costs 3× as much on one thread and 15–35× under contention.

**The fixed-tick problem.** Ticks run at 60 a second and frames at any
rate. If shapes from `update` were cleared every frame, a 144 Hz frame
that runs no tick would draw none: they would flicker. If they were never
cleared until drawn, a frame running three ticks would draw three copies.

**How others do it:**
- **Bevy 0.14** ([PR #10973](https://github.com/bevyengine/bevy/pull/10973)):
  "Gizmos drawn in `FixedMain` now last until the next `FixedMain`
  iteration runs." Each fixed tick clears a separate buffer and refills
  it, and every frame draws that buffer plus the frame's own.
- **Unity** `Debug.DrawLine` takes a duration in seconds; 0 (the default)
  shows a line for one frame
  ([docs](https://docs.unity3d.com/ScriptReference/Debug.DrawLine.html)).
  Lines from `FixedUpdate` blink unless given `Time.fixedDeltaTime`, a
  common forum fix.
- **Unreal** `DrawDebugLine(World, Start, End, Color, bPersistentLines,
  LifeTime, DepthPriority, Thickness)`. It is compiled out of shipping
  builds (`ENABLE_DRAW_DEBUG`). Its Chaos physics keeps a debug-draw
  "timeline" per loop, and warns that a global one "will be flickery"
  ([FChaosDDGlobalFrame](https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/Chaos/FChaosDDGlobalFrame)).
- **Threads:** Im3d gives each thread its own context and merges them
  before drawing ([im3d](https://github.com/john-chapman/im3d)). glampert's
  debug-draw has a per-thread context or an explicit one
  ([debug_draw.hpp](https://github.com/glampert/debug-draw/blob/master/debug_draw.hpp)).
  Bevy 0.18's global `gizmo()` uses one `static Mutex`
  ([global.rs](https://github.com/bevyengine/bevy/blob/main/crates/bevy_gizmos/src/global.rs)),
  the slow row in the table.
- **Shapes:** spheres are 32 segments a circle in Bevy, one every 15°
  in glampert's, and 8–48 picked by screen size in Im3d. 3D text:
  glampert projects the world point to the screen and draws 2D glyphs
  there.

**Decision:**
- **Free functions, per-thread queues:** `kiln::debug::line(a, b,
  color)` and the rest, callable from anywhere, like `zone!`. Each thread
  queues into its own buffer (as kiln-trace and Im3d do). A worker
  thread hands its batch over once, under one lock, when it flushes
  (Phase 9's jobs will do it for them); the main thread's batch is taken
  by the runtime. No per-shape lock.
- **How long a shape lasts (Bevy's rule):** shapes queued during a tick
  stay until the next tick runs, so frames with no tick keep showing
  them and a frame with three ticks shows only the last tick's. Shapes
  queued anywhere else (in `render`) last one frame. No durations for
  now: Unity and Unreal have them; add them when a game needs one.
- **Compiled out:** behind a `kiln-debug` feature (on by default through
  the `kiln` crate, like tracing). Off, the calls compile to nothing and
  their arguments aren't evaluated, as with `zone!` and Unreal's
  `ENABLE_DRAW_DEBUG`.
- **Shapes:** 2D in pixels: line, rect, rect outline, text. 3D: line,
  arrow, box (an `Aabb`, or a `Mat4` for an oriented one), sphere (three
  circles of 24 segments, one every 15°), cross, axes at a transform, and
  text at a world point (projected, then drawn as 2D glyphs; skipped
  behind the camera). Plus an **axis gizmo** in a screen corner that
  turns with the camera.
- **The camera:** 3D shapes need the game's view and projection. The game
  passes them each frame from `render` (a `RenderCtx` call). Until it
  does, 3D shapes are skipped.
- **On top:** drawn over everything, without depth. Phase 10 adds a depth
  buffer; then shapes are depth-tested by default, with "on top" as an
  option (Unreal's `DepthPriority`).
- **Memory:** fixed capacities, reserved when a thread first queues a
  shape. Shapes beyond them are dropped and counted on the overlay, never
  allocated for.
- Shapes are drawn whether or not F1 shows the overlay's panels.

---

## D54. F12: copy the trace under the lock, encode and write on a thread

*2026-12-08, Phase 7 research.*

**Question:** `export_perfetto` encodes while holding the trace's lock,
on the calling thread. Is that fast enough for a key press during play?

**Evidence** (`write_perfetto` into memory with the history the D52 runs
left, then the file written; Linux / Windows):

| Zones held | Encode | Size | Write to the working folder | Write to the temp folder |
|---|---|---|---|---|
| 33,000 | 5.0 / 5.3 ms | 1.7 MB | 0.5 / 10 ms | 0.3 / 0.8 ms |
| 330,000 | 75 / 58 ms | 15 MB | 14 / **148 ms** | 2.7 / 3.7 ms |
| 524,288 (both rings full) | 87–112 / 88–89 ms | 22 MB | 6–9 / **288–321 ms** | 9–18 ms |

The Windows `.exe` runs in a WSL folder (`\\wsl.localhost\...`, D23,
D40), which is slow to write. Encoding costs 150–230 ns a zone, mostly a
global sort of every begin and end. Copying two full zone rings (2 × 4 MB)
took 0.12 ms (Linux) and 0.28 ms (Windows) into reused memory. Into new
memory it took the same at p50, and up to 4.5 ms (Linux p99) or 0.74 ms
(Windows p99) when the pages were fresh.

**How others do it:** microprofile writes its dump inside `Flip`, holding
its lock, and hides the spike from its own statistics
([microprofile.cpp](https://github.com/jonasmr/microprofile/blob/master/microprofile.cpp)).
Unreal's `Trace.SnapshotFile` writes the ring of recent events to a file
([docs](https://dev.epicgames.com/documentation/en-us/unreal-engine/trace-in-unreal-engine-5)).
No source found describes copying and then encoding on another thread,
so this part is kiln's own design.

**Decision:** **copy under the lock, encode and write on a background
thread.** F12 takes the lock just long enough to copy the history (at
most ~1 ms, a few ms the first time), then a thread encodes and writes
it and prints the path. Encoding on the frame's thread would be a 5–110
ms hitch, and the write up to 320 ms more on Windows. One export at a
time: F12 during an export is ignored. The export allocates. That is
allowed for an on-demand action (the zero-allocation rule is for steady
frames); the overlay marks the frame. Everything the rings hold is
exported: at least 4 s at 1,000 zones a frame and 60 fps, and longer with
fewer zones. A faster encoder (no global sort) can wait: once off the
frame, its speed only delays the file.

---

## D55. Phase 7 as built

*2026-12-08, Phase 7 build.* D51–D54 were built as decided. This entry
lists what the code does where those entries left a choice open, and
where it differs from them.

**The frame** (D51). The runtime makes one `FrameEncoder` a frame and
owns the `GpuTimer`. `RenderCtx` holds the encoder by value; the game
opens passes with `ctx.pass(clear, name)` or reaches the encoder with
`ctx.encoder()`. After `render` returns, the runtime takes the encoder
back, the overlay records its pass, and the frame is submitted once.
`Pass` counts draw calls and instances (one addition per draw);
`submit` returns the frame's `DrawCounts`. The timer matches each GPU
time to the encoder's id, so a time that arrives 1–2 frames late lands
on the frame it measured. The game hands the overlay its camera with
`ctx.set_camera(&view, &proj)`, for shapes drawn in 3D.

**The trace** (D52, D54). `end_frame` also records the frame's waits:
the platform adds the time spent in `acquire` and in its frame limiter
(`kiln_trace::add_wait`), so "cpu" is the frame without its waits.
`frame_stats` gives p50 / p99 / worst for the frame, its CPU time and the
GPU time (`add_gpu_frame`, fed by the timer). `last_frame_zones` no
longer sorts: each thread's zones come in the order they started (a
1,750-zone nested frame: 4.95 µs, against 24.4 µs with the sort).
`snapshot_into` copies everything the rings hold into a reusable
`TraceSnapshot`, which encodes on any thread.

**The overlay** (D52). `kiln_debug::Overlay`, owned by the runtime:
`record` once a frame (the numbers; a frame becomes the flame chart's
only if it is the slowest so far in its second, so `last_frame_zones`
runs rarely), `draw` into the frame's encoder. Counters the panel already
shows elsewhere (allocations, ticks, GPU time) are left out of its list.
Its frame graph has one entry a frame for the frame *before*: a frame's
time is known only once the next one starts. Numbers are written by
`write_fixed`, exact and rounded like `format!` (ties to even). Checked
against `format!` on 200,000 random values at 0–6 decimals.

**Debug draw** (D53). The shapes are free functions
(`kiln::debug::line`, `arrow`, `aabb`, `obb`, `sphere`, `cross`, `axes`,
`text`, and `screen_*` for 2D) rather than macros. With the feature off
they do nothing, and the optimizer removes their arguments when those
are pure. A macro would skip evaluating them even when they aren't, but
that wasn't worth the less natural API. Capacities are fixed: 8,192 lines, 8,192
shapes, 512 texts, 16,384 characters per queue; more are dropped and
counted (the panel shows them). Each thread's queues are reserved
before its first frame: the runtime reserves the main thread's at
startup (`reserve_main_thread`), and a worker calls `reserve_thread`
once. Otherwise a worker's first shape reserved ~0.5 MB in the middle of
a frame: found by the window run's "kiln worst 12". A worker hands its
shapes over with `flush_thread`; they go into the current tick's list if
a tick is running, else the frame's.

**F12** (D54). The export runs on one thread kept for the whole game,
started with the overlay, and talks to it over bounded channels. A thread
per export allocated and freed in the frame's scope (`Scope::Kiln`); a
bounded `sync_channel` doesn't allocate per message (D34). The copy,
the job and the reply are all counted in `Scope::Dev`, so an export
frame still shows 0 kiln allocations, and no special frame marking was
needed. Files are named `kiln-YYYYMMDD-HHMMSS.pftrace` (UTC) in the
working folder (`Overlay::set_export_dir` to change it).

**Keys** (D52). `DebugKeys` (default F1 overlay, F2 freeze, F12 export;
each can be changed or turned off with `None`). The runtime removes them
from the input before the game sees it (`InputState::forget`).

**The `kiln` crate's features:** `debug-draw` (on by default) turns on
`kiln-debug/enabled`. Without it the shape functions do nothing; the
overlay itself is always there, and `Config::overlay` / `KILN_OVERLAY`
says whether it starts visible.

**Allocations the test allows.** wgpu's own count per frame moves by up
to ±4 with the size of what is uploaded (its buffer-range tracking): the
sandbox's debug boxes and labels come and go as the camera flies past
the cubes. `zero_alloc` allowed ±2 before; it now allows ±4. kiln's
count must still be 0 every frame.

**`unused_dependencies`** is back on (root `Cargo.toml`), and passes.

**Also fixed while building:** the sandbox's worker thread never
flushed its zones, so they reached the trace only when it exited. The
overlay's flame chart showed no worker row, which is how it was found. In
the font, `µ` now draws as `u` (it showed as `?` in counter names).

---

## D56. Phase 7 measurements

*2026-12-08.* Windows: native `.exe`, release, RTX 5070 Ti, Vulkan
unless noted. Linux: WSL2, llvmpipe for the GPU.

**The overlay's own cost** (`cargo bench -p kiln-debug --features
enabled`). A trace of 300 zones a frame on two threads, 40 boxes and 40
labels queued each frame, drawing into a 1920×1080 offscreen target;
p50 / p99 of 1,000 frames after the first 200:

| | Linux (llvmpipe) | Windows Vulkan | Windows DX12 |
|---|---|---|---|
| `Overlay::record` | 1.49 / 7.3 µs | 0.40 / 5.0 µs | 0.60 / 5.5 µs |
| `Overlay::draw` (build and record the pass) | 12.0 / 51.9 µs | 9.0 / 50.1 µs | 9.4 / 20.4 µs |
| Its pass on the GPU | 1,974 µs | 6.8 / 7.1 µs | 7.0 / 8.5 µs |

In the window (900 frames at 144 Hz, read from the Perfetto export):
`debug::record` averaged 1.4 µs, `debug overlay` 8.1 µs; the worst of each
in one run was 16 µs and 32 µs. **Far under the 0.2 ms budget.** One
earlier run had a single `record` of 792 µs that no later run repeated,
most likely the thread being paused by the OS. Watch for it.

**Numbers and shapes** (ns per call; Linux / Windows):

| | Linux | Windows |
|---|---|---|
| `write!(s, "{:.2}", x)` | 40.9 | 41.9 |
| `write_fixed(s, x, 2)` | 8.7 | 8.4 |
| `debug::line` | 1.5 | 1.4 |
| `debug::sphere` (72 segments) | 76 | 74 |
| `debug::text` (12 characters) | 2.0 | 1.8 |

`write_fixed` first pushed one character at a time: 10.2 ns on Linux but
21.7 on Windows. Writing the digits into a stack buffer and appending
once made both ~8.5 ns.

**The trace** (`cargo bench -p kiln-trace --features enabled`; Linux /
Windows):

| | Linux | Windows | Phase 2 (D13) |
|---|---|---|---|
| `frame_stats` (512 frames) | 2.11 µs | 2.40 µs | 0.98 µs |
| `last_frame_zones` (1,000 zones) | 2.86 µs | 2.60 µs | 3.4 µs |
| `last_frame_zones` (1,750 nested zones) | 4.95 µs | 4.70 µs | 24.4 µs with the sort |
| Export everything kept (11 MB) | 39.1 ms | 38.9 ms | 40 ms |

`frame_stats` now picks percentiles for three series (frame, CPU, GPU)
instead of one; it runs 4 times a second.

**The loop** (`cargo bench -p kiln-runtime`): `Runner::frame` around an
idle game is 48–101 ns (Phase 6: 20–70 ns). The difference is the
overlay's `record` and the debug-draw tick calls. Without a target the
benchmark draws nothing.

**Allocations:** kiln **0** per frame in the window (900 frames, Vulkan;
the panel shows it too) and in `zero_alloc` (llvmpipe and the RTX, with
an F12 export in the middle). wgpu 164–185 per frame in the window
(Phase 6: 140–157; the overlay's pass and its uploads), 128–132 in
`zero_alloc`. Warm-up allocations in `zero_alloc`: 12 → 0 once the
debug-draw queues are reserved at setup.

**The slowdown the overlay found** (the "done when" check). With the
overlay's flame chart open, the largest cost kiln owns after the game's
own work is `render::submit`: 115–122 µs a frame for ~7 draws. This is
D43's open question (submit time varies about 2× between runs).
Temporary zones inside `submit`, then the same 900 frames at vsync and
uncapped (p50 of averages):

| Zone | Vsync (waits ~15 ms per frame) | Uncapped (no wait) |
|---|---|---|
| wgpu: finishing the two encoders | 58.5 µs | 33.2 µs |
| wgpu: `queue.submit` | 59.3 µs | 33.4 µs |
| Poll, timer resolve, staging belt | 1.1 µs | 0.5 µs |
| The sandbox's sort (pure CPU, no wgpu) | 1,020 µs | 795 µs |

Everything is slower after a wait, kiln's own code and the plain sort
included. **The cause is the CPU, not wgpu or kiln:** while a core waits
for vsync its clock drops and its caches go cold, and the frame after
the wait runs on it. That closes D43's question. Rules from it:

- **Compare CPU costs in uncapped runs** (`KILN_UNCAPPED=1`) or in
  benchmarks. Vsync runs show what a player sees, but every number is
  inflated, by up to 1.8× for short code.
- No fix in the engine for now. Spinning instead of sleeping would keep
  the core warm but burns a core's power at all times. Revisit at Phase 9,
  when job threads keep cores busy anyway.

**Edit-to-run** (D28; best of 3, launch excluded):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.41 s | 0.39 s | 0.40 s | 0.42 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.48 s | 0.49 s | 0.48 s | 0.46 s | 5 s |
| Engine (`crates/platform/src/lib.rs`) | 0.58 s | 0.60 s | 0.52 s | 0.53 s | 5 s |
| Engine (`crates/debug/src/overlay.rs`) | 0.57 s | 0.54 s | 0.52 s | 0.52 s | 5 s |

The game edit is 0.05 s faster than Phase 6's. The sandbox lost its
hand-made frame graph to the overlay.

**Seen in an offscreen render** (a scratch program that runs the sandbox
headless and saves the frame as a PNG): the graph, the three spread lines,
the panel, the gizmo, the flame chart and the world labels all draw where
expected. Not checked by hand at the machine yet: F1, F2 and F12 in the
window, mouse-look with the overlay on.

---

## D57. Replays: a recorder that always runs from tick 0, and `Game::reset(seed)`

*2026-12-08, Phase 8 research.*

**Question:** a replay needs the same starting state, seed and per-tick
input. When does recording start, and how does a replay get the game
back to its starting state?

**Options:**
- **F5 starts recording mid-game.** The replay must then begin from the
  game's state at that moment, so every game would need save and restore
  (Handmade Hero's looped live code saves the whole game's memory).
  kiln has no save system until Phase 12, and a field left out of a
  hand-written save shows up as a mismatch on replay.
- **Record from the first tick, always** (StarCraft II, Factorio and Doom
  replays all start at the start of the game or level). The game only has
  to be able to start again: one `reset` that puts its simulation in its
  first-tick state from a seed. A bug is already recorded when it
  happens; F5 just saves what was recorded.

**Cost of always recording** (scratch program, D58's encoding,
10-minute input streams; ns to record one tick, bytes per tick):

| Input | ns per tick | Bytes per tick | MB per hour |
|---|---|---|---|
| Idle | 3.3 | 1.0 | 0.22 |
| Walking (WASD, a change every second or so) | 3.5 | 1.6 | 0.34 |
| Walking + mouse-look (motion 85% of ticks) | 5.2 | 8.3 | 1.80 |
| ARPG: cursor moving 70% of ticks, clicks, skills | 7.0 | 12.9 | 2.79 |
| Everything changing every tick (worst case) | 11.1 | 79.1 | 17.1 |

Plus 8 bytes a tick of state hash (D59): 1.7 MB an hour. An hour of play
is about 5 MB. Recording a tick costs less than a hundredth of a
microsecond.

**Decision:**
- **The runtime records every tick from tick 0**, into a buffer it
  owns: the input the tick saw (D58) and the game's state hash (D59). The
  buffer starts at 1 MB and doubles when full (about once an hour),
  counted under `Scope::Dev`, as F12's export is (D54). Kiln's own
  per-frame count stays 0.
- **`Game::reset(&mut self, seed: u64)`**, a required trait method: put
  the simulation back to its first-tick state, deriving every random
  stream from `seed`. The runtime calls it before tick 0 and before each
  replay. GPU objects and loaded data can stay; only simulation state
  must start over.
- **The seed** is the runtime's: `Config::seed` (`None`: taken from the
  clock at startup, which the runtime may read) and `KILN_SEED=n`. It is
  saved with the recording.
- **F5** saves the recording so far to `kiln-YYYYMMDD-HHMMSS.replay` on a
  background thread (D54's export thread); **F6** replays the in-memory
  recording in the session: `reset(seed)`, then each tick reads its
  recorded input instead of the player's. `KILN_REPLAY=path` plays a
  file from startup. When a replay reaches its last tick, the player takes
  over and recording carries on from there.
- During a replay the game's mouse-capture and quit requests are ignored
  (the recording, not the window, says what the tick saw), and the
  overlay shows `REPLAY tick / total`.
- **Later (Phase 12):** with save and load, recordings can carry a
  snapshot every N seconds, so a long session replays from the nearest
  snapshot instead of from tick 0.

---

## D58. What a tick records: the input the tick saw, as changed fields

*2026-12-08, Phase 8 research.*

**What the tick sees** (`UpdateCtx`): `input` (the frame inputs folded
into the tick's, D47), `actions` (computed from `input` and the action
map), `dt` and `tick` (fixed), and `window` (size, scale, focus, minimized,
mouse captured). The sandbox's flight already reads
`window.mouse_captured`. So the record is the tick's `InputState` plus its
`WindowState`. `actions` is not recorded: it is recomputed from the
recorded input and the action map saved in the file header (D60), so a
replay still works after the player rebinds a key.

**Encodings measured** (scratch program; the streams of D57; ns and
bytes per tick):

| Input | Raw copy, 88 B | **Changed fields** | Toggle lists + i16 pairs | gzip -9 of raw (reference) |
|---|---|---|---|---|
| Idle | 5.3 ns, 88 B | **3.3 ns, 1.0 B** | 5.8 ns, 1.0 B | 0.3 B |
| Walking | 5.3 ns, 88 B | **3.5 ns, 1.6 B** | 5.9 ns, 1.0 B | 0.4 B |
| Walk + mouse-look | 5.3 ns, 88 B | **5.2 ns, 8.3 B** | 9.5 ns, 4.4 B | 2.9 B |
| ARPG | 5.3 ns, 88 B | **7.0 ns, 12.9 B** | 12.0 ns, 6.8 B | 6.5 B |
| Worst case | 5.3 ns, 88 B | **11.1 ns, 79 B** | 26.9 ns, 41 B | |

- *Changed fields:* one mask byte, then each field that changed since the
  previous tick (held keys, mouse buttons, cursor, window) or is non-zero
  (presses, releases, motion, wheel), whole.
- *Toggle lists:* keys as lists of key numbers, presses only when they
  can't be derived from the held keys, whole-number pairs as `i16`.
  Half the size, but twice the time and much more code.

**Decision:** **changed fields**: the fastest, and the simplest to read
back. The smaller encodings save under 1.5 MB an hour, less than the
hashes take. No compression library: a later need (sharing replays
online) can compress the file when it is written.

---

## D59. The state hash: XXH3-64, fed through a block buffer, every tick

*2026-12-08, Phase 8 research.*

**Question:** each tick the game hashes its simulation state; a replay
compares its hashes with the recorded ones, and the first mismatch names
the tick that went wrong. Which hash, how does the game feed it, how
often, and how wide?

**Not std's hasher:** `DefaultHasher`'s algorithm is unspecified and may
change between Rust versions, and foldhash (hashbrown's) says the same.
A recorded hash must stay valid forever, so the algorithm is fixed and
pinned by a golden test.

**Bulk speed** (scratch program, Linux, `target-cpu=native`; ns per hash,
GB/s in brackets):

| Bytes | FNV-1a | Fx (rustc's) | 1-lane multiply-fold | 3-lane multiply-fold | rapidhash v3 | **XXH3-64** |
|---|---|---|---|---|---|---|
| 80 | 37.6 (2.1) | 3.2 (25) | 2.7 (30) | 3.0 (27) | 2.4 (33) | 2.8 (28) |
| 1 KB | 791 (1.3) | 106 (9.7) | 53 (19) | 24 (42) | 30 (35) | **9.9 (104)** |
| 64 KB | 51,872 (1.3) | 8,063 (8.1) | 4,803 (14) | 1,717 (38) | 2,639 (25) | **433 (152)** |
| 1 MB | 830,819 (1.3) | 129,175 (8.1) | 77,339 (14) | 27,473 (38) | 42,462 (25) | **7,331 (143)** |

**How the game feeds it** (1,000 monsters × 16 fields = 64 KB of state;
µs per hash):

| | 4-lane multiply-fold | **XXH3** |
|---|---|---|
| Each field mixed in as written (Fx-style, one chain) | 15.9 | |
| Fields written into a 512-byte block, blocks hashed | 8.8 | **7.5–7.9** |
| 16 `f32` slices (structure of arrays) into blocks | 4.4 | **1.7** |
| 1 MB as slices into blocks | 44 | **26** |
| Same, `target-cpu=x86-64-v3` (AVX2, no AVX-512) | 46 | 30 |

Writing field by field costs about 0.5 ns a field whatever the hash: the
write itself is the cost. Slices are 4–5× faster. Phase 12's world keeps
components in arrays, so slices are the path that matters. Turning NaN
and `-0.0` into one value each (below) costs 2–3% on slices (1.74 against
1.70 µs) and nothing on fields. Branch-free form: `y = x + 0.0` turns
`-0.0` into `+0.0`, then one NaN replaces any NaN; the compiler
vectorizes it. (Testing `x == 0.0` with a branch instead cost 30% on
fields.)

**Width and collision odds:** with 64 bits, the chance that a diverged
state hashes equal on a given tick is 2⁻⁶⁴. A divergence persists, so it
is seen on its first tick or the next. 32 bits would also do, but would
only save 0.9 MB an hour.

**Decision:**
- **`StateHasher`**: values are written into a 512-byte block buffer
  (`write_u32`, `write_u64`, `write_f32`, `write_bool`, and slice
  versions `write_f32s`, `write_u32s`, ...). Each full block goes to
  **XXH3-64** from the `xxhash-rust` crate (pure Rust, no dependencies,
  BSL-1.0, output fixed by the XXH3 spec). A golden test pins its output.
  No allocation.
- **Floats are made canonical before hashing:** every NaN becomes one
  NaN and `-0.0` becomes `+0.0`. Rust leaves NaN bit patterns
  unspecified (RFC 3514). `f32::min`/`max` may return either zero for
  `-0.0` vs `+0.0`, and do differ between debug and release builds
  (D61). Neither is a real divergence; when one leads to a different
  result later, the hash sees that result.
- **`Game::hash_state(&self, h: &mut StateHasher)`**, a provided method
  that hashes nothing by default. The runtime calls it after every tick
  and records the 64-bit result. When a game hashes nothing, a replay
  says once that it can't check for divergence.
- **Every tick.** 64 KB costs 2–8 µs, under 0.05% of a 60 Hz frame.
- A replay reports the first tick whose hash differs, on the console and
  on the overlay, and keeps playing (what follows may still be useful to
  watch).

**Sources:** RFC 3514, "float semantics":
<https://rust-lang.github.io/rfcs/3514-float-semantics.html>; rapidhash's
README (its SMHasher3 claims): <https://github.com/Nicoshev/rapidhash>;
XXH3 in Rust: <https://crates.io/crates/xxhash-rust>.

---

## D60. The replay file: one binary file, versioned twice

*2026-12-08, Phase 8 research.*

**Two kinds of version:**
- **The file's layout** changes when kiln changes how it writes replays.
  A reader can't guess at an unknown layout, so it refuses one, with a
  clear message.
- **The game's code** changes far more often, and any change to the
  simulation can make an old replay play out differently. StarCraft II and
  Factorio keep replays tied to the build that made them (a mismatched
  version won't play). kiln is a debugging tool first, so it plays the
  replay anyway with a warning, and the hashes show whether and where the
  new code differs. That is itself useful for checking that a refactor
  changed nothing.

**Decision:** little-endian binary, written and read by hand (no serde):

```text
"KILNRPLY"          8 bytes, the magic
layout version      u32 (1); a reader refuses others
header length       u32, so a newer header can add fields an older reader skips
header:             game name, game build id (Config::build_id: the game's
                    version, ideally with its git commit), kiln's version,
                    ticks per second, seed, tick count, the action map
inputs              u64 length + D58's bytes
hashes              u64 per tick (D59)
checksum            XXH3-64 of everything before it
```

A file whose checksum fails is refused (a cut-off copy, a bad disk). A
build id that differs is a warning. The action map is saved as plain
bindings (control, action), so a replay doesn't depend on the player's
current key bindings.

---

## D61. What keeps a tick deterministic, and what guards it

*2026-12-08, Phase 8 research.*

**Evidence: the same simulation on every build** (scratch program: 1,000
monsters chasing a scripted player, poison, slows, decay, respawns from
an `Rng`, an order-dependent separation pass, a vectorizable sum, a
quaternion, a matrix inverse; XXH3 of every tick's state, folded over
20,000 ticks):

| Build | kiln's `sin`/`cos` | std's `sin`/`cos` |
|---|---|---|
| Linux, release, `target-cpu=native` (AVX-512) | `699d4cc07781ff23` | `3ac7ee71e38a7855` |
| Linux, release, `x86-64` (SSE2 only) | `699d4cc07781ff23` | |
| Linux, release, `x86-64-v4` | `699d4cc07781ff23` | |
| Linux, debug (opt-level 0) and opt-level 1 | `699d4cc07781ff23` | |
| Windows (gnullvm), release, native | `699d4cc07781ff23` | `c2fd81198b82c562` |
| Windows, release, `x86-64` | `699d4cc07781ff23` | |

With kiln's maths, every build agrees bit for bit: two OSes, SSE2 to
AVX-512, debug to release. With std's trig, Linux and Windows differ **from
the first tick**. One last-bit difference in one monster's `sin` is
enough. D6 and D30 were right, and Rust/LLVM neither fuse `a * b + c` nor
reorder float sums without being told, so vector width doesn't matter.

**Found: `f32::min` and `max` with signed zeros differ between builds.**
`(-0.0).min(0.0)` and a vectorized `min` over a slice give:

| | `(-0.0).min(0.0)` / `0.0.min(-0.0)` | `min` over a slice of ±0 |
|---|---|---|
| release (Linux = Windows) | `0.0` / `0.0` | `-0.0` |
| opt-level 1 (kiln's `dev`) | `0.0` / `0.0` | `0.0` |
| opt-level 0 | `0.0` / `-0.0` | `0.0` |

Rust documents this ("either may be returned"). The two zeros compare
equal, so a simulation almost never notices. The hasher treats them as
one value (D59). `f32::minimum` (which orders them) isn't stable in Rust
1.100.1.

**Found: no GPU driver here turns on flush-to-zero.** Denormals still
work on the main thread after opening the device (Vulkan and DX12 on the
RTX 5070 Ti, Vulkan on llvmpipe) and after closing it. Some DLLs (audio
plugins, injected overlays) are known to set FTZ/DAZ, which changes
float results. A safe check (`MIN_POSITIVE * 0.5 != 0` and a denormal
input `!= 0`, through `black_box`) costs 2.4 ns.

**Decision: the rules, and what enforces each:**

| Rule | Enforced by |
|---|---|
| No platform maths functions | clippy (D30), and now the cross-OS replay test |
| **The simulation never reads the clock**: no `Instant::now` / `SystemTime::now` in game code | clippy `disallowed-methods` bans both; the engine's few timing sites (platform, trace, export) allow it per item with a reason; benchmarks and tests too |
| No iteration over hash maps (their order is random per process) | clippy (D1) |
| No decisions on pointer addresses (they change each run) | the replay test; documented |
| Threads combine results in a fixed order (by job index, never by which finished first) | Phase 9's job system, by design |
| `render` doesn't change simulation state (it runs a different number of times per tick on each machine) | the replay hashes; documented on `Game::render` |
| The tick sees only `UpdateCtx`: input and window state recorded per tick (D58) | the type |
| Denormals stay on | the runtime checks once a frame (2.4 ns); if one is flushed it says so once, naming the likely cause |
| A recorded replay plays bit-identically on Linux and Windows | a test in CI on both, against hashes in a file in the repo |

CI's two machines are themselves a test of codegen: each builds with
`target-cpu=native` for whatever CPU GitHub gives it, and Windows CI
builds with MSVC's linker and C runtime.

**Sources:** Rust's `f32::min` documentation (signed zeros); Glenn
Fiedler, "Floating Point Determinism":
<https://gafferongames.com/post/floating_point_determinism/>.

---

## D62. Pause and step, and the new debug keys

*2026-12-08, Phase 8 research.*

**Decision:**
- **F9 pauses the simulation; rendering goes on.** The clock stops
  handing out ticks and keeps its leftover time, so `alpha` holds still
  and the picture freezes between the same two ticks. While paused, each
  frame's presses, motion and wheel are thrown away (held keys are kept).
  Otherwise they would pile up and all arrive in the first tick after
  unpausing.
- **F10 runs exactly one tick** while paused, with this frame's input:
  hold W and tap F10 to walk one tick at a time.
- Ticks that don't run aren't recorded, so a paused, stepped session
  replays exactly. Pause and step work during a replay too: stop just
  before the tick that diverged, then step into it.
- F5 save the recording, F6 replay it, F9 pause, F10 step join F1, F2 and
  F12 in `DebugKeys`, taken from the game's input like the others (D52).
  Each can be changed or turned off.
- The overlay shows `PAUSED`, `REPLAY tick / total`, and, after a
  mismatch, `DIVERGED at tick n`.


**Amended (D90, R25):** a key tapped while paused is no longer lost: the next tick that runs (F10 or unpausing) sees the press, once. Motion and wheel are still dropped.

---

## D63. For later: what co-op networking would need

*2026-12-08, Phase 8 research.* No networking is built; ROADMAP asks
whether Phase 8's determinism would serve it.

**The three ways:**
- **Deterministic lockstep:** send only inputs; every machine simulates
  everything. Bandwidth grows with players, not monsters (Glenn Fiedler,
  "Deterministic Lockstep"), so it suits crowds. Every input waits for
  every player's input for its tick (input delay ≈ the slowest
  connection). Factorio runs entirely on it and catches desyncs by
  comparing state checksums. **Path of Exile, an ARPG with crowds, offers
  it** as one networking mode ("lockstep" against "predictive").
- **Rollback (GGPO):** predict the others' input, then re-simulate the
  last few ticks when the real input arrives. The 1,000-monster scratch
  simulation takes 12.5 µs a tick; a real one, with physics, AI and
  pathfinding, will take much more. Re-simulating 8 ticks in every frame
  multiplies that cost by up to 8, and needs a full snapshot and restore
  every tick. Built for fighting games with two characters, not crowds.
- **Client-server with prediction:** one machine (a player hosting, or a
  server) owns the simulation and sends state; each player predicts their
  own character. The usual choice for ARPGs, at bandwidth that grows with
  what's on screen.

**What Phase 8 gives each:** lockstep needs exactly this phase: the
simulation driven only by per-tick input, bit-identical across OSes and
CPUs, and per-tick state hashes to detect a desync on its first tick.
Rollback would also need cheap snapshots (Phase 12). Client-server doesn't
need determinism, but uses replays and hashes for debugging. **Nothing in
kiln rules out any of the three.** Choose when co-op is decided; lockstep
with prediction of the player's own character (PoE's approach) is the
natural first thing to try with this engine.

**Sources:** <https://gafferongames.com/post/deterministic_lockstep/>;
Factorio's wiki, "Desynchronization":
<https://wiki.factorio.com/Desynchronization>; Path of Exile wiki,
"Networking mode": <https://poewiki.net/wiki/Desync>.

---

## D64. Phase 8 as built

*2026-12-08.* Carries out D57–D62.

**`kiln-replay`** (new, layer 2; depends on math, input, alloc and
`xxhash-rust`):
- `StateHasher`: a 512-byte buffer feeding XXH3-64. `write_u8/u16/u32/
  i32/u64/i64/usize/bool/f32`, `write_vec2/vec3/vec4/quat/mat4`, and the
  bulk `write_f32s`, `write_u32s`, `write_bytes`. Floats go through
  `x + 0.0`, then one NaN. The hash is XXH3-64 of the bytes written, so
  how values are split into calls never matters (a property test checks
  it against one-shot XXH3, 200 seeds). Two golden values pin the
  output. Two speed-ups found while building: `finish` hashes in one
  call when everything still fits in the buffer (no copy of XXH3's
  600-byte streaming state), and `flush` is kept out of line.
- `TickInput` = `InputState` + `TickWindow` (the runtime's
  `WindowState`, copied, so the crate needn't know about windows).
  Encoded as D58's mask byte plus changed fields, at most 90 bytes;
  floats compared and written by their bits, so `-0.0` and NaN
  round-trip exactly. A property test runs 200 seeds × 300 random ticks,
  awkward floats included, and checks every cut-off record reads as
  `None`.
- `Recording`: `push`, `ticks`, `hashes`, `restart`, `write`, `read`;
  `ReplayCursor` reads ticks back without borrowing the recording
  between ticks. `read` checks the magic, the layout, the checksum, then
  decodes every tick before accepting the file. Every damaged byte
  sampled reads as `Damaged`, never a panic.

**`kiln-input`:** `KeySet::to_bits/from_bits`, `ButtonSet::to_bits/
from_bits` (unknown bits dropped), `ActionMap::write_to/read_from`.

**`kiln-math`:** `denormals_work()` (D61).

**`kiln-debug`:** the export thread also writes plain files
(`Overlay::write_file`, used by F5); `Overlay::set_status` draws a line
at the top middle even with the panels hidden; `Overlay::show_message`;
`Overlay::export_dir`.

**`kiln-runtime`:**
- `Game::reset(&mut self, seed)` (required) and `Game::hash_state(&self,
  &mut StateHasher)` (provided, hashes nothing). `Runner::new` calls
  `reset` before tick 0.
- `Config::name`, `build_id`, `seed` (`KILN_SEED`), `replay`
  (`KILN_REPLAY`). `UpdateCtx::tick` now counts from the last reset;
  `UpdateCtx::replaying` says the tick is a replay's.
- `DebugKeys` gains `save_replay` (F5), `replay` (F6, again to stop),
  `pause` (F9), `step` (F10).
- `Runner::play(recording)`, `replay_progress`, `last_replay` (a
  `ReplayReport`: ticks, recorded, diverged, checked, finished),
  `recording`, `seed`, `paused`, `set_paused`. A replay uses the
  recording's action bindings, and keeps them after it ends, so a new
  recording made after it still replays. A recording from another tick
  rate is refused; another build only warns.
- `FixedClock::step(n)` counts F10's tick without real time passing.
- The clock ban (D61) is in `clippy.toml`. 27 engine, benchmark and test
  sites read the clock, each with `#[allow(...)]` and a reason.

**Sandbox:** `reset` puts the camera, its clock and the swarm's settings
back (`show_triangles` sets the swarm for every reset too); `hash_state`
hashes both cameras, both times, the swarm's count and visibility; the
help panel lists F5/F6/F9/F10; `Config::name` and `build_id` are set.

**Tests added:** kiln-replay 13 (round trips, golden hashes,
canonicalization, damage, buffer growth); kiln-input 2; kiln-runtime 8
(the replay reproduces every tick at other frame times and the player
takes over; a divergence planted at tick 37 is reported at 37 and the
replay plays on; a game that hashes nothing is "not checked"; a replay
ignores quit and capture; another tick rate is refused; pause and step;
F5 writes a file that reads back as the recording; F6 starts and stops a
replay); the sandbox's `replay` test (below).

**The cross-OS test** (`games/sandbox/tests/replay.rs`):
`data/flight.replay` (997 ticks, 12 KB) is a scripted 1,200-frame flight:
W, then a click to capture the mouse and Shift, 500 frames of mouse-look,
T and `=` twice, turning and sinking, Escape to free the mouse, strafing
and climbing, `-`. Frame times cycle through 60, 144, 30, 250 and 120 Hz.
It was recorded on Windows (`cargo wtest ... record_the_flight`). The
test replays it twice at steady 60 Hz frames and checks every hash; a
second test records the script afresh on the running OS and checks it
records the same 997 hashes. CI runs both on Linux and Windows.

---

## D65. Phase 8 measurements

*2026-12-08.* Linux benchmarks; Windows by `cargo win` / `cargo wtest`.

**Recording and hashing** (`cargo bench -p kiln-replay`; an hour of each
input stream, 216,000 ticks):

| | Idle | Walk + mouse-look | ARPG |
|---|---|---|---|
| `Recording::push`, per tick | 4.1 ns | 5.7 ns | 7.9 ns |
| Bytes per tick (input) | 1.00 | 8.31 | 13.58 |
| An hour, with hashes | 1.9 MB | 3.5 MB | 4.7 MB |
| Reading a tick back | 9.1 ns | 9.1 ns | 9.3 ns |

| File (an hour of mouse-look, 3.5 MB) | Time |
|---|---|
| `Recording::write` into memory | 0.12 ms |
| `Recording::read` (checksum, then every tick decoded) | 2.1 ms |

| `StateHasher` | Time |
|---|---|
| 64 KB as 16 `f32` slices | 1.45–1.50 µs |
| 64 KB as 16,000 `write_f32` calls | 7.2 µs |
| 1 MB as one slice | 22.7–23.5 µs |
| The sandbox's state (a few dozen bytes) | 30 ns |

All as D58 and D59 measured them in scratch. The first field-by-field
benchmark read 14–25 µs because it `black_box`ed every value, which kept
the hasher in memory; with the state as structs it matches the scratch
7.5 µs.

**The loop** (`cargo bench -p kiln-runtime`, an idle game that hashes
nothing): `Runner::frame` 84 ns at 144 Hz, 114 ns at 60 Hz (one tick),
151 ns at 30 Hz (two). Before Phase 8: 49 / 68 / 101 ns. Switching off
one piece at a time: recording a tick ~15 ns (its buffers keep growing
over the benchmark's 250,000 ticks), the empty hash ~8 ns, the status
line ~5 ns, the rest copying the tick's input. About 45 ns a tick in
all: 0.0003% of a 60 Hz frame.

**Determinism:**
- The flight recorded on Windows replays bit-identically on Linux, and
  on Windows, twice each, from a different frame rate than it was
  recorded at. Recording the script afresh on Linux gives the same 997
  hashes as on Windows.
- **The test can fail:** changing the sandbox's fast speed from 24.0 to
  24.0001 m/s makes both tests fail at **tick 83**, the first tick flown
  with Shift held.
- In the window on Windows (RTX, Vulkan), `KILN_REPLAY` played the
  flight to its end: "every tick matched the recording".

**Allocations:** kiln **0** per frame in `zero_alloc` (llvmpipe; RTX on
Windows, all features) and in the window (20,000 uncapped frames). The
recording's buffers reserve 1.5 MB at startup.

**Edit-to-run** (D28; touch and rebuild, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.40 s | 0.38 s | 0.42 s | 0.40 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.46 s | 0.45 s | 0.48 s | 0.46 s | 5 s |
| Engine (`crates/replay/src/recording.rs`) | 0.48 s | 0.47 s | 0.49 s | 0.48 s | 5 s |

**Not checked by hand at the machine yet:** F5, F6, F9 and F10 in the
window (the unit tests drive each through the real `Runner`), and the
status line's look.

**CI follow-up (2026-12-09).** Phase 7's push (20ead67) failed once on
Linux: `kiln-render`'s `gpu` test program died of a segfault (SIGSEGV)
inside the driver (llvmpipe), with no sign of which test. The same file
passed in every other push, Phase 8's included, and 500 runs here on 8,
4 and 2 cores never crashed. kiln has no `unsafe` there, so the fault is
in wgpu or Mesa. The test framework ran the tests on several threads at
once and left their shared, static GPU open when the program exited,
both known ways to trip llvmpipe. The program is now `harness = false`:
it runs the tests one at a time on one GPU, waits for the GPU after
each, prints each name before it starts, carries on past a failure and
reports them all, and closes the GPU before exiting. Same speed (0.5 s).
If it crashes again, the log names the test.

---

## D66. The job system: kiln's own pool, work handed out as chunks of a range

*2026-12-09, Phase 9 research.* Scratch programs, release builds,
`target-cpu=native`, run on Linux (WSL2) and as native Windows `.exe`s,
**only while the machine was idle**: another project's test run on the
same machine lifted p99s to 4–10 ms, so the scripts waited for 30 s of
>92% idle before each run.

**Question:** how should work reach the worker threads, and is kiln's own
pool worth having next to `rayon`, Rust's standard thread pool?

**Per-job cost of five designs** (M independent jobs on 8 threads: 7
workers plus the calling thread, which helps; ns per job, best of 30;
Linux / Windows):

| Design | Empty jobs (M = 100,000) | 26 ns jobs | Allocations per run |
|---|---|---|---|
| A plain loop on one thread (reference) | 0.8 / 0.8 | 25.9 / 25.4 | 0 |
| **One shared counter: each thread claims the next index with one atomic add** | **13.9 / 9.3** | 15.2 / 15.7 | **0** |
| Per-thread work-stealing deques (`crossbeam-deque`, batch steals) | 16.9 / 14.5 | 4.8 / 5.5 | 2–58 |
| One `Mutex<VecDeque>` | 41.5 / 60.4 | 63.5 / 95.2 | 0 |
| A lock-free shared queue (`crossbeam` `Injector`) | 170 / 143 | 140 / 151 | 1,587 |
| `rayon::scope` + `spawn` per job | 153 / 126 | 165 / 161 | **1 per job** |
| `rayon` `par_iter` (splits a range in halves, recursively) | 0.3 / 0.2 | 3.4 / 3.4 | 0 |

One job per item is the wrong shape at any cost: every design but
`rayon`'s range splitting costs more per job than a monster's update
takes. So kiln never makes one job per item. It hands out **chunks of a
range**: the caller says "items 0..100,000 in chunks of 1,024", and each
thread claims the next chunk number with one atomic add (~10–15 ns per
chunk, 1% of a 1.4 µs chunk). Like a web server's worker pool taking
requests from one queue, except the "queue" is a counter.

**Scaling: a `parallel_for` over 100,000 monsters** (a 48-byte struct;
"light" is an effect tick, ~1.35 ns an item; "heavy" ~250 ns an item;
best of 50; speed-up over a plain loop; Linux / Windows):

| Threads | Light, chunks of 1,024 | Light, `rayon` `par_iter_mut` | Heavy, chunks of 256 | Heavy, `rayon` |
|---|---|---|---|---|
| 1 | 0.99× / 0.99× | 0.84× / 0.96× | 1.01× / 1.00× | 0.99× / 0.99× |
| 2 | 1.89× / 1.86× | 1.22× / 1.83× | 2.01× / 1.99× | 1.92× / 1.99× |
| 4 | 3.66× / 3.62× | 1.36× / 3.36× | 4.03× / 3.95× | 3.96× / 3.97× |
| **8** | **6.18× / 6.86×** (21.8 / 19.7 µs) | **0.92× / 0.96×** (146 / 141 µs) | **8.09× / 7.95×** | 7.02× / 7.95× |
| `std::thread::scope`, 8 spawns | 0.43× / 0.51×, 25 allocations | | 7.5× | |

- Heavy work scales to 8 cores either way. **Light work at 8 threads
  is where `rayon` falls apart:** 0.92–0.96× (slower than one thread) in
  the idle runs, 3.84× in an earlier run. Its workers fall asleep
  between calls and wake while the work is being split. The same light
  loop on kiln's pool runs in 20–22 µs.
- Chunk size matters a little: light work wants chunks of 1,024–4,096
  items (256 costs 10–15% more), heavy work wants 256 (4,096 leaves
  threads idle at the end).
- Starting threads per call (`std::thread::scope`) costs ~270–310 µs and
  25 allocations: only usable for work that takes many milliseconds.

**Decision:**
- **A new crate, `kiln-jobs`**: a fixed pool of worker threads started
  once, **one worker fewer than the cores** (7 here), plus the calling
  thread, which always works on its own job instead of waiting (D67).
- **Work is a range cut into chunks**, claimed with one atomic add per
  chunk. One job runs at a time (the main thread's); a job started from
  inside a job runs inline on its thread (D68).
- **No `rayon`.** It is the right tool for heavy work, and as fast
  there, but it is 7× slower than kiln's pool on light 8-thread work,
  allocates per spawned job, wakes its sleepers ~12× slower (D67) and
  sums floats differently run to run (D69).
- **Not in this pool:** long work such as loading assets (Phase 11). It
  would hold frame jobs up behind it. It gets its own thread(s) at a
  lower priority.

**Sources:** rayon-core 1.13 source (`sleep/mod.rs`,
<https://github.com/rayon-rs/rayon/blob/main/rayon-core/src/sleep/README.md>);
Godot 4's `WorkerThreadPool` claims a group task's items with one atomic
counter (<https://github.com/godotengine/godot/blob/master/core/object/worker_thread_pool.cpp>);
enkiTS splits a parallel-for into N×(N−1) parts
(<https://github.com/dougbinks/enkiTS>); Unity's `IJobParallelFor` batch
sizes (<https://docs.unity3d.com/Manual/job-system-overview.html>);
Christian Gyrling, "Parallelizing the Naughty Dog Engine Using Fibers",
GDC 2015 (<https://gdcvault.com/play/1022187/Parallelizing-the-Naughty-Dog-Engin>).

---

## D67. Waking the workers: one wakes two, a short spin, then sleep

*2026-12-09, Phase 9 research.*

**Question:** between jobs, workers either spin (burning a core, ready
in nanoseconds) or sleep (free, but someone must wake them). How long
should they spin, and who wakes whom? D19 measured ~27 µs per wake
under WSL2; native Windows wasn't measured until now.

**Waking one sleeping worker** (std's `park`/`unpark`: a futex on Linux,
`WaitOnAddress` on Windows): **1.4 µs on Windows, 15.7 µs under WSL2.**
The caller pays for each wake it makes.

**Round trip of an 8-chunk job after the pool sat idle for 300 µs**
(µs, p50 / p99 of 400; Linux / Windows):

| Who wakes the 7 workers | Trivial chunks | 8 chunks × 57 µs (ideal 57) |
|---|---|---|
| The caller wakes all 7 (`unpark` each) | 106 / 9.5 | 160 / 69 |
| The caller wakes them with a `Condvar` | 101 / 8.8 | 157 / 72 |
| A chain: the caller wakes one, each woken worker the next | 15.7 / 1.5 | 181 / 87 |
| **A tree: the caller wakes one, each woken worker two more** | **15.7 / 1.4** | **151 / 73** |
| `rayon` | 439 / 17.0 (p99 757 / 192) | 634 / 77 |
| `std::thread::scope` | 267 / 269 | |

After 2 ms of sleep everything is slower (Windows: tree 141, all-at-once
129, `rayon` 150 µs for the 57 µs job): idle cores drop into deep sleep
states and take tens of µs to come back.

**How long to spin before sleeping** (a frame-like test: 3 ms of other
work, then 4 × (100 µs of serial work + a parallel heavy update of 10,000
monsters); µs per frame, p50 / p99 of 300; Linux / Windows):

| Tree wake, spin for | p50 | p99 |
|---|---|---|
| 0 µs | 2,320 / 2,034 | 2,897 / 2,430 |
| **10 µs** | **2,320 / 2,037** | **2,765 / 2,459** |
| 30 µs | 2,360 / 2,089 | 2,791 / 2,811 |
| 100 µs | 2,326 / 2,068 | 3,584 / 2,822 |
| All-at-once wake, spin 2 ms | 2,121 / 2,142 | 3,564 / **7,538** |
| `rayon` | 4,668 / 2,192 | 5,830 / 2,905 |
| One thread | 10,872 / 10,439 | 12,340 / 11,875 |

- **Long spins hurt.** With 7 workers plus the main thread spinning,
  every core is busy, so when Windows needs a core for anything else (the
  compositor, a driver, the WSL VM) it takes one of ours, sometimes the
  main thread, for a whole scheduler slice: p99s of 0.5–1.2 ms in the
  trivial test with 500 µs spins, 7.5 ms in the frame test with 2 ms.
- A short spin catches back-to-back jobs (cull, then sort) for almost
  nothing; beyond ~30 µs the p99 grows.

**Using every core is fragile too** (workers already awake; 8 × 57 µs
of work cut into k chunks; µs p50 / p99; Windows):

| Threads | 8 chunks | 32 chunks | 128 chunks |
|---|---|---|---|
| 6 | 115 / 149 | 86 / 142 | 80 / 123 |
| 7 | 115 / 1,066 | 72 / 167 | 69 / 205 |
| 8 | 58 / 439 | 58 / 261 | 69 / 2,338 |

With exactly one chunk per thread, any thread the OS pauses doubles the
job's time. **Several chunks per thread** let the others take up the
slack.

**Decision:**
- **Tree wake**: the caller wakes one sleeping worker (1.4 µs on
  Windows) and starts on its own chunks at once; each worker that wakes
  wakes two more while unclaimed chunks remain. All 7 are up in three
  steps, and the caller never pays for more than one wake.
- **Spin 10 µs** after the last chunk, then park. A setting on the pool,
  so it can be re-measured per game.
- **7 workers + the caller on 8 cores** (cores − 1). On a 1-core machine
  there are no workers and jobs run inline.
- **Aim for at least 4 chunks per thread.** The default chunk size
  (when the caller doesn't give one) depends only on the item count,
  never on the thread count (D69): `max(n / 64, minimum)`, 64 chunks
  for 8 threads.
- Benchmarks of the pool record p99 as well as p50, and only on an idle
  machine.

**Sources:** rayon spins 32 rounds of `yield_now` before sleeping, one
`Condvar` per worker (rayon-core 1.13 `sleep/mod.rs`); forte spins 50 µs
(<https://docs.rs/crate/forte/latest/source/src/thread_pool.rs>);
enkiTS spins ~1,000 `rdtsc` ticks, then waits on a semaphore and wakes
*every* sleeper (<https://github.com/dougbinks/enkiTS/blob/master/src/TaskScheduler.cpp>);
`std::hint::spin_loop` docs (spin a bounded time, then block); `pause`
costs 65 cycles on Zen 2–5 (<https://uops.info/html-instr/PAUSE.html>);
Windows `SetEvent` wake ~22 µs on an i7-8750H
(<https://jkunstwald.github.io/posts/2020-02-14-thread-wakeup-benchmark>).

---

## D68. The API: borrow the caller's data, chunk by chunk (needs a small `unsafe` core)

*2026-12-09, Phase 9 research.* **The user approved the `unsafe`
exception (2026-12-09).**

**What a game writes** (names follow the build; the shape is decided):

```rust
// In update: tick every monster's effects on all cores.
ctx.jobs.for_each(&mut self.monsters, |m| m.tick_effects(dt));

// Chunks, with per-chunk scratch memory and results kept by chunk number.
ctx.jobs.for_each_chunk(&mut self.monsters, 1024, |job, chunk| {
    let near = job.arena.alloc_slice_fill_with(chunk.len(), |_| 0u16);
    // ...
});

// Read one slice, write another (culling, building instance data).
ctx.jobs.map_into(&self.monsters, &mut self.instances, |m| m.instance());
```

- The closures **borrow** the game's data in place (`&mut self.monsters`)
  with no `Arc`, no copying and no `'static`: the call returns only after
  every chunk has finished, as `std::thread::scope` does. The borrow
  checker still proves no two chunks write the same item: each closure
  gets its own `&mut [T]`.
- A job started from inside a job, or from a thread that isn't the
  pool's owner, runs inline on that thread: no deadlock, same result.
- A panic in a chunk is caught; the other chunks finish; the panic
  carries on in the caller.
- Each running chunk gets `job.arena`, its thread's scratch arena (D70),
  and `job.index`, the chunk number. It is **not** told which thread
  runs it, so results can't depend on that (D69).
- `Jobs` is a concrete type (no wgpu or winit in sight, D28); its
  methods are generic, so a game's closures compile into the game.

**Why `unsafe` is needed.** Two things in the pool can't be proved by
the compiler, and every pool that lends stack data has them:
1. Handing the persistent workers a closure that borrows the caller's
   stack. The compiler can't see that `run` waits until no worker can
   still touch it, so the borrow must be cast to a raw pointer, as
   `std::thread::scope` does inside std.
2. Cutting one `&mut [T]` into chunks that different threads claim by
   number: the same as `slice::chunks_mut`, except the chunk is chosen
   at run time by an atomic counter.

About six `unsafe` blocks in one file, each with a `// SAFETY:` comment.

**Options:**

| | Cost (D66, D67) | `unsafe` in kiln |
|---|---|---|
| **kiln's own pool, `unsafe` allowed in `kiln-jobs` only** | 6.2–6.9× light, 8× heavy; 1.4 µs wake; 0 allocations | ~6 blocks, fenced like `kiln-alloc` |
| `rayon` (its `unsafe` is inside the library) | 0.92–0.96× light at 8 threads; 17 µs wake (p99 192); a float sum differs run to run | none |
| `std::thread::scope` per call | ~270 µs and 25 allocations a call | none |

**Recommendation:** allow `unsafe` in `kiln-jobs`, fenced the way
`kiln-alloc` is (`#![allow(unsafe_code)]` in that crate alone, a
`// SAFETY:` comment on every block, the rest of the workspace still
denies it). Tests: the unit and property tests on every run, plus a
stress test (millions of tiny jobs, random sizes and nesting, panics)
that also runs under Miri (Rust's checker for undefined behaviour,
which needs a nightly toolchain installed beside the pinned one). The
fallback, if the answer is no: `rayon`, with the speed cost in the
table.

**Decision** (the user's, 2026-12-09): **`unsafe` is allowed in
`kiln-jobs`**, fenced as recommended. The exceptions are now
`kiln-alloc`, `kiln-jobs` and the `rdtsc` line in `kiln-trace` (D9).

---

## D69. Determinism: chunks fixed by the item count, results kept by chunk number

*2026-12-09, Phase 9 research.*

**Question:** D61 requires that threads combine results in a fixed
order. Does a parallel sum come out the same every run?

**Evidence** (sum of 1,000,000 random `f32`s, 200 runs, distinct answers;
Linux / Windows):

| Method | Distinct sums |
|---|---|
| `rayon` `par_iter().sum()` | **39 / 38** (64 on a busy machine) |
| `rayon` `fold` + `sum`, `with_min_len(4096)` | 16 / 16 |
| **Chunks of 4,096, each chunk's sum stored at its chunk number, added in order** | **1 / 1**, across 1, 2, 4 and 8 threads × 50 runs |

Floating-point addition isn't associative: `(a + b) + c` and
`a + (b + c)` can differ in the last bit. `rayon` documents this ("the
results are not fully deterministic"): where it splits a range depends
on which threads are free. One last-bit difference is enough to make a
replay diverge (D61).

**Decision:**
- **Chunk boundaries depend only on the item count and the chunk size
  the caller gives**, never on the number of threads. A game then
  computes the same thing on a 4-core laptop and a 16-core desktop, so
  replays and lockstep co-op (D63) agree across machines.
- **Results are combined by chunk number**, never in the order chunks
  finish. `Jobs` gives helpers that do it: a reduction stores each
  chunk's result in its slot and folds the slots in order on the
  calling thread.
- `job.index` (the chunk number) is the only identity a chunk gets.
- The sandbox's cross-OS replay test (D61) must still pass with its
  simulation on the pool, and a new test runs the same jobs on 1, 2, 4
  and 8 threads and compares the state hashes.
- **Each worker checks `denormals_work()`** (2.4 ns, D61) when it starts
  and each time it wakes. If a library turned flush-to-zero on in a
  worker, the runtime reports it the same way as for the main thread.

**Sources:** rayon's `ParallelIterator::sum` docs
(<https://docs.rs/rayon/latest/rayon/iter/trait.ParallelIterator.html>);
an f64 `par_bridge().sum()` differing by 1 ULP between runs
(<https://github.com/tuned-org-uk/arrowspace-rs/issues/170>).

---

## D70. The frame arena: one bump arena per thread, in `kiln-alloc`

*2026-12-09, Phase 9 research.*

**Question:** "zero heap allocations per frame" works today because every
buffer is reserved up front. Flexible game code (a list of the monsters
in range, a path, a temporary sort) wants scratch memory that costs
nothing. An arena is a block handed out by moving an offset forward and
thrown away whole: like a request-scoped buffer that a web server drops
when the request ends.

**Evidence** (ns per operation, best of 30; Linux / Windows):

| Operation | `mimalloc` (the heap, D26) | **Bump arena, one thread** | `bumpalo` 3.x | Arena with an atomic offset |
|---|---|---|---|---|
| 64-byte value | 4.1 / 4.1 (allocate + free) | **0.77 / 0.77** | 1.37 / 1.39 | 4.0 / 4.0 |
| Copy of 100 `u32`s | 5.2 / 5.2 | **2.9 / 2.8** | 3.7 / 3.6 | |
| `Vec` with room for 100, 100 pushes | 25.0 / 27.2 | **23.8 / 23.6** | | |
| `Vec::new`, 100 pushes (grows 4 times) | 79–111 / 105–107 | **44.6 / 44.4** | | |

| 8 threads at once, 64-byte values | ns per op (slowest thread) |
|---|---|
| One shared arena, atomic offset | **90–100** (25–40× worse than per thread) |
| One arena per thread | 2.4 / 5.5–6.7 (bounded by writing 51 MB of fresh memory, not by the arena) |
| `mimalloc` allocate + free, per thread | 4.3 / 4.6 |

- A bump allocation costs **5× less than the heap**, and a growing
  `Vec` 2× less (`bumpalo` is ~1.8× slower than a fixed block: it checks
  for growing into a new chunk on every call).
- **One shared arena is ruinous** with several threads (D15's lesson
  again: one contended cache line). Even uncontended, its atomic add
  (4.0 ns) erases the arena's advantage.
- **Rust 1.100 has stable `std::alloc::Allocator`.** Checked on the
  pinned compiler: `Vec::new_in` / `Vec::with_capacity_in` with a
  custom allocator build without a feature flag. So arena memory holds
  an ordinary `Vec<T, &Arena>` with its full API, with no copy of
  `Vec` to maintain.

**Decision:**
- **`kiln_alloc::Arena`**, a bump allocator over blocks reserved up front:
  `alloc(value)`, `alloc_slice_copy`, `alloc_slice_fill_with`,
  `Vec::new_in(&arena)` (an `Allocator` impl; a `Vec` that grows as the
  arena's last allocation grows in place), `reset(&mut self)`.
  Allocations borrow the arena, and `reset` takes it mutably, so the
  borrow checker refuses any use of arena memory after a reset. The
  `unsafe` lives in `kiln-alloc`, where it is already allowed.
- **`alloc` takes only `Copy` values** (they have nothing to clean up):
  an arena never runs destructors, so a `String` stored in one would
  leak its heap memory. A `Vec<T, &Arena>` still drops its own
  elements.
- **One arena per thread, never shared.** `Arena` is `Send` but not
  `Sync` (its offset is a plain `Cell`). The runtime owns the main
  thread's **frame arena**, reset at each frame's start and lent to the
  game as `ctx.arena` in `update` and `render`. Each worker owns one,
  lent to each chunk as `job.arena` and reset when the job ends: scratch
  can't escape a chunk, and results go into the caller's own slices,
  kept by chunk number (D69).
- **When an arena is full** it adds a block from the heap. That is a
  counted kiln allocation (it shows in the overlay and fails
  `zero_alloc`), and the block is kept, so a frame that needed more once
  never allocates for it again. Size and high-water mark are trace
  counters. Default sizes are a `Config` setting (starting points: 4 MB
  for the main thread, 1 MB per worker).
- Arena memory is counted apart from the heap: the blocks are one
  allocation each at startup; what is handed out inside them is
  reported as the arena's own counters.

**Sources:** bumpalo (<https://docs.rs/bumpalo/latest/bumpalo/struct.Bump.html>:
`alloc(&self) -> &mut T`, `reset(&mut self)`, `Send` but not `Sync`,
never runs `Drop`); Nick Fitzgerald, "Always Bump Downwards"
(<https://fitzgen.com/2019/11/01/always-bump-downwards.html>); Frostbite,
"Scope Stacks" (a per-thread linear scratch allocator,
<https://media.contentapi.ea.com/content/dam/eacom/frostbite/files/scopestacks-public.pdf>);
Rust's `Allocator` trait (<https://doc.rust-lang.org/std/alloc/trait.Allocator.html>).

---

## D71. Workers in the profiler and the debug draw

*2026-12-09, Phase 9 research.*

**Evidence:** `kiln_trace::flush_thread` hands a thread's zones to the
collector under its lock (ns, p50 / p99 of 5,000, worst thread;
Linux / Windows):

| | p50 | p99 |
|---|---|---|
| 1 thread, 4 zones | 30 / <100 | 960 / 200 |
| 8 threads at once, 4 zones each | 40 / 200 | **52,173 / 10,500** |
| 8 threads at once, 32 zones each | 80 / 300 | **122,198 / 22,900** |

Eight threads flushing at the same moment queue on the lock, and a
thread descheduled while holding it holds everyone up: tens of µs.

**Decision:**
- Workers are named `job 0` … `job 6` (one Perfetto row and one flame
  chart row each), and record one zone per job they take part in. A
  zone costs ~16 ns (D11), well under 2% of a chunk.
- **A worker flushes its zones and its debug-draw queue when it goes
  idle**, after its spin and before it sleeps: never on the caller's
  path, and the workers go idle at different moments. The collector
  places zones by their timestamps, so a late flush still lands in the
  right frame.
- `kiln-jobs` sits below `kiln-debug`, so the runtime gives the pool
  two plain function hooks: on a worker's start
  (`debug::reserve_thread`) and on going idle (`debug::flush_thread`).
- Counters per frame: jobs run, chunks, and the time workers spent
  asleep or spinning, so the overlay can show how busy the pool was.

---

## D72. Phase 9 as built

*2026-12-09.* What was built from D66–D71, and where the build differs
from or adds to them.

**`kiln_alloc::Arena`** (D70), `crates/alloc/src/arena.rs`:
- `Arena::new(bytes)`, `alloc(value)`, `alloc_slice_copy`,
  `alloc_slice_fill_with`, `alloc_slice_fill`, `alloc_str`, `vec()`,
  `vec_with_capacity(n)` (a `Vec<T, &Arena>` through std's stable
  `Allocator`, confirmed on 1.100.1), `reset(&mut self)`, and `used`,
  `capacity`, `high_water`, `blocks_added`. Values must be `Copy`.
  `Send`, not `Sync`.
- It **bumps upwards**, not downwards as Fitzgerald's article recommends:
  only an upward arena can grow its newest `Vec` in place, which D70
  wanted. The cost is one add and one compare more; it still measures
  0.89–0.91 ns (D73). Dropping or shrinking the newest allocation gives
  its room back.
- Blocks are 64-byte aligned; room for 16 is reserved up front. When full
  it moves to a later block that fits or adds one, at least as large as
  the first (one counted heap allocation), kept across resets.
- The fix for the known `cargo doc` issue: the crate docs no longer link
  to `backtraces`, which exists only with that feature.

**`kiln-jobs`** (D66–D69, D71), a new crate (layer 1: math, trace,
alloc):
- `Jobs::new(&JobsConfig)` starts `workers` threads (`None`: cores − 1)
  named `job 0` … `job N`, each with its own `Arena` (1 MB), and returns
  once they have all started, so their start-up allocations are done.
  `JobsConfig` also holds the spin (10 µs), the caller's arena (1 MB) and
  two hooks, `on_start` and `on_idle`.
- The calls, as D68 sketched them: `for_each(&mut items, |item|)`,
  `for_each_chunk(&mut items, size, |job, chunk|)`,
  `map_into(&src, &mut dst, |x| y)`, plus
  `map_chunks_into(&src, size, &mut out, |job, chunk| r)` (one result per
  chunk, stored by chunk number) and
  `reduce(&items, size, identity, map, fold)` (folds those results in
  chunk order on the caller, the per-chunk slots in the caller's arena),
  and `run(chunks, |job|)` for work that isn't a slice. A `Job` has
  `index`, `start` (first item), `chunks` and `arena`.
- **Named jobs:** `jobs.named(&CULL)` with
  `static CULL: JobName = JobName::new("cull")` names the job's zones,
  on every worker's row and around the caller's call. D71 had one zone
  name for all jobs; the trace is much easier to read when each job
  says what it is. A `static` because a zone name's id is found once.
- `default_chunk(n) = max(n / 64, 256)`; `MIN_CHUNK = 256`; `chunk_count`.
- `JobStats` (jobs, inline jobs, chunks, chunks run by workers, wakes,
  spin and sleep time), `Jobs::denormals_work`, `is_worker()`.
- **The protocol** (`pool.rs`): the caller writes the task (an erased
  pointer to its closure, the chunk count), resets `next` and `done`,
  sets `open`, bumps the `epoch` and wakes one sleeper, then claims
  chunks itself. A worker counts itself in `active`, checks `open`,
  reads the task, wakes two more sleepers while chunks remain, and
  claims chunks. Each chunk ends with `done += 1`.
- **One change from the obvious design:** the caller returns as soon as
  `done` reaches the chunk count; it does *not* wait for every worker to
  leave the job. A worker still inside can only claim numbers past the
  end, and never touches the closure again. The wait for `active == 0`
  moves to the start of the *next* job, where it is almost always
  already true. Waiting at the end would let one worker descheduled
  between its last chunk and its exit hold the caller for a whole OS
  time slice (milliseconds).
- **`unsafe`:** 7 blocks and 3 `unsafe impl`s, all in `pool.rs` (D68
  guessed ~6), each with a `// SAFETY:` comment: writing and reading
  the task, calling the erased closure (3), cutting the slice into
  chunks, and `Sync`/`Send` for the shared state and the slice pointer.
  `lib.rs` keeps the workspace's `deny`.
- **Nesting can't happen.** D68 said a job started inside a job would
  run inline. `Jobs` is not `Sync` (it holds `Cell`s), and a job's
  closure must be `Sync`, so a chunk can't capture its own pool: the
  compiler refuses it. Jobs of one chunk, and pools with no workers,
  run inline on the caller.
- **Panics:** each chunk runs under `catch_unwind`; the first panic is
  kept, the other chunks run, then it carries on in the caller. The
  caller's own chunks are caught too, so it never unwinds while workers
  still use its data.
- **Waking** (D67): workers spin 10 µs (checking the clock every 32
  spins), then run `on_idle` and flush their trace zones, then mark a
  bit in `sleeping` and park. The caller wakes one, each worker that
  comes in wakes two. Measured against the caller waking two or all
  seven (D73): waking all seven is steadier at p50 for one-chunk-per-
  thread jobs but worse at p99 and costs the caller every wake, so the
  tree stays.

**The runtime:** `Config::jobs` (a `JobsConfig`; `KILN_WORKERS=n`, also
forwarded to Windows `.exe`s) and `Config::frame_arena` (4 MB). The
runtime owns the `Jobs` (its hooks are `kiln_debug::reserve_thread` and
`flush_thread`) and the frame `Arena`; `UpdateCtx` and `RenderCtx` lend
`jobs: &Jobs` and `arena: &Arena`. Each frame starts by resetting the
arena (so `render` still sees what the frame's ticks put there) and by
recording counters: `frame arena KB`, `jobs`, `job chunks`,
`job chunks on workers`, `workers spinning us`, `workers asleep us`. The
denormals check now covers the workers too. `kiln` re-exports
`kiln::jobs`, `Jobs` and `Arena`; its `trace` feature turns on
`kiln-jobs/trace`.

**Debug draw from workers:** a worker hands its shapes over when it goes
idle, so shapes a chunk queued during a tick usually join that tick's.
One handed over after the tick ended shows with the next frame's
shapes instead: it is debug drawing, so this is left as is.

**The sandbox:** its hand-made worker thread is gone. Each tick it now
runs a **crowd of 100,000 monsters** with the target game's effects
(poison, slow, drain; random events from `hash64(seed, tick, id)`, so
the order chunks run in doesn't matter) in chunks of 2,048, then a
second job hashes each chunk and totals its health
(`map_chunks_into`); `hash_state` writes the 49 chunk hashes and the
total. The fake work (sum, sort, transform, visible count) is on the
pool too. Chunk 0 debug-draws crosses on 32 monsters and says which
thread ran it. The help panel shows the crowd and the thread count.

**Tests:**
- `kiln-alloc`: 7 arena tests (alignment, reset and high water, overflow
  adds one kept block, a `Vec` grows in place only while newest,
  dropping the newest gives room back, a `Vec` drops its elements,
  random allocations never overlap).
- `kiln-jobs`: 15 unit tests (every item once for random sizes and
  thread counts; chunk numbers; `map_into`; results by chunk number;
  **a float sum gives one answer on 1, 2, 4 and 8 threads**; **60 ticks
  of 100,000 monsters give bit-identical state on 1, 2, 4 and 8
  threads**; panics; the arena per chunk; sleeping workers wake; stats;
  no workers; named jobs); `stress` (20,000 random jobs per pool size,
  with panics and short spins so workers also sleep between jobs);
  `zero_alloc` (a `harness = false` program: 2,000 jobs with sleeps and
  wakes make 0 heap allocations, process-wide).
- **Miri** (`cargo +nightly miri test`, nightly 2026-12-09): the 15 unit
  tests, `stress` over 8 thread schedules
  (`MIRIFLAGS=-Zmiri-many-seeds=0..8`) and the arena tests: no undefined
  behaviour, no data race. A new CI job runs them on that nightly.
- `kiln-runtime`: the game gets the pool and the frame arena; a frame's
  first tick finds the arena empty, later ticks see the earlier ones'.
- The sandbox's `replay` test: the flight, **re-recorded on Windows**
  with the crowd, replays bit-identically on Linux and Windows, and also
  on pools of 1, 2, 4 and 8 threads. **It can fail:** making the hash
  job's chunk size depend on the thread count diverges at tick 0 on 1
  thread.


**Amended (D93, P2):** a worker now claims a chunk before its tree wake, and the caller yields while late workers leave; "almost always already true" didn't hold.

---

## D73. Phase 9 measurements

*2026-12-09.* `cargo bench -p kiln-jobs` and `-p kiln-alloc` on Linux
(WSL2) and as Windows `.exe`s, each run after 30 s of >92% idle in
`/proc/stat`; the sandbox in its window on Windows (RTX, release,
uncapped, 2,000 frames).

**A warning about "idle".** `/proc/stat` sees only the WSL2 VM. One run
on an idle-looking machine gave 6.6–7.0× at 8 threads where the runs
before and after gave 7.9–8.5×: something on the Windows side held a
core for the whole run. Before this was caught, a sandbox run during
another project's test suite (vitest on most cores) put a tick at 1,126
µs and a worker's zone at 578 ms. Benchmarks of the pool need the
Windows side quiet too; take the best of several runs.

**Scaling: a parallel-for over 100,000 monsters** (48 bytes; "light" is
an effect tick, 3.2 ns an item; "heavy" 52 ns; best of 50; speed-up over a
plain loop; Linux / Windows, typical runs):

| Threads | Light, chunks of 2,048 | Light, default chunk (64 chunks) | Heavy, chunks of 256 |
|---|---|---|---|
| 1 | 1.08× / 1.11× | 1.08× / 1.11× | 1.00× / 1.00× |
| 2 | 2.17× / 2.29× | 2.20× / 2.30× | 2.00× / 1.99× |
| 4 | 4.34× / 4.42× | 4.43× / 4.51× | 4.00× / 3.97× |
| **8** | **7.88× / 8.35–8.46×** (40.9 / 37.8 µs) | 7.81× / 8.42–8.57× | **7.90× / 7.90–7.92×** |
| 8, a core busy elsewhere | 6.95× / 6.57× | 7.76× / 7.51× | 6.91× / 6.79× |

- **Phase 9's "done when" is met:** 100,000 items scale near-linearly to
  8 cores (light work slightly above 8×: the pool's chunked loop
  compiles a little better than the plain one, as the 1-thread row
  shows), with 0 heap allocations.
- With a core busy elsewhere, 64 chunks lose much less than 49: D67's
  "several chunks per thread" again.

**Per-job cost** (7 workers awake, best of 30; Linux / Windows):

| | Per job | Per chunk |
|---|---|---|
| Empty job of 8 chunks | 1.0–1.2 µs / 1.0–1.3 µs | 127–156 ns |
| Empty job of 64 chunks | 1.8–2.0 µs / 1.9–2.3 µs | 29–36 ns |
| Empty job of 1,000 chunks | 14.6–15.2 µs / 14.7–17.4 µs | **14.6–17.4 ns** (D66: 10–15) |
| One chunk (runs inline) | 1.0–1.1 ns | |

A job costs about 1 µs before its first chunk: the caller and seven
workers trade a handful of cache lines (`open`, `epoch`, `active`,
`next`, `done`). Below ~20 µs of total work a job doesn't pay.

**Waking** (an 8-chunk job after the pool sat idle; µs, p50 / p99 of
400; Linux / Windows):

| Idle for | Trivial chunks | 8 × 57 µs (ideal 57) |
|---|---|---|
| 300 µs | 15.7 / 37 ; **1.5–1.6 / 6–37** | 154 / 377 ; 115 / 216–501 |
| 2 ms | 16.4 / 37 ; 3.0–3.8 / 23–29 | 187 / 487 ; 98–112 / 159–182 |

As D67 measured (1.4 µs and 15.7 µs). The 8 × 57 µs case is slower
than D67's 73 µs on Windows; a probe timed when each chunk started:

| Chunk start (p50, Windows, 300 µs idle) | 1st (caller) | 2nd | 4th | 8th |
|---|---|---|---|---|
| µs after the job began | 1.7 | 11.2 | 18.1 | 26.3 (p90 65) |

**The wake call costs 1.4 µs, but a sleeping worker takes ~10 µs to start
running** (its core leaves a power-saving state). With exactly one chunk
per thread, a late worker means the caller runs a second chunk: 2 × 57.
Waking more from the caller, on an idle machine (p50 µs, two rounds of
400 each, 300 µs / 2 ms idle):

| The caller wakes | p50 | p99 |
|---|---|---|
| 1, each worker 2 more (built) | 76–116 / 88–91 | 136–146 |
| 2 | 117 / 90–117 | 143–307 |
| all 7 | 70–76 / 76–77 | 161–219 |

Waking all seven helps this worst case at p50, but its p99 is worse and
the caller pays every wake before its own work: 7 × 1.4 µs on Windows,
7 × 15.7 µs under WSL2 (D67: 9.5 and 106 µs for a trivial job). **The
tree stays**; the fix for this case is D67's rule, at least 4 chunks
per thread.

**D67's frame-like test** (3 ms other work, then 4 × (100 µs serial +
heavy update of 10,000); µs p50 / p99 of 300; Linux / Windows):

| | p50 | p99 |
|---|---|---|
| One thread | 2,527 / 2,528–2,568 | 3,947 / 3,417–3,869 |
| 8 threads, spin 0 | 1,095 / 901–918 | 1,577 / 1,145–1,271 |
| **8 threads, spin 10 µs** | 1,094 / 915–964 | 1,640 / 1,300–1,641 |
| 8 threads, spin 100 µs | 1,106 / 936–947 | 1,777 / 1,338–1,644 |

Spin length barely matters here; 10 µs stays (D67).

**The arena** (ns per operation; Linux / Windows; the heap is mimalloc
under `CountingAlloc`):

| | Heap | Arena |
|---|---|---|
| A 64-byte value | 4.78 / 6.83 | **0.89 / 0.91** |
| Copy of 100 `u32`s | 6.57 / 7.96 | 3.47 / 3.56 |
| `Vec` with room for 100, 100 pushes | 43.2 / 43.5 | 35.9 / 35.8 |
| `Vec::new`, 100 pushes (grows) | 92.1 / 102.6 | **56.6 / 54.4** |
| `reset` | | 0.93 / 0.62 |

As D70 measured (0.77 ns in scratch, which didn't count the reset): 5–7×
cheaper than the heap for a value, 1.7–1.9× for a growing `Vec`.

**The sandbox in its window** (Windows, RTX, release, uncapped, idle
machine; average over the run's ticks):

| Zone (main thread) | 1 thread (`KILN_WORKERS=0`) | 8 threads | Speed-up |
|---|---|---|---|
| A whole tick (`update`) | 1,449 µs | **291 µs** | 5.0× |
| crowd (effects), 100,000 monsters | 534 | 109 | 4.9× |
| crowd (hash + health) | 277 | 51 | 5.5× |
| ai (sort chunks) | 617 | 113 | 5.5× |

Short jobs (~100 µs) don't reach the benchmark's 8×: between them the
main thread does serial work longer than the 10 µs spin (copying the
100,000 numbers to sort, for one), so the workers sleep and each job
pays a wake (~10–25 µs until all are running). The trace shows it: each
`job N` row has one zone per job, 3.4–6.0 ms of them over the run, with
gaps where the main thread works alone. Frames: 0.16 ms p50, 0.51 ms
p99; **kiln 0 allocations per frame** in the window, and in
`zero_alloc` on llvmpipe and on the RTX.

**The loop** (`cargo bench -p kiln-runtime`): `Runner::frame` 84.5 ns at
144 Hz, 117 at 60 Hz, 146 at 30 Hz (Phase 8: 84 / 114 / 151). Resetting
the arena costs ~1 ns; the counters compile out without `trace`.

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.38 s | 0.36 s | 0.39 s | 0.38 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.43 s | 0.44 s | 0.46 s | 0.45 s | 5 s |
| Engine (`crates/jobs/src/pool.rs`) | 0.47 s | 0.48 s | 0.49 s | 0.49 s | 5 s |
| Engine (`crates/alloc/src/arena.rs`) | 0.62 s | 0.62 s | 0.62 s | 0.61 s | 5 s |

**Not checked by hand at the machine yet:** the job rows in the
overlay's flame chart and the crowd's debug crosses in the window (the
Perfetto export was checked with `trace_processor_shell`).

---

## D74. The mesh renderer is GPU-driven: instances live on the GPU, a compute pass culls them, one indirect draw per pipeline

*2026-12-09, Phase 10 research.* Scratch programs (`p10gpu`, `p10cpu`),
release builds, run as Windows `.exe`s on the RTX 5070 Ti (Vulkan and
DX12) and on llvmpipe. Offscreen 1920 × 1080, `Rgba16Float` colour,
`Depth32Float` reversed depth, a Lambert shader. GPU times are timestamp
queries, p50 of 120 frames after 20 warm-up frames, the CPU waiting for
the GPU after each frame. Recorded numbers come from two runs on an idle
machine (Windows at its ~10% background load, WSL2 >99% idle); runs
during a video call had matched the GPU times within 2–3%.

**Question:** a frame is "this mesh, this material, this transform" ×
100,000. Who decides what is visible (CPU or GPU), and how do the draws
reach the GPU?

**The scene:** 100,000 cubes in 8 mesh kinds, scattered over a
400 × 40 × 400 m box. Three cameras: *forward* (standing in the field,
28,007 visible), *overview* (above it, all 100,000 visible), *sky*
(looking up, 120 visible). GPU µs; Vulkan / DX12:

| Path | forward | overview | sky |
|---|---|---|---|
| No culling: 8 instanced draws of 12,500 | 446 / 463 | 474 / 490 | 419 / 441 |
| CPU culling, upload only the visible, 8 draws | 142 / 158 | 474 / 490 | 13.6 / 12.4 |
| **GPU culling** (compute) + 1 multi-draw-indirect: cull pass | **2.2 / 5.4** | 2.2 / 5.4 | 2.1 / 4.8 |
| … draw pass | 142 / 159 | 476 / 492 | 13.4 / 12.0 |
| … the whole frame (args reset, barriers, wgpu's checks) | 164 / 175 | 498 / 508 | 36 / 26 |

(Two runs on an idle machine agreed within 1%.)

- **Drawing what can't be seen costs real GPU time:** 100,000 cubes
  with none on screen still take 420 µs (2.4 million vertices run
  through the vertex shader). Culling is worth having.
- **The GPU culls 100,000 spheres in 2–5 µs.** The best CPU version
  takes 7–9 µs on all 8 cores, 36–53 µs on one (D80). And CPU culling
  has a second cost: the visible list changes every frame, so it must
  be rebuilt and uploaded every frame, static objects included.
  Uploads are the expensive part (D75).
- The GPU's count of visible objects matched the CPU's exactly in every
  view, on Vulkan, DX12 and llvmpipe.

**Multi-draw-indirect** ("indirect" means the draw's numbers, such as
how many instances, are read from a GPU buffer the cull pass wrote,
not from the CPU):
- **wgpu 31 needs no feature flag for it:** `MULTI_DRAW_INDIRECT` was
  removed in wgpu 27. Where a driver lacks it, wgpu loops over single
  indirect draws.
- **Each batch's region in the visible list starts at its
  `first_instance`**, which needs `INDIRECT_FIRST_INSTANCE`. The RTX
  (Vulkan, DX12) and llvmpipe have it. GL doesn't; there each batch
  gets its own draw, with the region's start as a dynamic uniform
  offset.
- **wgpu checks every indirect draw, even in release builds** (a small
  compute pass). Turning that off (`WGPU_VALIDATION_INDIRECT_CALL=0`)
  changed the whole frame by ≤6 µs. It stays on: on DX12, the check is
  also what makes `first_instance` reach the shader.
- One multi-draw against 8 separate `draw_indexed_indirect` calls: the
  same GPU and CPU time (30 µs to record and submit the frame on Vulkan,
  52 µs on DX12).
- I found no wgpu bug report, but wgpu's DX12 `draw_indexed_indirect_count`
  seems to skip the `first_instance` constant. kiln uses the plain
  (count-less) multi-draw, which the RTX ran correctly on DX12.

**An open question for the build: one big draw on DX12.** In D74's
table, DX12 is within 4% of Vulkan (8 draws of 12,500 instances). But a
*single* draw of many instances of one mesh was ~2× slower on DX12 in
every run: 100,000 cubes 623 against 332 µs, 28,007 cubes 200 against
123 µs (D77, D78). Not yet explained. The build's benchmark checks
whether kiln's batches avoid it. Vulkan stays the Windows default (as
wgpu already picks).

**What others do:** Bevy 0.16+ culls on the GPU per instance
(`mesh_preprocess.wgsl`, workgroups of 64, 5 frustum planes) and draws
with multi-draw-indirect. Niagara (Kapoulkine) culls on the GPU.
Godot 4 and Unity's BatchRendererGroup cull on the CPU across threads.

**Decision:**
- **Instances are GPU-resident.** Each has a slot in GPU buffers (a
  handle, D79). The CPU uploads a slot only when it changes: static
  scenery costs nothing per frame.
- **A compute pass culls every instance** against the camera's 5 planes
  (the far plane is at infinity, D5), using a bounding sphere per mesh.
  Visible instances are appended to their batch's region of a visible
  list, and the batch's indirect `instance_count` is bumped with an
  atomic add. The vertex shader reads `instances[visible[instance_index]]`.
- **One `multi_draw_indexed_indirect` per pipeline.** A *batch* is one
  pipeline + material + mesh, with one indirect args entry each. With
  no `INDIRECT_FIRST_INSTANCE`: one draw per batch.
- `kiln-math` gains a `Frustum` (planes from a view-projection, sphere
  test) for CPU-side queries and as the reference the GPU's culling is
  tested against.
- **The order inside a batch** follows the atomic adds. That is roughly
  instance order and varies a little run to run. The image can only
  differ between equal-depth fragments, and the simulation never sees
  it.
- **Later:** two-phase occlusion culling (Bevy's, Phase 16) needs
  exactly this layout; with CPU culling it would be out of reach.

**Sources:** wgpu 31 CHANGELOG, "Multi-draw indirect is now
unconditionally supported" (#8162,
<https://github.com/gfx-rs/wgpu/blob/v31.0.1/CHANGELOG.md>);
`wgpu-types/src/features.rs` and `instance.rs` (`VALIDATION_INDIRECT_CALL`
on in release); `wgpu-hal/src/dx12/command.rs` (the `first_instance`
root constant); Bevy 0.19.1 `crates/bevy_pbr/src/render/mesh_preprocess.wgsl`,
`build_indirect_params.wgsl`, and the 0.16 notes
(<https://bevy.org/news/bevy-0-16/>); Niagara's `drawcull.comp.glsl`
(<https://github.com/zeux/niagara>); Godot's `renderer_scene_cull.cpp`;
Unity BatchRendererGroup
(<https://docs.unity3d.com/Manual/batch-renderer-group-creating-draw-commands.html>).

---

## D75. Instance data: 48 bytes, position + rotation + scale + tint + four per-instance values, in a storage buffer; uploads are paid per byte

*2026-12-09, Phase 10 research.* Same programs and machine as D74.

**Question:** what does one instance look like on the GPU, and what
does it cost to get it there?

**The layout doesn't change GPU time** (D74's scene, no culling, data
already on the GPU; Vulkan GPU µs, forward / overview):

| Instance layout | Bytes | GPU µs |
|---|---|---|
| 3×4 affine matrix + tint + values, storage buffer | 64 | 446 / 474 |
| The same, as instance vertex attributes | 64 | 455 / 482 |
| Full `Mat4` + tint + values, storage buffer | 80 | 450 / 477 |
| **Position + uniform scale + quaternion + tint + values** (the shader rotates) | **48** | 449 / 476 |

(DX12: the same within 1.5%, 4% above Vulkan.)

Building the GPU record from the game's position/rotation/scale
(100,000 objects, µs, one thread / the pool, `x86-64-v3`): `Mat4`
221 / 35, 3×4 232 / 31, **position + quaternion 74–78 / 15–17**. With
`native` (AVX-512) the matrices take 2.5–3× longer (D80); the record
that just copies its fields doesn't care.

**Uploading is not cheap, and it is paid per byte.** CPU µs a frame
for 100,000 64-byte instances (6.4 MB), submit included; Vulkan / DX12:

| How | 100,000 | 28,000 | 10,000 |
|---|---|---|---|
| Build into a `Vec` on one thread, `queue.write_buffer` | 770 / 776 | 232 / 238 | 97 / 101 |
| Build into a `Vec` on the pool, one copy into the staging belt | 328 / 337 | 112 / 117 | 58 / 59 |
| **Each chunk builds 256 on its stack, copies them in one block (pool)** | **284–287 / 286–301** | **91–94 / 94–103** | **49–50 / 49–50** |
| Build each instance straight into the belt's mapped memory (one thread) | 10,054 / 10,113 | 2,827 / 2,827 | 1,020 / 1,018 |
| The same on the pool | 3,252 / 3,253 | 953 / 922 | 362 / 351 |

- **The copy into upload memory runs at ~23 GB/s and more threads
  barely speed it up** (copying each chunk's part on the pool saved
  4%): it is limited by the memory's bandwidth, not by the CPU. About
  2.9 µs per 1,000 64-byte instances. The GPU's own copy
  of those 6.4 MB takes 15.6 µs (Vulkan) / 6.7 µs (DX12).
- **Never build instance data in place in mapped memory:** 64-byte
  writes, one at a time, are 10–30× slower than building in normal
  memory and copying blocks of ≥16 KB. (That memory is uncached and
  write-combined; wgpu hands it out as a `WriteOnly` slice for that
  reason.)
- So upload size, not shader cost, decides the layout: 48 bytes is 25%
  less to send than 64, and 40% less than 80.

**Per-instance values** (the target games' poison, decay and slow looks):
a tint (`Color`, sRGB + alpha, 4 bytes) and four 0–1 values as
`Unorm8x4` (4 bytes): decay, effect 1–3. The material's shader decides
what they mean.

**Decision:**
- **The instance record is 48 bytes**, three 16-byte rows (a WGSL
  struct, array stride 48):

  | Bytes | Field |
  |---|---|
  | 0–11 | position, `f32 × 3` |
  | 12–15 | tint, `Color` (sRGB bytes) |
  | 16–31 | rotation, quaternion `f32 × 4` |
  | 32–43 | scale, `f32 × 3` (non-uniform allowed; the shader divides the normal by it) |
  | 44–47 | values, `Unorm8x4` |

  The mesh and material live in a separate 4-byte record per instance
  (its batch number), uploaded only when they change.
- **Storage buffers, not instance vertex attributes:** 1–2% faster, and
  culling needs the indirection anyway (D74).
- **No `Affine3`/`Mat3` in `kiln-math` for now.** The instance carries
  position/rotation/scale, as the game does. A 3×4 matrix (shear,
  arbitrary transforms) can be a second record kind later.
- **Uploads:** the CPU builds changed records in normal memory (on the
  pool when there are many) and copies them in blocks of ≥16 KB through
  the staging belt. The cost to budget is ~2.2 µs per 1,000 changed
  instances per upload.
- **Later (Phase 12, the world):** upload at the tick rate, not the
  frame rate. Keep the previous tick's record next to the current one
  and let the vertex shader blend them by the frame's `alpha` (D45). At
  144 fps and 60 ticks that is 2.4× fewer uploads.

---

## D76. Vertices: 24 bytes; 16-bit indices in shared mesh buffers; triangle order matters

*2026-12-09, Phase 10 research.* Same programs and machine.

**Question:** how big is a vertex, which index size, and does the order
of triangles matter on a 2025 GPU?

**A vertex-heavy scene:** 4,000 spheres of 16,384 triangles (8,385
vertices), 65 million triangles a frame, GPU µs, Vulkan / DX12:

| Vertex format | Indices | overview | forward |
|---|---|---|---|
| 32 B: position, normal, uv all `f32` | `u32` | 3,266 / 3,281 | 2,571 / 2,569 |
| 32 B | **`u16`** | 3,266 / 3,280 | **1,824 / 1,828** |
| 20 B: position `f32×3`, octahedral normal `Snorm16x2`, uv `Unorm16x2` | `u16` | 3,266 / 3,281 | 1,824 / 1,828 |
| 16 B: position `Snorm16x4` (scaled by the mesh's size), oct normal, uv | `u16` | 3,266 / 3,281 | 1,823 / 1,828 |
| 20 B | `u32` | 3,266 / 3,281 | 2,571 / 2,567 |
| 32 B, `u32`, **triangles in random order** | `u32` | **5,037–5,205 / 5,009–5,300** | **4,298 / 4,299–4,550** |

- **Vertex size made no difference** on the RTX: its caches keep up even
  at 32 bytes. It matters for memory and for upload time (D75's
  ~20 GB/s), not for drawing.
- **16-bit indices were 29% faster** in the forward view and never
  slower, at half the memory.
- **Triangle order matters a lot: random order costs 53–77% more.**
  The GPU reuses a vertex it has just transformed only while it is
  still in its small post-transform cache. meshoptimizer's
  `optimizeVertexCache` + `optimizeVertexFetch` produce the good order;
  its README says to run them for modern GPUs too.
- **Octahedral normals** (Cigolle et al. 2014): 2 × 16 bits store a unit
  vector to within 0.0013° on average (0.0037° worst). The 3 × `f32`
  form is 12 bytes for no visible gain.

**Decision:**
- **The vertex is 24 bytes:** position `f32 × 3` (12), normal octahedral
  `Snorm16x2` (4), uv `f32 × 2` (8). UVs stay `f32`: generated terrain
  tiles its textures with UVs far beyond 0–1, where `f16` would lose
  precision (its step is 1/32 at 50). Tangents come with normal maps in
  Phase 16 (+4 bytes, octahedral; Kapoulkine's 2026 survey).
- **Meshes share big GPU buffers:** one vertex buffer and one `u16` index
  buffer, sub-allocated per mesh. A mesh's indices count from its own
  first vertex (`base_vertex`), so `u16` works for any mesh up to 65,535
  vertices. A bigger mesh goes in a second pool with `u32` indices, as
  its own batch.
- **Built-in and generated meshes are emitted in a cache-friendly
  order** (grid rows in strips). The baker (Phase 11) runs meshoptimizer
  on imported meshes.
- **Runtime meshes use the same path** (the tower defense's terrain):
  `add`, `replace` and `remove` on the mesh store, with the upload going
  through the staging belt. A 256 × 256 terrain grid (66,049 vertices
  × 24 B = 1.6 MB) is ~80 µs to upload by D75's rate.

**Sources:** Cigolle et al., "A Survey of Efficient Representations for
Independent Unit Vectors", JCGT 2014 (<https://jcgt.org/published/0003/02/01/>);
meshoptimizer README (<https://github.com/zeux/meshoptimizer>);
Kapoulkine, "Quantizing tangent frames" (2026,
<https://zeux.io/2026/04/30/quantizing-tangent-frames/>); Kerbl et al. 2018
on NVIDIA's batches of vertex reuse (<https://erkaman.github.io/posts/kerbl2018_tldr.html>);
Godot 4's compressed vertex format (`Mesh` docs); Bevy PR #21926
(octahedral normals, opt-in).

---

## D77. Draw order: batches, not sorted instances

*2026-12-09, Phase 10 research.*

**Question:** should every frame sort instances front to back (so the
depth test throws away hidden pixels early), and how?

**Does order matter on the GPU?** The 28,007 visible cubes of D74's
forward view in one draw; GPU µs, Vulkan / DX12:

| Order | Cheap shader (Lambert) | Expensive shader (~200 ALU ops a pixel) |
|---|---|---|
| Random | 123–127 / 200 | 137 / 201 |
| **Front to back** | **107–117 / 188** | **132 / 189** |
| 16 coarse distance buckets, random inside each | 108–119 / 189 | 136 / 190 |
| Back to front (the worst case) | 172 / 249 | 238 / 312 |
| Random, after a depth-only pre-pass | 217 / 369 | 221 / 371 |

- Front to back gains **4–13%** over random order here. A full sort
  isn't needed for most of that: 16 coarse buckets give nearly all of
  it with the cheap shader.
- **A depth pre-pass loses** (+62–85%): every cube's vertices are
  transformed twice, and the pass saves almost no pixel work.
- Back to front is to be avoided (+24–74%).

**What sorting costs on the CPU** (one thread, µs, `x86-64-v3` /
`native`):

| Sort | 100,000 keys | 25,000 keys |
|---|---|---|
| `sort_unstable` on 64-bit keys | 845 / 718 | 147 / 125 |
| Radix sort, 11-bit digits, 32-bit key + index | **330–341 / 320** | **79 / 79** |
| Counting sort by batch only (32 batches) | 67 / 67 | 17 / 17 |

**Decision:**
- **Opaque instances are binned, not sorted:** each batch's instances are
  drawn in whatever order the cull pass appended them (D74). Batches
  themselves are ordered by an integer key (pipeline, then material,
  then mesh: Ericson's "Order your graphics draw calls around!") over a
  few hundred batches, not 100,000 instances.
- **No depth pre-pass.**
- **Measured option, not built:** coarse front-to-back order on the GPU.
  The cull pass would put each instance into (batch, distance bucket)
  regions, one indirect args entry each, drawn bucket by bucket in a
  single multi-draw. That is worth 4–13% of draw time; add it when a
  scene is limited by pixel work.
- **Transparent objects (Phase 16) are sorted back to front** with the
  11-bit radix sort on 32-bit keys (79 µs for 25,000).

**Sources:** Christer Ericson, "Order your graphics draw calls around!"
(<https://realtimecollisiondetection.net/blog/?p=86>); Bevy's binned
and sorted render phases (`bevy_core_pipeline/src/core_3d/mod.rs`);
MJP, "To Early-Z, or Not To Early-Z" (2025,
<https://therealmjp.github.io/posts/to-earlyz-or-not-to-earlyz>).

---

## D78. Render targets: `Rgba16Float` HDR, `Depth32Float` reversed, MSAA 4×, a PBR Neutral tonemap into the sRGB screen

*2026-12-09, Phase 10 research.*

**Question:** which colour and depth formats, which anti-aliasing, and
which tonemap curve (the step that squeezes HDR light values into the
screen's 0–1)?

**Cost** (100,000 cubes, forward view, one draw; GPU µs of the scene
pass + the tonemap pass; Vulkan, two runs agreeing within 1%):

| Targets | 1920 × 1080 | 2560 × 1440 |
|---|---|---|
| LDR `Rgba8UnormSrgb`, no tonemap (reference) | 332 | 340 |
| **`Rgba16Float` + tonemap** | 337 + 10 | 344 + 17 |
| `Rgba16Float`, `Depth24Plus` instead of `Depth32Float` | 333 + 10 | 342 + 17 |
| `Rg11b10Ufloat` + tonemap | 332 + 10 | 340 + 17 |
| LDR, MSAA 4× | 367 | 397 |
| **`Rgba16Float`, MSAA 4×** + tonemap | **390 + 11** | **454 + 17** |
| `Rg11b10Ufloat`, MSAA 4× + tonemap | 368 + 10 | 397 + 17 |

On DX12 every scene pass here took ~2× as long (the single-draw
question in D74: 626 / 635 µs for `Rgba16Float`), but the differences
between rows were the same size: MSAA 4× +47 / +85 µs, the tonemap
9 / 16 µs.

Tonemap curves (2560 × 1440, the tonemap pass alone): plain clamp 16.5,
ACES (Narkowicz fit) 16.6, **Khronos PBR Neutral 16.5**, AgX (analytic)
24.6 µs.

- **HDR costs little:** `Rgba16Float` adds 1–2% to the scene and a
  10–17 µs pass.
- **`Depth24Plus` is no faster** (it is 4 bytes either way) and is much
  less precise with reversed depth (D5).
- **MSAA 4× costs 16% at 1080p and 32% at 1440p** with `Rgba16Float`.
  `Rg11b10Ufloat` roughly halves that, but has no alpha and no sign, and only
  5–6 mantissa bits (Unity documents its "subtle blue/yellow banding").
- **The curve barely matters for speed;** AgX costs 50% more. What
  differs is the look. **PBR Neutral** leaves colours below 0.76 almost
  unchanged and only rolls off highlights. That suits stylised games
  whose artists pick exact colours: the shmup and the tower defense.
  ACES shifts hues and oversaturates bright colours (its fitter's own
  note).
- What others pick: Bevy `Rgba16Float`, MSAA 4×, TonyMcMapface (a 3D
  lookup table). Godot 4 RGBA16F, no AA, no tonemap. Unity URP R11G11B10.

**Decision:**
- **Scene colour `Rgba16Float`, depth `Depth32Float`**: reversed
  (cleared to 0, `Greater`), infinite far plane (D5).
- **MSAA 4× by default**, resolved by the render pass (`resolve_target`);
  `Config` can turn it off (1×). If high-contrast edges look jagged
  after the resolve, a custom resolve that tonemaps each sample can
  follow (MJP's "MSAA overview").
- **A fullscreen tonemap pass, PBR Neutral by default** (exposure, then
  the curve). Clamp and ACES are one-line alternatives. It writes into
  the surface's `*Srgb` format, so the hardware does the sRGB encode
  (wgpu handles DX12's flip-model rule for us). The 2D overlay draws
  after it, on the screen image, unchanged.
- The 3D lines (Phase 5) and debug draw (Phase 7) move into the HDR
  pass, depth-tested against the scene, as D53 promised.

**Sources:** Khronos PBR Neutral
(<https://github.com/KhronosGroup/ToneMapping/blob/main/PBR_Neutral/README.md>);
Narkowicz, "ACES Filmic Tone Mapping Curve" (2016); MJP, "A Quick
Overview of MSAA" (<https://therealmjp.github.io/posts/msaa-overview/>);
Unity URP `HDRColorBufferPrecision`; Bevy `ViewTarget`, `Msaa`,
`Tonemapping` docs; Godot internal rendering architecture; Reed, "Depth
Precision Visualized" (NVIDIA); Walbourn, "Care and Feeding of Modern
Swap Chains"; wgpu `wgpu-hal/src/dx12/mod.rs` (`map_texture_format_nosrgb`).

---

## D79. Handles: index + generation, 8 bytes, in a new `kiln-core`; names are compile-time hashes

*2026-12-09, Phase 10 research.*

**Question:** meshes, materials and instances are referred to by
*handles* (like an ID in a database row, not a pointer). How are they
laid out, and what happens to a handle whose thing was removed?

**A handle check costs nothing** (1,000,000 random lookups in 10,000
slots, ns each, Linux and Windows, every target): plain index
0.38–0.43, 32-bit handle (24-bit index + 8-bit generation) 0.38–0.43,
**64-bit handle (32 + 32) 0.38–0.43**.

**What others do:** floooh ("Handles are the better pointers") puts a
per-slot counter next to the index and *retires* a slot whose counter
would wrap. `slotmap`, `thunderdome` and Bevy's `Entity` use a 32-bit
index + 32-bit generation and let the generation wrap (a stale handle
could, in theory, alias). EnTT uses 20 + 12 bits.

**Decision:**
- **A new crate, `kiln-core`** (below `kiln-render` and the future
  asset and world crates): `Handle<T>` = `u32` index + `NonZeroU32`
  generation, 8 bytes, with `Option<Handle<T>>` also 8 bytes. A `Pool<T>`
  stores slots in a `Vec` with a free list (no `HashMap`, D1).
  Removing bumps the slot's generation, so old handles stop matching.
  **A slot whose generation would wrap is retired, never reused**
  (floooh's rule). With 2³² generations that never happens in practice.
  8 bits would wrap after 256 reuses: a shmup's bullet slots do that in
  seconds.
- Why not 32 bits: the check costs the same, and handles don't sit in
  GPU data or tight loops (instances reach the GPU as slot numbers).
- **Names** (for assets in Phase 11): `Name` is a 64-bit XXH3 hash of the
  string, computed at compile time (`xxhash-rust`'s `const_xxh3`; the
  crate is already in kiln for D59). Debug builds keep the strings in a
  sorted `Vec` to catch two names with the same hash (Naughty Dog's
  practice: a 64-bit hash since The Last of Us Part II). Built when
  Phase 11 needs it, not now.

**Sources:** floooh, "Handles are the better pointers" (2018,
<https://floooh.github.io/2018/06/17/handles-vs-pointers.html>);
`slotmap` (`src/lib.rs`), `thunderdome` (`src/generation.rs`), Bevy 0.17
`bevy_ecs/src/entity/mod.rs`, EnTT `entity.hpp`; Jason Gregory, Game
Engine Architecture, string IDs.

---

## D80. `x86-64-v3` against `native`: AVX-512 builds matrices 2.5–3× slower

*2026-12-09, Phase 10 research.* D2 compiles for this machine's CPU
(`native`, AVX-512); a player's CPU is more like `x86-64-v3` (AVX2).
Phase 10's CPU loops built three ways (µs, one thread / the pool of 8;
Linux, idle machine; the Windows `.exe`s agreed within 10%):

| Loop (100,000 items) | plain `x86-64` | `x86-64-v3` | `native` |
|---|---|---|---|
| Frustum cull, spheres as separate x/y/z/r arrays | 82 / 13.4 | 52 / 8.9 | **36 / 6.9** |
| Frustum cull, an array of spheres | 104 / 15.4 | 105 / 15.2 | 99 / 15.5 |
| Frustum cull, the obvious loop (early exit, `Vec::push`) | 798 | 803 | 791 |
| `kiln_math::Mat4::from_scale_rotation_translation` + extras | 291 / 43 | **221 / 35** | 670 / 106–121 |
| 3×4 matrix from position/quaternion/scale | **190** / 33 | 232 / 31–42 | 575 / 95–136 |
| Position + quaternion record (a field copy) | 77 / 15 | 74–78 / 15–17 | 68–79 / 16 |
| `sort_unstable`, 64-bit keys | 732 | 845 | **718** |
| Radix sort, 11-bit digits | 354 | 330–341 | **320** |

- **AVX-512 code builds matrices 2.5–3× slower** than the other two
  targets, including kiln-math's own `Mat4` constructor (on Windows too:
  648 against 218 µs). It culls 1.4× faster than `x86-64-v3`. Neither
  target always wins.
- **How a loop is written matters more than the target:** the obvious
  cull loop is 22× slower than the branch-free one over separate
  arrays.
- The pool's 8 threads give 5–8× on these loops.
- (A first draft of this table compared `x86-64-v3` with the plain
  target by mistake: a scratch folder outside the repository doesn't
  get `.cargo/config.toml`'s `native` flag. The binaries were checked
  for `zmm`/`ymm` registers this time.)

**Decision:**
- From Phase 10 on, **CPU benchmarks run both ways**, and decisions use
  the `x86-64-v3` numbers when the two disagree, since players run that.
  `cargo bench` takes `RUSTFLAGS="-C target-cpu=x86-64-v3"`, which
  replaces `.cargo/config.toml`'s flag.
- **To do in the Phase 10 build:** run `cargo bench -p kiln-math` both
  ways and find out why AVX-512 slows the matrix constructors (Phase 1's
  D2 measured point transforms, not constructors). If `native` keeps
  losing on code the engine runs every frame, the development default
  changes to `x86-64-v3` (a new decision, not a silent edit of D2).

---

## D81. Mesh drawing is two steps: prepare on the frame, then draw in the pass

*2026-12-09, review before the Phase 10 build.* No measurement: this is
about what wgpu allows.

**Problem:** every renderer so far has one call, `draw(&mut pass, ..)`.
But a `Pass` keeps the frame's command encoder locked until it is
dropped (`frame.rs`), so nothing else can be recorded while it is open.
D74's cull is a compute pass that must run *before* the scene's render
pass.

**Decision:**
- The mesh renderer has **`prepare(&mut frame, &view)`**, called before
  the scene pass opens: it uploads changed instances, resets the
  indirect counts and records the cull pass. Then **`draw(&mut pass)`**
  inside the pass records the multi-draw. `draw` panics if this frame
  wasn't prepared.
- `FrameEncoder` gains a (crate-private) way to record a timed compute
  pass, so the cull shows on the trace's GPU track like any pass.
- One view per `prepare` for now. A second view (shadows in Phase 16,
  split screen) needs its own visible list and indirect arguments; the
  buffers are grouped in a per-view struct so that is an addition, not a
  rewrite.

---

## D82. The runtime owns the scene targets; the game asks for `ctx.scene_pass()`

*2026-12-09, review before the Phase 10 build.*

**Problem:** D78 needs three stages (HDR scene with depth and MSAA, the
tonemap, then 2D on the screen image), but `RenderCtx::pass` draws
straight into the window, and `Game::setup_gpu` is told one format. And
debug shapes must be depth-tested against the scene (D53, D78), yet the
overlay draws them in its own pass after the game's.

A second pass into the MSAA target for the debug shapes would resolve
all 4× samples twice. Drawing them at the end of the game's own scene
pass costs nothing extra.

**Decision:**
- **The runtime owns the scene targets** (MSAA colour, resolve colour,
  depth) and the tonemap. They are rebuilt on resize and after a lost
  GPU. Headless frames get the same, so tests draw what a window does.
- **`ctx.scene_pass(clear, name)`** opens the HDR, depth-tested pass.
  When the game drops it, the runtime draws the debug shapes into it,
  then ends it. One scene pass a frame. The first screen pass after it
  (or the overlay's) runs the tonemap first; a frame with no scene pass
  runs none, so a 2D-only game pays nothing.
- **`ctx.pass(clear, name)`** stays: a pass into the screen image, for
  HUDs. Order in a frame: scene pass, then screen passes.
- A pipeline is built for a **`TargetFormat`** (the existing name was
  kept; it grew from one colour format into three parts): colour format,
  depth or not, sample count. `setup_gpu` is given two: `scene` and `screen`.
  `Pass::check_format` compares all three parts.
- The `Config` MSAA switch (D78) picks 4 or 1 samples.

---

## D83. After a lost GPU: the renderer re-sends instances; the game re-adds meshes

*2026-12-09, review before the Phase 10 build.*

**Problem:** D74 uploads an instance only when it changes. After a lost
GPU (D46) everything on the GPU is gone, and `setup_gpu` runs again.

**Decision:**
- **Instances live in an `Instances` store that is plain memory**, owned
  by the game (no GPU inside): the 48-byte records, the batch numbers and
  what has changed. The copy is needed anyway to upload in blocks
  (D75); 100,000 instances are 5.2 MB. The mesh renderer's `prepare`
  reads it. A new renderer sees a store it has never uploaded and sends
  all of it: **instance handles survive a lost GPU.**
- **Meshes are re-added in `setup_gpu`**, as renderers are rebuilt
  today. The mesh store hands out the same handles for the same order
  of `add` calls into a fresh store, but a game should simply keep the
  new ones. Keeping a second copy of every mesh in normal memory would
  double mesh memory for an event that happens about never; Phase 11's
  asset store will reload from disk instead.
- Simulation state never holds GPU objects, so a replay is unaffected.


**Superseded (D90, R3):** re-adding meshes in order gave the same handles only if none was ever removed. Meshes now live in a `Meshes` store the game keeps (plain memory, like `Instances`); a new renderer uploads every live mesh under its old handle. The user chose this over the memory saving argued above.

---

## D84. Instances are written in bulk as well as one by one

*2026-12-09, review before the Phase 10 build.*

**Problem:** D74 is tuned for scenery that never moves. The first game
(a shoot-'em-up) is the opposite: every bullet and enemy changes every
tick. D75 measured the fast way to send 100,000 changed records: build
them in normal memory on the pool, copy in blocks (284 µs, against 770
one at a time through `write_buffer`).

**Decision:**
- `Instances::set(handle, ..)` for the odd change, and **`Instances::
  write(first.., |i, record|)`-style bulk calls over a run of slots**,
  on the job pool, for crowds. Slots handed out together by
  `add_many` are next to each other, so a crowd is one run.
- **Changes are tracked as one dirty range per 256-slot block** (a bit
  per block, 12 KB of records each): the upload copies whole dirty
  blocks, merged when adjacent, which keeps every copy ≥ 12 KB and
  usually far bigger (D75's "blocks of ≥ 16 KB" rule, near enough).
  Changing one instance sends its block: 12 KB, ~0.5 µs.
- Until Phase 12 interpolates on the GPU (D75), a game that wants
  smooth motion between ticks writes the blended position each frame.
  That is the cost D75 measured, and the sandbox's crowd shows it.
- The build's benchmark records: nothing changed, 1% changed, all
  changed, at 100,000.


**Amended (D90, R4):** the dirty bit per block became a change number (epoch) per block, so each renderer drawing a store keeps its own place in it.

---

## D85. The no-`INDIRECT_FIRST_INSTANCE` path can be forced, so tests run it

*2026-12-09, review before the Phase 10 build.*

Every GPU kiln is tested on has the feature (D74); only OpenGL lacks it.
A path no machine runs is a path that rots.

**Decision:** `KILN_NO_FIRST_INSTANCE=1` (read once when the GPU opens)
makes kiln behave as if the feature were missing: one indirect draw per
batch, the region's start passed as a dynamic uniform offset. The GPU
tests draw the same scene both ways and compare the pictures and the
visible counts.

Also from the review:
- `Gpu::open` computed "can time the GPU" as "any feature was
  requested": it now checks `TIMESTAMP_QUERY` itself.
- The "GPU's visible count equals the CPU's" test (D74) demands exact
  agreement only for spheres farther than a small margin from every
  plane; the handful nearer may differ by rounding on another driver,
  and are counted and bounded instead.
- GPU tests use small scenes and targets (llvmpipe is a CPU); the
  100,000-cube scene belongs to the benchmark and the window.
- D80's matrix question no longer gates the build: the 48-byte instance
  (D75) has no matrix built on the CPU. It is time-boxed, after the
  renderer works.

---

## D86. Why AVX-512 builds matrices slowly: scatter stores. `native` stays

*2026-12-09, Phase 10 build (D80's to-do, time-boxed).*
`cargo bench -p kiln-math`, compiled five ways (ns per operation):

| | `native` | `x86-64-v3` | `x86-64-v4` | `znver3` | `native`, 256-bit only |
|---|---|---|---|---|---|
| `Mat4::from_scale_rotation_translation`, one at a time | 2.01 | 2.06 | | | 2.03 |
| The same in a loop over slices, into a `&mut [Mat4]` (new row) | **3.72** | **1.93** | 3.63 | 1.90 | 3.80 |
| `Mat4 * point` over a slice | 0.20 | 0.46 | | | 0.22 |
| `Frustum::intersects_sphere` over a slice | 0.23 | 0.48 | | | 0.36 |
| `Mat4::inverse` | 12.6 | 21.7 | | | |
| `kiln sin_cos` over a slice | 0.53 | 0.83 | | | |

- The constructor itself is the same speed everywhere. **Only the loop
  that fills an array of matrices is slow**, and with any AVX-512 target
  (`x86-64-v4` too), at any vector width. `x86-64-v3` tuned for this CPU
  (`-Z tune-cpu=znver5`) is fast: it is the instructions, not the tuning.
- The cause, read from the binary: with AVX-512 the compiler builds 16
  matrices at once and writes them out with **scatter instructions**
  (`vscatterqps`, 48 of them in the benchmark), one float at a time
  across the 16 results. Scatters are slow on this CPU. Without AVX-512
  there is no scatter instruction, so the compiler writes each matrix
  whole.
- The same thing shows in the mesh benchmark's "write" column (D88):
  moving 100,000 instances' positions in place takes 128 µs under
  `native`, 58 µs under `x86-64-v3`.
- Everything else kiln-math does per frame is 1.5–2.3× *faster* under
  `native`.

**Decision:**
- **`native` stays the development default** (D2). The slow case is one
  loop shape, not matrices in general, and the mesh renderer never runs
  it: instances are position + quaternion + scale records and the GPU
  builds the matrices (D75).
- D80's rule holds: CPU benchmarks run both ways, `x86-64-v3` decides.
- If a later phase needs an array of matrices per frame (skinning,
  Phase 17), measure that loop both ways first; writing each result
  through a local `[f32; 16]` copy is the first thing to try.
- kiln-core's `Pool::get`: 0.86 ns `native`, 0.48 ns `x86-64-v3` (a
  plain index: 0.20); the rest of its rows agree within 10%.

---

## D87. Phase 10 as built

*2026-12-09.* What D74–D85 became in code.

**`kiln-core`** (new, layer 0, no dependencies): `Handle<T>` (a `u32`
index + a `NonZeroU32` generation: 8 bytes, and `Option<Handle>` is 8
too) and `Pool<T>` (slots with an intrusive free list; a slot whose
generation reaches `u32::MAX` is retired; `insert_at_end` for stores
that want runs of neighbours). 14 unit tests, 4 randomized property
tests (a stale handle never matches, against a model).

**`kiln-math`**: `Frustum` (5 planes with unit normals from a reversed,
infinite view-projection; `signed_distance`, `intersects_sphere`,
`contains_point`).

**`kiln-render`:**
- `TargetFormat` is now three parts: colour format, depth or not, sample
  count. Every pipeline is built for one and `Pass::check_format`
  compares all three. `Target` carries its resolve and depth views.
- `SceneTargets` (D78): `Rgba16Float` colour (MSAA 4× with a resolve
  target, or 1×), `Depth32Float` cleared to 0 and compared with
  `GreaterEqual`; `tonemap(&mut pass)` draws it into the screen with PBR
  Neutral, ACES or a plain clamp (`Tonemap`), and an exposure.
- `MeshData` and `Vertex` (D76): 24 bytes, octahedral normal in two
  `i16`s; `cube()`, `sphere(segments, rings)`, `plane(cells)` in strip
  order; `bounding_sphere()`.
- `Instances` (D75, D83, D84): the game's plain-memory store of 48-byte
  `Instance`s behind handles; `add`, `set`, `remove`, `set_mesh`, and
  runs (`add_run`, `run_mut`) for bulk writes from the job pool. Changes
  are tracked per block of 256 slots. `Effects { decay, glow, flash }`
  names three of the four per-instance values.
- `MeshRenderer` (D74, D81): `add_mesh` / `replace_mesh` / `remove_mesh`
  into one shared vertex buffer and two index pools (`u16`, `u32`) with
  a first-fit range allocator; `prepare(&mut frame, &mut instances,
  &view_proj)` uploads changed blocks (neighbouring blocks joined into
  one copy through the staging belt) and records the cull compute pass;
  `draw(&mut pass)` is one `multi_draw_indexed_indirect` per index
  width. A batch is a mesh that has instances. `stats()` gives the
  GPU's own counts a few frames late, without waiting.
- Shaders: `cull.wgsl` (64 per workgroup, sphere against 5 planes,
  atomic counts into per-batch regions of a visible list), `mesh.wgsl`
  (matrix from position/quaternion/scale, Lambert + ambient, the tint
  and the effect values), `tonemap.wgsl`.
- Without `INDIRECT_FIRST_INSTANCE` (or `KILN_NO_FIRST_INSTANCE=1`, or
  `MeshRenderer::draw_batch_by_batch`): one indirect draw per batch with
  a dynamic uniform offset saying where its region starts (D85).

**`kiln-runtime`** (D82): owns the `SceneTargets`. `Game::setup_gpu(gpu,
formats)` is given `Formats { scene, screen }`; `ctx.scene_pass(clear,
name)` opens the HDR pass and draws the debug shapes into it when the
game drops it (so they are hidden behind meshes); the first screen pass
after it, or the overlay's, runs the tonemap. `Config::msaa`
(`KILN_MSAA=0`), `ctx.set_tonemapping`.

**The sandbox:** 100,000 lit cubes round the old wireframe grid, a
ground plane, and on **C** the crowd as 100,000 lit balls rewritten by
the job pool and re-sent whole every frame, drawn between their last two
ticks from position and velocity. No simulation state changed: the
recorded flight still replays bit for bit.

**Differences from the research decisions:**
- D76 said mesh uploads go through the staging belt. They use
  `queue.write_buffer`: a mesh is added at load time, not per frame.
- D74's "the GPU's visible count equals the CPU `Frustum`'s exactly" is
  tested with a margin: a sphere within 1 mm of a plane may round either
  way on another GPU. On llvmpipe, the RTX on Vulkan and on DX12 no
  sphere of the 5,000 landed in the margin and the counts were equal.
- Dirty blocks: a change anywhere in a block of 256 sends the block
  (12 KB). 1,000 scattered changes can therefore cost as much as
  changing everything (D88): things that move should be added together.
- The readback buffer for `stats()` needed `MAP_READ | COPY_DST` only
  (wgpu refuses `COPY_SRC` with it).
- A bug fixed on the way: `Gpu` reported GPU timestamps as available
  from the adapter's features, not the device's.

**Tests added:** 26 GPU tests in `kiln-render` (8 new: tonemap, lines
in the scene with and without MSAA, a lit cube hiding what is behind
it, instances following their store through set/remove/runs/a new
renderer, meshes added/replaced/removed including a 66,049-vertex
`u32` mesh, GPU against CPU culling from four cameras, batch-by-batch
against multi-draw pixel for pixel, the effect values), all passing on
llvmpipe and on the RTX under Vulkan and DX12. The sandbox's
`zero_alloc` draws the field and (for 12 frames) the crowd: kiln 0
allocations.

**wgpu's allocations** rose with the passes a frame has: 176–183 a
frame in `zero_alloc` (was 144–148), 195–252 in the window. The test's
budget went from 150 to 260.

**Not built:** materials beyond the one built-in (Phase 16), GPU
interpolation of instances between ticks (Phase 12, D75), distance
buckets (D77).

**Not checked by hand at the machine yet:** flying through the field in
the window, C for the crowd, resizing with the scene targets, MSAA off.

---

## D88. Phase 10 measurements

*2026-12-09.* `cargo bench -p kiln-render --bench meshes` on the RTX
5070 Ti, native Windows `.exe`, idle machine. D74's scene: 100,000 cubes
in a 400 × 40 × 400 m box, 1920 × 1080, HDR + MSAA 4× + tonemap; p50 of
200 frames. "CPU" is kiln's whole frame: `prepare`, both passes, submit.

| Nothing changed | Visible | Vulkan CPU | Vulkan GPU | DX12 CPU | DX12 GPU |
|---|---|---|---|---|---|
| forward (in the field) | 22,964 | 42–51 µs | 209 µs | 79–84 µs | 190 µs |
| overview (all in view) | 100,000 | 52 µs | 544 µs | 79 µs | 528 µs |
| sky (looking away) | 757 | 42 µs | 104 µs | 79 µs | 90 µs |
| the cull alone | | 22 µs | **1.4 µs** | 33 µs | **5.4 µs** |
| forward, no MSAA | 22,964 | 40–43 µs | 147 µs | 70–75 µs | 143 µs |
| overview, no MSAA | 100,000 | 43 µs | 481 µs | 74 µs | 474 µs |

| Instances changed (forward) | game writes | Vulkan CPU | DX12 CPU |
|---|---|---|---|
| 1,000 side by side (4 blocks) | 2.7 µs | 55–63 µs | 95 µs |
| 1,000 scattered (every block) | 3.5–6.9 µs | 220 µs | 257 µs |
| all 100,000 (4.8 MB) | 128 µs (`x86-64-v3`: 58) | 209 µs | 255 µs |

| Batches (overview) | Vulkan CPU | Vulkan GPU | DX12 CPU | DX12 GPU |
|---|---|---|---|---|
| 1 mesh, one multi-draw | 52 µs | 544 µs | 79 µs | 528 µs |
| 8 meshes of 12,500 | 43 µs | 516 µs | 79 µs | 490 µs |
| 8, batch by batch (D85) | 47 µs | 516 µs | 86 µs | 491 µs |
| 200 meshes, one multi-draw | 47 µs | 375 µs | 82 µs | 362 µs |
| 200, batch by batch | 79 µs | 384 µs | 148 µs | 363 µs |

- **The roadmap's question, culling on and off while looking away:**
  100,000 drawn costs 544 µs of GPU; looking at the sky, 104 µs. The
  cull itself is 1.4 µs (Vulkan) or 5.4 µs (DX12), as D74 measured.
- **D74's open question is closed: DX12 is not slower.** With the real
  renderer one big draw takes 528 µs on DX12 against 544 µs on Vulkan.
  The research's 2× was its scratch program's, not DX12's. DX12 costs
  ~35 µs more CPU a frame (submit), as in every phase. Vulkan stays the
  Windows default.
- **Uploading everything costs ~165 µs** for 4.8 MB (about 29 GB/s,
  D75's bandwidth figure); an unchanged frame uploads nothing.
- MSAA 4× costs 47–63 µs of GPU here (+13–42%).
- The fallback path costs CPU per batch (~0.16 µs Vulkan, ~0.33 µs
  DX12), nothing on the GPU.
- wgpu allocates ~130 times a frame in this benchmark; kiln 0.
- `x86-64-v3` build (Vulkan): the same within 10%, except the game's
  write loop (D86) and the full upload (249 µs against 209).

**The sandbox in its window** (RTX, Vulkan, `KILN_UNCAPPED=1`, release,
1,500 frames, 100,000 cubes + ground + grid + overlay): **2,920 frames a
second**; frame p50 0.298 ms, p99 0.719 ms; GPU p50 0.272 ms; kiln 0
allocations a frame, wgpu 195–252. The 60 fps budget is 16.7 ms.

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.38 s | 0.38 s | 0.40 s | 0.39 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.45 s | 0.44 s | 0.47 s | 0.45 s | 5 s |
| Engine (`crates/render/src/meshes.rs`) | 0.60 s | 0.60 s | 0.61 s | 0.60 s | 5 s |
| Engine (`crates/core/src/pool.rs`) | 0.62 s | 0.62 s | 0.63 s | 0.62 s | 5 s |

---

## D89. Phase 10 review before the commit: four fixes

*2026-12-09.* A read-through of the whole Phase 10 change before it was
committed. Two of the findings were proved with a GPU test before being
fixed; the test now asserts the right behaviour.

| Finding | Effect before | Fix |
|---|---|---|
| The GPU knew each instance's mesh *slot* only, and `Instances` kept one generation per slot | An instance of a removed mesh drew as whatever mesh took over its slot (4 visible where 3 were live); one instance added with a stale mesh handle hid every instance of the slot's new mesh (2 visible where 3 were) | Each instance's GPU mesh entry is `(slot, generation)`, 8 bytes; the batch carries the live mesh's generation and the cull compares them. Per-mesh counts cover every generation, so a region of the visible list may be a little big, never too small (no overflow). A slot whose only instances are stale keeps a batch that draws 0 |
| `remove(handle_in_run(..))` freed one slot of a run | The next `add` could take it, and `run_mut` then handed that unrelated instance to the crowd's writer | Removing a run member alone panics ("remove the run with `remove_run`, or hide it with scale 0") |
| `#[derive(Clone)]` on `Instances` copied its identity | A renderer switching between a store and its clone wouldn't resend it | A clone gets a new id |
| The runtime resized the scene targets every frame | A 2D-only game held ~116 MB of video memory at 1080p (~460 MB at 4K) for a scene it never drew; D82's "a 2D game pays nothing" was true of GPU time only | The targets are made on the first `scene_pass` |

Smaller ones: `stats()` kept the last counts forever once nothing was
left to draw (now zeros); a scale of 0 on one axis gave NaN normals (now
treated as nearly 0). Documented, not changed: a mirrored (negative)
scale draws inside out; a store keeps its slots after `clear()` and new
runs take fresh ones at the end, so a game that rebuilds runs per level
should use a new store.

**Cost of the mesh fix** (D88's benchmark, RTX, idle): the cull reads 8
bytes more per instance: 1.4 → 1.5 µs (Vulkan), 5.4 → 5.7 µs (DX12) for
100,000. Draw and frame times unchanged within noise.

**Checked and found sound:** the pool's retire-on-wrap and `clear`; the
range allocator (even `u16` index runs keep 4-byte-aligned writes); the
upload order (buffer growth submits its copy after pending writes, new
writes land after it); the per-frame reset of the indirect counts; the
non-blocking stats readback; `instance_index` including `first_instance`;
the inverse-transpose normal; the tint's byte order; MSAA colour and depth
discarded after the single scene pass (a second scene pass would need
them stored: Phase 16's transparency must change that).


---

## D90. The 2026-12-09 review: every finding fixed

*2026-12-09.* `docs/REVIEW-2026-12-09.md` reviewed the engine at
`856d367`. Every finding is fixed, each with a test that fails without
the fix. The user decided three of them: R3 (the game keeps a mesh
table), R25 (a press while paused is delivered once) and R6 (a fast path
plus an exact slow path, D91). The speed items are D92–D98.

### Bugs

| # | Effect before | Fix | Test |
|---|---|---|---|
| R1 | A held action released and pressed again inside one tick reported neither | Per binding, a control both pressed and released in the tick while not held (`cycled & !held`) makes the action both pressed and released. With one control bound, the action's pressed/released are exactly the control's | `a_release_and_press_inside_one_tick_is_both`, `a_tap_on_a_second_key_while_held_is_not_a_press`, `one_bound_key_agrees_with_the_raw_key` (300 seeds × 400 ticks) |
| R2 | A key held while the window got focus back reached the game as a press (a held Escape quit the game) | `KeyboardInput` with `is_synthetic` is dropped, and so is a `repeat` key-down for a key that isn't down: Windows sends a held key's auto-repeats to the window that has focus now, as ordinary key-downs (the hand check found this after the first fix). Only a fresh Escape press quits | `synthetic_key_presses_are_dropped`, `repeats_of_a_key_pressed_elsewhere_are_dropped`; checked by hand on Windows |
| R3 | After a lost GPU, instances drew the wrong mesh once any mesh had been removed | New `Meshes` store in `kiln-render` (plain memory, handles from a `Pool`, a change number per slot, an id). `MeshRenderer::prepare(frame, &meshes, &mut instances, &view_proj)` syncs it: a store it hasn't seen is uploaded whole under its own handles, else only slots changed since. `add_mesh`/`replace_mesh`/`remove_mesh` are gone from the renderer. Index checks moved to `Meshes::add` | GPU test `handles_survive_a_new_renderer_after_a_removal` |
| R4 | Two renderers on one `Instances` store missed each other's changes; the cull could overflow a region | The store's per-block dirty bits became per-block change numbers (`u64` epochs, D84). `begin_sync` hands each `prepare` the epoch to stamp; each renderer keeps (store id, last epoch seen) and sends the blocks newer than it. No full resend for a second renderer (the review's `taken_by` idea would have resent everything each frame) | GPU test `two_renderers_share_one_store`; unit `two_renderers_each_see_every_change` |
| R5 | One tick that hashed nothing switched replay checking off for good, and could hide a divergence already found | Always compare (an empty hash is a hash); "checked" means some tick hashed something; a divergence is reported first | `ticks_that_hash_nothing_dont_stop_the_checking` |
| R6 | `sin_cos` lost accuracy past 12,288 rad, returned values past 1 from ~3.3e7 | D91 | `crates/math/tests/trig.rs` |
| R7 | A job worker's debug shapes from a tick flickered (shown one frame in ~2.4) | A global "main thread in a tick" flag and tick number: another thread's shape queued during a tick goes to its tick batch, stamped with the tick; the inbox keeps tick and frame batches apart; the main thread keeps a handed-over tick batch only if it is the latest tick's | `late_worker_tick_shapes_last_until_the_next_tick` |
| R8 | A mistyped `WGPU_ADAPTER_NAME` fell back to the software GPU silently | `Gpu::headless` falls back only when no adapter was named | `only_an_unnamed_gpu_falls_back_to_software` |
| R9 | A worker panicking while starting hung `Jobs::new` forever | The start-up wait watches `is_finished`, stops the others and re-raises the worker's panic | `a_worker_that_panics_at_start_is_reported` (with a timeout) |
| R10 | A suboptimal surface texture was thrown away: rebuilds and skipped frames during a live resize | The texture is drawn and shown; the surface is reconfigured after the present, at most once in 60 presents | `suboptimal_fixes_are_spaced_out`; checked by hand on Windows (no flicker dragging the corner, maximizing, restoring) |
| R11 | `range_f32(lo, hi)` could return `hi` (~1 draw in 33 million) | A result `>= hi` gives `lo` | `range_f32_never_returns_hi` |
| R12 | GPU passes could be placed up to a frame early in the trace | D41's start-up sync is built: 20 empty timed compute passes, each waited for; then a sample only from frames submitted after the previous frame ended (by the estimate, with a 100 µs margin); the estimate is the smallest sample under 2 s old | `only_frames_that_found_the_gpu_idle_are_samples`; GPU test checks `clock_gap_us()` is set (on the RTX; skipped where the GPU can't time itself) |
| R13 | Overlapping GPU slices nested wrongly in Perfetto | Each GPU slice starts no earlier than the previous one ended | `gpu_slices_never_overlap` |
| R14 | A failed readback left its slot busy: every third frame untimed | The slot is freed whatever happened | (error path; reviewed) |
| R15 | A store past ~2.8M slots got a wgpu validation error | Capacity is capped at the device's storage-binding and buffer limits, with a panic naming both | (see D96) |
| R16 | Minimized frames never emptied the debug inbox | `end_frame` takes the inbox in | `the_inbox_is_emptied_every_frame` |
| R17 | The overlay's debug counts left out workers' shapes | `stats()` on the main thread takes the inbox in first | same |
| R18 | The flame chart showed a stale slow frame for ~1 s after F1/F2 | Showing or unfreezing starts it over | `the_flame_chart_starts_over_after_a_freeze` |
| R19 | Counter samples past a thread's buffer were dropped silently | Counted: `FrameStats::dropped_counters` (the sandbox prints it) | `recording.rs` floods 4,099 samples, expects 3 dropped |
| R20 | The sandbox's tick check said MISMATCH after a pause or step | `RunInfo` gains `paused` and `ticks_stepped`; `Runner::paused_time()`; the check is `(elapsed − paused) × rate = ticks − stepped + dropped` | `pause_and_step` |
| R21 | A name over 64 KB could be cut mid-character: the file didn't read back | Cut at a character boundary | `long_names_are_cut_between_characters` |
| R22 | Damage to the layout byte read as `UnknownLayout` | The checksum is checked first (every layout keeps magic, layout number and trailing checksum) | the damage test |
| R23 | A thread exiting inside `Scope::Dev` counted its last frees as Kiln's | The slot hand-back keeps the scope bits | `teardown_frees_keep_their_scope` |
| R24 | `worker_chunks` could lag one job | The caller counts it when the job ends: its chunks minus its own | `worker_chunks_are_exact_when_the_job_returns` |
| R25 | A key tapped while paused was lost, but the action still reported a press after F10 | Paused frames keep the frame's presses and releases for the next tick that runs; motion and wheel are dropped | `a_tap_while_paused_reaches_the_stepped_tick` |
| R26, R27 | Two stale comments | Fixed | — |

Also from the review: **a replay fuzzer test**, `damaged_files_never_panic`
(4,000 damaged files with the checksum recomputed so the damage reaches
the parser, and 2,000 random bodies behind a good magic and layout;
reading and walking every tick must not panic).

**The game's side of R3** (the docs in `kiln-render` show it): make a
`Meshes` in the game (the sandbox's `Scene::new` builds its cube, sphere
and plane once), add meshes there, keep the handles; `setup_gpu` only
makes the `MeshRenderer`. A mesh is kept twice (CPU and GPU) until Phase
11's assets can reload it.

**One cost kept (R7):** with debug draw enabled, a text label costs
3.8–4.3 ns against 2.0–2.2. The new batch choice makes LLVM write the
label through an out-of-line call it used to inline; six variants (the
choice inline, `#[cold]`, `#[inline(always)]`, a one-byte mode) didn't
bring it back. 400 labels a tick: +0.8 µs. Lines and spheres unchanged
within noise. Debug draw compiles to nothing without the `enabled`
feature.

**Unchanged by the fixes** (HEAD `856d367` in a scratch worktree against
the fixed tree, same idle machine):

| Benchmark | Before | After |
|---|---|---|
| `ActionMap::evaluate`, 8 / 32 / 64 / 128 bindings (R1) | 11.8 / 39.1 / 77.6 / 157.3 ns | 11.3 / 38.7 / 75.4 / 149.6 ns |
| `Runner::frame` at 60 / 144 / 30 Hz | 111.7 / 77.9 / 151.1 ns | 107.5 / 77.2 / 150.4 ns |
| Meshes, Windows RTX, 100,000 cubes, forward / overview CPU p50 | 44.1 / 45.5 µs | 43.8 / 51.7 µs (noise; GPU 208.5 / 542.3 µs both) |
| Meshes, all changed: write / CPU p50 (R4's epochs) | 141.1 / 210.1 µs | 127.1 / 205.2 µs |
| Sandbox uncapped on Windows, frame p50 (second pair; the first pair differed 2× on the GPU alone) | 0.452 ms | 0.449 ms |

**Checks:** `cargo test --workspace --all-features` on Linux and
`cargo wtest --workspace --all-features` on Windows pass (34 test
groups each); `zero_alloc`: kiln 0 allocations, wgpu 176–183 a frame;
Miri on `kiln-jobs` (8 seeds) and `kiln-alloc`; `flight.replay` still
matches (no change touched the sandbox's simulation bits).

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.39 s | 0.35 s | 0.40 s | 0.39 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.44 s | 0.44 s | 0.46 s | 0.45 s | 5 s |
| Engine (`crates/render/src/meshes.rs`) | 0.59 s | 0.60 s | 0.60 s | 0.61 s | 5 s |
| Engine (`crates/core/src/pool.rs`) | 0.62 s | 0.62 s | 0.61 s | 0.61 s | 5 s |

**Checked by hand on Windows** (the user, 2026-12-09): Escape or W held
in another window, then the sandbox's title bar clicked: the game stays
open and the camera doesn't move (the first fix failed this: Windows'
auto-repeats); a fresh press works; Escape frees the mouse, then quits.
A live resize, maximize and restore draw without flicker.

---

## D91. `sin_cos` is exact for every angle; `sin_cos_fast` for hot loops

*2026-12-09, review finding R6.*

**Problem:** D6's Cody–Waite reduction is exact while `k × π/2`'s parts
multiply exactly: up to 12,288 rad. Beyond it the error grows (0.8% at
131,072 rad; `sin(tick × 0.1)` gets there in ~6 hours) and from ~3.3e7
results leave [-1, 1].

**What was built:** below 12,288 rad, the old code, bit for bit (so every
result and `flight.replay` stay the same). Above it, a Payne–Hanek
reduction: the 2/π bits (verified with big-integer arithmetic) cut into
24-bit pieces, multiplied in f64 where each product is exact, the
quadrant taken mod 4. `+ - *` only, so still the same on every machine.
Infinity and NaN give NaN.

**Accuracy** (`crates/math/tests/trig.rs`, against f64): within 2.5e-7
in every 1,024-rad band to 300,000; the same stepping ×1.001 to
`f32::MAX`, always in [-1, 1]; results under 1e-3 keep their digits
(relative error < 1e-6).

**Speed** (`cargo bench -p kiln-math`, 10,000 angles in a slice):

| | `native` | `x86-64-v3` |
|---|---|---|
| Old `sin_cos` (vectorized) | 0.53 ns | 0.81 ns |
| `sin_cos` with the branch to the exact path | 2.82 ns | 3.09 ns |
| Branch-free: both reductions, select | 1.61 ns (scratch) / 4.5 ns (bench) | 2.34 / 6.9 ns |
| **`sin_cos_fast`** (the old code) | **0.53 ns** | **0.84 ns** |
| `std` sin + cos | 2.17 ns | 2.19 ns |
| Angles of 1e5–3e5 rad (the exact path) | 7.0 ns | 7.0 ns |

The branch stops the loop vectorizing (5.3×). The branch-free version
was slower still in the benchmark binary and fragile (its speed moved
with code layout), so it isn't kept.

**Decision:** `sin_cos` (and `sin`, `cos`, `tan`) are exact for every
angle; a single call costs what it did. **`sin_cos_fast`** is the old
code for loops over angles the game keeps wrapped: the same bits up to
12,288 rad, vectorizes, and debug builds panic beyond the limit. No
engine loop calls `sin_cos` over a slice today; the shmup's bullet
patterns may, and should wrap their angles and use `sin_cos_fast`.

**Benchmark note:** adding these cases to the bench's `main` moved
`Mat4::inverse` from 12.5 to 21 ns by code layout alone; they live in
an `#[inline(never)]` function.

---

## D92. Hashing the crowd: a fast path for short slices, staged writes

*2026-12-09, review finding P1.*

**Evidence** (`cargo bench -p kiln-replay`: 2,048 monsters of nine
floats, ns a monster):

| | `native` | `x86-64-v3` |
|---|---|---|
| `write_f32s` per monster (before) | 2.07 | 2.54 |
| `write_f32s` per monster, with the fast path | 1.25 | 1.46 |
| Staged 56 monsters at a time | 0.92 | 1.15 |
| One slice (a bound) | 0.76 | 0.90 |

**Decision:** `StateHasher::write_f32s` copies a slice that fits its
buffer in one straight loop (every game gains). The sandbox's digest job
stages 56 monsters in a stack array and writes them at once: the same
bytes in the same order, so the hash and `flight.replay` are unchanged.
In the sandbox on Windows (one run each) the "crowd (hash + health)"
zone was 55–67 µs on most workers before and 34–38 µs after.

---

## D93. The job pool: claim a chunk before waking others; yield while late workers leave

*2026-12-09, review finding P2.*

**Problem:** a worker joining a job woke two more (up to two `unpark`
calls) before claiming a chunk. Arriving late it found nothing, but the
caller's next job had to wait for it to leave, spinning without a yield.

**Built:** `JobStats` gains `active_waits`, `active_wait_ns` (the
caller's wait for the last job's workers) and `empty_joins`; the jobs
bench gains a back-to-back case (3,000 ticks of three jobs: a
100,000-item `for_each_chunk`, `map_chunks_into`, `run(8)`; idle, then
with 8 busy threads). Two orders compared on the same build (A: claim
first, then wake two if chunks remain; B: wake first, as before), both
with the caller yielding after 16,384 spins:

| | Windows (3 runs each) | WSL2 (2 runs each) |
|---|---|---|
| Idle: wait a tick, B → A | 0.12–0.26 → 0.05–0.14 µs | 3.89, 1.92 → 0.08, 0.12 µs |
| Idle: empty joins a tick, B → A | 2.9–3.1 → 1.9–2.8 | 3.4–3.9 → 2.6–2.8 |
| 8 busy: wait a tick, B → A | 0.18–0.27 → 0.00–0.86 µs | 100, 133 → 1.1, 0.19 µs |
| 8 busy: worst wait, B → A | 88–258 µs → 0.4 µs–2.6 ms | 7.1, 15.9 → 3.2, 0.2 ms |
| 8 busy: worst tick, B → A | 15–26 ms → 2.4–18 ms (noise) | 7.3, 31.8 → 6.9, 5.2 ms |

The old code with no yield, on Windows: worst wait under load 1.15 ms.
`unpark` costs ~1.4 µs on Windows and ~16 µs on WSL2, which is why the
order matters little there and a lot here. Tick times with 8 busy threads
are the scheduler's and vary several times between runs either way.
Per-job costs, scaling, wake and frame-like results are unchanged.

**Decision:** claim first, then the tree wake; the caller yields in the
`active` wait as in the `done` wait. Miri passes (8 seeds).

---

## D94. The replay recording grows in blocks, never by copying

*2026-12-09, review finding P3.*

**Problem:** recording is always on, shipped games included, and its two
`Vec`s doubled in place: one frame copied the whole buffer.

**Evidence** (scratch, WSL2, mimalloc, 14-byte ticks; the slowest single
`push` over a run):

| Length | Doubling | Blocks |
|---|---|---|
| 1 h (3 MB) | 1.0–1.1 ms | 0.02–0.17 ms |
| 4 h (12 MB) | 3.4–4.1 ms | 0.18–0.36 ms |
| 10 h (30 MB) | 7.4–7.9 ms | 0.81–0.83 ms (fresh memory from the OS) |

A push costs the same (5.4, 6.6 and 9.9 ns for idle, mouse-look and
ARPG-like input).

**Decision:** inputs in 1 MB blocks, hashes in blocks of 131,072; a new
block is allocated in `Scope::Dev`, and `restart` keeps the blocks for
reuse. `Recording::hash(tick)` and the `hashes()` iterator replace the
slice. Memory still grows 2–5 MB an hour with no cap: fine for now; a
shipped game that runs for days can turn recording off later.

---

## D95. Shader reload: one watch per file

*2026-12-09, review finding P4.* Each renderer registered its own watch
entry, so a file used by three renderers (`lines3d.wgsl`: the game's and
the overlay's two) was checked three times every 250 ms, ~1 ms each from
Windows over `\\wsl.localhost` (D40). Entries are now shared by path and
the new text (`Arc<str>`) reaches every renderer. A renderer made after
an edit starts from the edited text.

---

## D96. Instance buffers grow together

*2026-12-09, review findings P5 and R15.* The instance, mesh-table and
visible-list buffers started at different sizes (~1,365, 512 and 1,024
slots) and each growth meant a full resend: about three resends where
one would do while a store grows. One slot capacity (1,024 to start,
doubling) now sizes all three. It is capped at the device's
`max_storage_buffer_binding_size` and `max_buffer_size` over 48 bytes; a
store past that panics with both limits in the message instead of
failing wgpu validation.

---

## D97. Allocation counts read only the slots ever claimed

*2026-12-09, review finding P6.* A high-water mark of claimed slots
(raised before the new owner counts anything) bounds the sums:
`kiln_alloc::stats()` 409 → 26 ns, `scope_stats` 151 → 3.9 ns
(`cargo bench -p kiln-alloc`; a game claims ~20 of 256 slots).

---

## D98. The event loop waits instead of polling

*2026-12-09, review finding P7.* While running, the loop used
`ControlFlow::Poll`, which spins `about_to_wait` while WSLg's compositor
holds a redraw back. It now uses `WaitUntil(last frame + 250 ms)`: a
redraw request still wakes it at once, and the deadline only covers
Wayland's lost redraws (D49).

| | Before | After |
|---|---|---|
| WSLg, 300 frames with vsync (llvmpipe): CPU user / system | 59.6 / 5.1 s | 58.8 / 3.6 s |
| Windows, uncapped, frame p50 | 0.452 ms | 0.449 ms |

On llvmpipe the rendering itself takes 53 ms a frame and hides most of
it; frame times are unchanged on both.

---

## D99. Baked files: one format, loose files in development, packs to ship; one loader thread with plain blocking reads

*2026-12-09, Phase 11 research.* Scratch program `io` (release,
`target-cpu=native`): a 256 MiB file, 4,096 files of 16 KiB and 512
files of 256 KiB. Run natively on Linux (WSL2's ext4), as a Windows
`.exe` on `C:\` (Samsung 9100 PRO, PCIe 5 NVMe; NTFS; Defender's
real-time scanning on), and as the Windows `.exe` reading the same WSL
files through `\\wsl.localhost`. "Uncached" means
`FILE_FLAG_NO_BUFFERING` (Windows) or `O_DIRECT` (Linux): the disk
itself, as on a game's first start. Best of 3–5 runs on an idle machine.

| Read | Windows `C:\` | Linux ext4 | Windows → `\\wsl.localhost` |
|---|---|---|---|
| 256 MiB file, uncached, 4 MiB requests, 1 thread | **9.3 GB/s** | 7.6 GB/s | 0.25 GB/s |
| … 4 MiB requests, 4–8 threads | 9.8 GB/s | 14.4 GB/s | 0.24 GB/s |
| … 256 KiB requests, 8 threads | 5.6 GB/s | 10.3 GB/s | 0.19 GB/s |
| 256 MiB file from the OS cache, one `read_to_end` | 8.8 GB/s | 18.4 GB/s | 0.19 GB/s |
| 16 KiB files, uncached, 1 thread, per file | 117 µs | 134 µs | **4,531 µs** |
| … 8 threads, per file | 13 µs | 22 µs | 1,029 µs |
| 16 KiB files from the OS cache, 1 thread, per file | 25 µs | 4.8 µs | — |
| 256 KiB files, uncached, 1 / 8 threads | 1.7 / 9.6 GB/s | 1.3 / 8.2 GB/s | 0.04 / 0.14 GB/s |
| `File::open` + close alone | 13 µs | 2.3 µs | **4,290 µs** |
| `metadata()` | 13 µs | 1.3 µs | 712 µs |

Writing from WSL into the Windows folder (`/mnt/c`, 9P): a 256 MB file
in 1.76–1.91 s (0.14 GB/s; into ext4: 0.39 s), 512 files of 256 KiB in
3.4 s (6.6 ms a file).

- **One file read in big pieces reaches the disk's speed on one
  thread** (9.3 GB/s). Many small files need many threads in flight to
  approach it, and Windows adds 13 µs per open on top (Linux: 2.3 µs).
- **Reading WSL's files from the Windows `.exe` is 40× slower** and
  costs 4.3 ms per file opened. A development build must not load its
  assets that way (D105).
- What others do (the agent's survey, sources in D106): every shipping
  engine reads packed archives (Bitsquid bundles, Unreal's IoStore
  `.utoc`/`.ucas`, Godot's `.pck`, Unity's `.resS`); in their editors,
  Godot and Bevy keep one imported file per asset.

**Decision:**
- **One baked format per asset** (D100). In development the baker
  writes one file per asset (loose: a hot reload rewrites one small
  file). To ship, the baker concatenates them into **packs** (a table
  of contents sorted by `Name`, D101, then the assets at 4 KiB
  alignment, ready for uncached reads). The loader reads both; the
  bytes are the same.
- **One loader thread with blocking `std::fs` reads** into buffers it
  keeps and reuses. No OS async APIs (overlapped I/O, IoRing, io_uring,
  DirectStorage): one thread already reaches the disk's speed on big
  reads, and they would need `unsafe` or more crates. A second I/O
  thread is easy to add if loose loading ever shows in a profile.
- **Not on `kiln-jobs`:** the pool is fork-join for frame work (D66);
  a chunk blocked on a disk read would hold up the frame that started
  it.
- **Reused buffers, not fresh ones:** on Windows a fresh 32 MB+
  allocation copies at 9.7 GB/s against 54 GB/s into memory already
  touched (first-touch page faults; scratch `io hash`).

---

## D100. The baked format: fixed little-endian layout used in place, checksummed, versioned, not compressed

*2026-12-09, Phase 11 research.* Scratch programs `io` and `bake`.

**Checking costs less than reading:**

| 256 MiB in memory | Linux | Windows |
|---|---|---|
| XXH3-64 (`xxhash-rust`, AVX-512) | 60 GB/s (133–154 GB/s at ≤32 MiB) | 65 GB/s (150 GB/s at ≤32 MiB) |
| `bytemuck::try_cast_slice` (alignment + length check) | 0.02 µs | 0.02 µs |
| copying into a new `Vec` | 22 GB/s | 9.7 GB/s |

**Compression doesn't pay** (Sponza baked by D104's settings; decode
speed in GB/s of output, one thread):

| Data | Size | lz4_flex | zstd 3 (C / pure-Rust `ruzstd`) | zstd 19 (C / `ruzstd`) |
|---|---|---|---|---|
| BC7 textures with mips | 61.5 MB | 1.22×, 8.5 GB/s | 1.39×, 1.9 / 0.41 GB/s | 1.49×, 1.6 / 0.36 GB/s |
| BC5 normal maps | 33.6 MB | 1.19×, 16.2 GB/s | 1.54×, 4.1 / 0.85 GB/s | 1.58×, 2.2 / 0.47 GB/s |
| vertices, 24 B (D76) | 4.6 MB | 1.42×, 5.7 GB/s | 3.04×, 1.6 / 0.45 GB/s | 3.63×, 1.4 / 0.43 GB/s |
| indices, `u16` | 1.6 MB | 1.70×, 39 GB/s | 2.62×, 2.0 / 0.48 GB/s | 3.81×, 0.9 / 0.27 GB/s |
| meshoptimizer codecs (vertices / indices) | 4.6 / 1.6 MB | 1.45× / 5.2×, decoded at 4.0 GB/s (C) | | |

The disk delivers 9 GB/s (D99). Textures, 95% of the bytes, shrink by
only 1.2–1.5×. The game may only use pure-Rust decoders (D32), and
those decode at 0.4–0.85 GB/s: loading would get *slower*, not faster.
lz4 matches the disk's speed but saves 18%. A shipped game's download
is compressed by its installer or store anyway. Rate-distortion BC7
(bc7enc_rdo, Oodle) would shrink textures 10–50% *after* a compressor,
at a quality cost; it can come back with streaming (Phase "Beyond").

**What others do:** Bitsquid and The Machinery load blobs that use
offsets, never pointers ("memory images"); Unreal, Godot, Unity, Bevy
and Fyrox deserialize. None of them use rkyv, FlatBuffers or Cap'n
Proto for assets. rkyv 0.8's checked `access` is safe and fast, but it
has no schema evolution, and bytemuck (already in kiln) covers flat
`#[repr(C)]` data.

**Decision:**
- **A baked file is a header, a section table and sections**, all
  little-endian `#[repr(C)]` structs read with `bytemuck`
  (`try_cast_slice`, `pod_read_unaligned`): no `unsafe`, no parsing
  step. Sections start at 256-byte offsets, the GPU's copy alignment.
- **Sections are laid out exactly as the GPU copy wants them:** a
  texture's mips one after another with rows padded to 256 bytes
  (`copy_buffer_to_texture`'s rule), a mesh's vertices and indices as
  `MeshRenderer` uploads them. Loading is: read, check, copy.
- **Every load checks the payload's XXH3-64** (6–15% of the read time
  at the disk's full speed) and every offset and length against the
  file's size: a torn or corrupt file is an error with its name, never
  a crash (Phase 11's rule).
- **Versioned:** the header carries a magic number, the format version
  and the baker's version. The loader refuses another format version
  ("rebake"). The baker's cache key for each asset is XXH3 of the
  source bytes + import settings + baker version + format version
  (Godot's rule; Bevy's leaves out its own code version, so a baker
  change doesn't rebake).
- **No compression** in baked files or packs.

**Sources:** Bitsquid, "Blob and I"
(<https://bitsquid.blogspot.com/2010/02/blob-and-i.html>) and "Read my
lips: no more loading screens"
(<https://gamedeveloper.com/programming/in-depth-read-my-lips---no-more-loading-screens>);
Unreal "Zen Loader"
(<https://dev.epicgames.com/documentation/en-us/unreal-engine/zen-loader-in-unreal-engine>);
Godot "Import process"
(<https://docs.godotengine.org/en/stable/tutorials/assets_pipeline/import_process.html>);
Bevy `crates/bevy_asset/src/meta.rs` (main); `lz4_flex`, `ruzstd`
READMEs; bc7enc_rdo (<https://github.com/richgel999/bc7enc_rdo>);
Oodle Texture (<https://radgametools.com/oodletexture.htm>).

---

## D101. Asset names: a compile-time hash of the lower-cased path; the baker refuses collisions

*2026-12-09, Phase 11 research.* Carries out D79's plan for `Name`.

**What others do:** Stingray hashes names to 64-bit MurmurHash64 at
compile time and names its compiled files by the hash; Bitsquid once
searched for a seed with no 32-bit collisions; Unreal's `FPackageId`
is 64 bits made from the name; The Machinery and Fyrox use GUIDs;
Bevy and Godot use path strings at run time. With 64 bits, a 1% chance
of *any* collision needs ~610 million names.

**Decision:**
- **`Name(u64)` in `kiln-core`** = XXH3-64 of the asset's path relative
  to the assets folder, `/`-separated and **lower-cased** (Windows
  folders ignore case, so `Brick.png` and `brick.png` must not become
  two assets). `name!("textures/brick.png")` hashes at compile time
  (`const_xxh3`); `Name::new(&str)` does the same at run time for
  tools and tests. Parts of one source file get `#` names:
  `models/sponza.gltf#mesh/12`, `…#material/Arch`.
- **The baker sees every name and refuses to bake on a collision**,
  naming both paths. The runtime keeps no strings (debug builds may
  keep a sorted list for messages).
- A `Name` is looked up once, at load time, by binary search in a
  sorted `Vec` (a pack's table of contents, or the loaded list); from
  then on the game holds a handle (D79). No hashing per frame (D1).

---

## D102. Uploads: the loader thread fills its own staging buffers; the main thread records the copies, under a per-frame budget

*2026-12-09, Phase 11 research.* Scratch program `gpu upload`, Windows
`.exe` on the RTX 5070 Ti. 64 baked textures (1024², BC7, 11 mips,
1.40 MB each, rows padded as D100 says) are loaded 5 times over (450
MB) from `C:\` while the main thread runs uncapped frames (a 1080p
`Rgba16Float` clear, submit, wait for the GPU). Main-thread CPU per
frame while loading, ms (Vulkan / DX12):

| Strategy | Budget a frame | p50 | p99 | worst | 450 MB loaded in |
|---|---|---|---|---|---|
| nothing loading | — | 0.013 / 0.016 | 0.059 / 0.089 | 4.9 / 5.4 | — |
| main thread reads + `write_texture` | 2 MB | 0.33 / 0.42 | 0.92 / 1.05 | 1.4 / 1.8 | 79 / 94 ms |
| | 8 MB | 0.89 / 1.09 | 1.14 / 2.38 | 1.1 / 2.4 | 57 / 69 ms |
| | 90 MB at once | **98 / 135** | | | one frame |
| loader thread reads + `write_texture` | — | 0.022 / 0.069 | 0.15 / 0.18 | 1.8 / 0.23 | 78 / 75 ms |
| **loader fills a mapped staging buffer; main records `copy_buffer_to_texture`** | 2 MB | 0.065 / 0.073 | 0.17 / 0.18 | 0.52 / 0.29 | 65 / 58 ms |
| | 8 MB | 0.045 / 0.037 | 0.15 / 0.15 | 2.5 / 0.29 | 62 / 69 ms |
| | **32 MB** | **0.049 / 0.047** | **0.17 / 0.17** | **0.25 / 0.22** | **53 / 62 ms** |
| | no limit | 0.037 / 0.036 | 0.11 / 0.14 | 2.4 / 0.19 | 66 / 73 ms |

(The idle machine's own worst frame is 5 ms: single 2 ms outliers
above are noise. An earlier run paced at 144 Hz with `sleep` gave the
same picture through Windows' sleep jitter.)

- **Uploading on the main thread costs it ~0.16–0.2 ms per MB** (file
  read + wgpu's copy into its staging memory).
- **wgpu 31's `write_texture` holds the queue's `pending_writes` lock
  for its whole memcpy** (`wgpu-core` `device/queue.rs`), the lock
  `Queue::submit` also takes. The research agent's stress test (a
  thread writing 22 MB textures nonstop) held the main thread's submit
  up to 28–64 ms that way; filling a mapped buffer takes no wgpu lock.
- **wgpu has one queue**: no separate copy queue (`request_device`
  returns one; discussion gfx-rs/wgpu#5525).
- `create_texture` costs 7–18 µs; a mapped buffer per load is fine at
  these rates.
- What others do: Unity's async upload spends 2 ms a frame from a 16 MB
  ring by default; Bevy's per-frame byte cap is off by default.
  DirectStorage advises reads of ≥32 KiB from a dedicated thread.

**Decision:**
- **The loader thread** reads a file, checks it (D100), creates the GPU
  object, and copies the sections into a `mapped_at_creation` staging
  buffer it made. Meshes become `MeshData` for the game's `Meshes`
  store instead (they upload through `MeshRenderer`, D90).
- **The main thread**, once a frame, takes what's ready and records
  `copy_buffer_to_*` into the frame's encoder until a **byte budget
  (32 MB a frame by default; a loading screen can lift it)**. The asset
  becomes visible from that frame: data swaps behind its handle at a
  frame boundary, never midway through one.
- Staging buffers are dropped after the submit that used them. A ring
  of reused staging memory is the next step if allocation ever shows
  in a profile.
- wgpu calls on the loader thread run in `kiln_alloc`'s renderer scope;
  the loader's own allocations in a new `Scope::Assets` (D34's rule:
  only `Scope::Kiln` must be 0 per frame).

**Sources:** wgpu 31.0.1 sources (`wgpu-core/src/device/queue.rs`
`write_texture`, `submit`; `present.rs`); Unity, "Understanding the
async upload pipeline"
(<https://unity.com/blog/engine-platform/understanding-the-async-upload-pipeline>);
Bevy `bevy_render/src/render_asset.rs`; DirectStorage
`Docs/DeveloperGuidance.md` (<https://github.com/microsoft/DirectStorage>).

---

## D103. Textures: BC7 / BC5 / BC4 with baked mips, reached through one bindless texture array

*2026-12-09, Phase 11 research.* Scratch program `gpu bind`, RTX 5070
Ti, 1080p `Rgba16Float`, 64 textures of 1024² with full mips,
anisotropic ×16 trilinear sampler, each fragment sampling 4 of them
(base colour, normal, data, emissive: a PBR material). Quads with a
random material each, uv scales 0.5–8.5 (so every mip level is used).
GPU µs, p50 of 200 frames (Vulkan / DX12):

| How each instance reaches its textures | 600 big quads (18× overdraw) | 20,000 small quads |
|---|---|---|
| one texture for every quad, one draw (the floor) | 523 / 543 | 586 / 576 |
| **bindless `binding_array`, random material per quad** | **529 / 547** | **600 / 593** |
| bindless, every quad material 0 | 524 / 543 | 586 / 577 |
| `texture_2d_array` (64 layers), random layer | 526 / 547 | 589 / 580 |
| 64 draws sorted by material, a bind group each | 524 / 546 | 587 / 579 |
| CPU to record + submit: bindless / array / 64 draws | 20 / 18 / 34 µs (Vulkan), 28 / 27 / 48 µs (DX12) | |
| **The same bindless case with uncompressed `Rgba8UnormSrgb`** | 619 / 720 (+17% / +32%) | 609 / 614 |

(Sampling only one texture a fragment, every case took 274–279 µs: the
pass was bound by writing pixels, not by reading textures.)

Bind group with N texture views (rebuilt when a texture arrives),
µs: 64 → 3.5 / 6.2, 256 → 13.4 / 16.2, 1,024 → 60 / 64.

- **Bindless costs 0.7–2.9% GPU time** over a single shared texture,
  where neighbouring instances use different materials. A texture array
  is about as fast but forces every texture to one size and format.
  Draws split by material cost the same GPU time and +14–20 µs CPU for
  64 materials, growing with the material count, and would break D74's
  one multi-draw per pipeline.
- **BC7 is faster to sample than RGBA8** (up to +32% for RGBA8 on
  DX12) and a quarter of the memory.
- wgpu 31 facts (from its sources; the agent's probe ran them on this
  machine): `TEXTURE_BINDING_ARRAY` +
  `SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING` on
  Vulkan, DX12, Metal and **lavapipe** (CI); not GL. The limits
  `max_binding_array_elements_per_shader_stage` default to 0 and must
  be requested. WGSL needs `enable wgpu_binding_array;`. A group with
  a binding array can't hold uniform or dynamic-offset buffers. DX12
  fills unbound slots with null descriptors slowly (598 µs for 64 of
  1,024, against 24 µs on Vulkan). BC formats need
  `TEXTURE_COMPRESSION_BC` (every adapter here has it, llvmpipe and
  WARP included), base sizes that are multiples of 4, and mips under 4
  texels written at their 4×4 block size. Anisotropy needs all three
  filters linear; wgpu clamps it to 16.
- What others do: Bevy 0.16+ packs bindless materials into slabs of up
  to 2,048 resources, fills empty slots with fallback images, rebuilds
  a slab's bind group when it changes, and falls back to a bind group
  per material without the feature.

**Decision:**
- **Formats:** colour → `Bc7RgbaUnormSrgb`; data (metallic-roughness,
  masks) → `Bc7RgbaUnorm`; normal maps → `Bc5RgUnorm` (X and Y; the
  shader rebuilds Z); single channels → `Bc4RUnorm`. Mips are baked
  (D104), never made at run time. Sizes not a multiple of 4 are padded
  by the baker.
- **One bindless group** (its own bind group: a `binding_array` of
  views and a small array of samplers built from glTF's wrap and filter
  modes, anisotropy 16). Its capacity starts at 256 views and grows by
  4×; **unused slots hold the placeholder texture** (not partial
  binding: DX12 is slow at that). It is rebuilt **at most once a
  frame**, when a texture arrived, changed or left (60 ns a view).
- **Materials live in a storage buffer** (base colour factor, texture
  slots, alpha cutoff, …): an instance reaches its material through its
  batch. How the material index rides along (in the mesh record next to
  the mesh slot, D89, or per instance) is the build's choice.
- **Without binding arrays (GL)**, each material gets its own bind
  group and draws go batch by batch: the D85 fallback path already does
  one draw per batch.
- The naga test that validates every `.wgsl` turns on the binding-array
  capabilities.

**Sources:** wgpu 31.0.1 `wgpu-types/src/features.rs`, `limits.rs`,
`wgpu-hal/src/{vulkan,dx12}/adapter.rs`, `dx12/device.rs`,
`wgpu-core/src/binding_model.rs`, `device/resource.rs`,
`command/transfer.rs`, `naga/src/front/wgsl/parse/conv.rs`; Bevy
`bevy_render/src/render_resource/bindless.rs`, `bevy_pbr`
`material_bind_groups.rs` (0.18).

---

## D104. The baker: a Linux tool (run in WSL) using gltf, zune-jpeg, png, ctt (bc7e) and meshoptimizer; linear-light box mips

*2026-12-09, Phase 11 research.* Scratch program `bake`, Linux,
Khronos's Sponza (glTF-Sample-Assets; Crytek's licence: used only in
the scratchpad, never committed). 103 primitives, 192,496 vertices,
786,801 indices; 69 images (65 JPEG, 4 PNG, 43 MB; all 1024² but one).

| Step | Library | Result |
|---|---|---|
| glTF JSON (167 KB) parse + validate | `gltf` 1.4.1 | 0.2 ms |
| read every primitive into 24-byte vertices | `gltf` | 2.4 ms |
| JPEG decode | **`zune-jpeg` 0.5** / `jpeg-decoder` 0.3 | **222** / 151 MP/s |
| PNG decode | **`png` 0.18** / `zune-png` 0.5 | **141** / 107 MP/s |
| mips, 2×2 box in linear light (scratch, one thread) | own code | 5.3 ms per 1024² texture |
| meshoptimizer vertex cache + overdraw + fetch | `meshopt` 0.7 (meshoptimizer 1.3) | 24–26 ms |
| **whole Sponza texture set with mips, 8 threads** | `ctt` 0.6.1 | **486 ms** (bc7e fast), 683 ms (basic); 95.1 MB |

BC7 encoders, 6 colour maps (6.3 MP), one thread; PSNR of RGB against
the source (bc7e's perceptual mode weights its error to the eye's
sensitivity, so plain PSNR understates it):

| Encoder (`ctt` 0.6.1) | MP/s | PSNR dB |
|---|---|---|
| bc7e ultra-fast / fast / basic / slow, perceptual | 43.7 / 19.0 / 12.3 / 7.8 | 33.92 / 34.35 / 34.42 / 34.43 |
| bc7e fast / basic, plain RGB error | 9.6 / 3.9 | 35.17 / 35.23 |
| bc7f fast / basic / slow | 39.3 / 40.1 / 28.2 | 34.11 / 34.41 / 34.48 |
| Intel ISPC fast / basic / slow | 3.5 / 1.7 / 0.47 | 35.05 / 35.14 / 35.19 |
| AMD Compressonator basic | 0.11 | 35.27 |

BC5 (4 normal maps): Intel 241 MP/s at 47.8 dB, etcpak 250 MP/s at
44.7 dB, AMD 93 MP/s at 47.8 dB.

- **bc7e fast** in plain-RGB mode beats Intel's basic setting at 5.6×
  the speed; in perceptual mode it is within 0.07 dB of its slow
  setting at 2.4× the speed.
- **meshoptimizer on Sponza:** vertex-cache miss ratio 0.815 (the floor
  is 0.734, its vertices per triangle: the file comes pre-optimized),
  0.811 after cache optimization, 0.831 after the overdraw pass too
  (that pass trades cache hits for less overdraw, by design, within
  its 1.05 threshold). D76 measured +53–77% GPU time for badly ordered
  triangles, so the cache pass guards meshes that aren't.
- **`ctt` doesn't build for `x86_64-pc-windows-gnullvm`**: its
  prebuilt ISPC libraries exist only for MSVC on Windows (the build
  script panics: `bins/windows-x86_64/libbc7e.a` not found). It builds
  on Linux. `ctt` has no alpha-coverage mip option (checked in its
  source; the research agent thought it had).
- Mip practice (Castaño, NVIDIA Texture Tools, Unity, Filament):
  filter in linear light; keep the share of alpha-tested texels that
  pass the cutoff the same at every level; renormalize normal maps.

**Decision:**
- **`tools/kiln-bake` is a Linux program**, run in WSL during
  development (it writes the Windows game's files, D105). A native
  Windows baker waits for the MSVC target (D23's pending question) or
  ISPC built from source. Its libraries never reach a game (D32).
- **Libraries:** `gltf` (glTF 2.0 and `.glb`), `zune-jpeg`, `png`,
  `ctt` for block compression (**bc7e fast**: perceptual for colour,
  plain RGB for data maps; Intel's BC5 and BC4), `meshopt` (vertex
  cache + vertex fetch order; the overdraw pass stays off until a GPU
  measurement says otherwise).
- **Mips are made by kiln's own code:** a 2×2 box in linear light, sRGB
  through `kiln-math`'s exact tables (D38; `powf` is banned, D30, and
  this keeps bakes bit-identical on every machine), alpha coverage
  kept for alpha-tested materials, normals renormalized. Then each
  level is encoded. A wider filter (Kaiser) is a later quality option
  that doesn't change the format.
- One quality setting for development and shipping, so a baked file
  is reused, never re-baked for release.
- Textures bake in parallel (one per thread); Sponza's whole set takes
  ~0.5 s on 8 threads, one texture ~0.1 s.

**Sources:** the research agent's crate survey (crates.io, 2026-12-09);
Aras Pranckevičius, "Texture Compression in 2020"
(<https://aras-p.info/blog/2020/12/08/Texture-Compression-in-2020/>);
bc7e (<https://github.com/BinomialLLC/bc7e>), bc7f
(<https://richg42.blogspot.com/2026/01/bc7f-new-real-time-analytical-bc7.html>);
`ctt` (<https://github.com/cwfitzgerald/ctt>; Bevy main's compressed
image saver uses it); meshoptimizer README
(<https://github.com/zeux/meshoptimizer>); Ignacio Castaño, "Computing
Alpha Mipmaps"
(<https://www.ludicon.com/castano/blog/articles/computing-alpha-mipmaps/>);
NVIDIA, "Mipmapping Normal Maps" (2006).

---

## D105. Hot reload: the baker watches and rebakes; the game polls one journal file; in development the baked files live on the Windows side

*2026-12-09, Phase 11 research.* Numbers from D99 and D40.

**Where development's baked files go** (the game runs as a Windows
`.exe`, the sources and baker live in WSL):

| | Baked files in WSL, game reads `\\wsl.localhost` | Baked files on `C:\`, baker writes through `/mnt/c` |
|---|---|---|
| Every game start, ~100 MB (Sponza) | ~0.5 s (0.2 GB/s, 4.3 ms per file opened) | ~11 ms (8.8 GB/s) |
| Every rebake of one texture (1.4 MB) | fast | ~10–17 ms (0.14 GB/s + 6.6 ms a file) |
| Polling one file for changes | 0.7–1.1 ms | 13–16 µs |

The game starts on every edit-and-run (D28's 2 s budget); a rebake
writes only the assets that changed.

**What others do:** Godot's editor reimports and tells the running
game over its debugger connection; Unreal's Zen server streams cooked
data over the network; Bevy's game process watches its sources and
reprocesses them itself. The common rule: the tool rebakes, then tells
the game, which swaps the data behind the same handle; layout changes
need a restart.

**Decision:**
- **`kiln-bake --watch`** watches the source folder (inotify through
  `notify` works inside WSL, D40), rebakes only assets whose cache key
  (D100) changed, and writes each file **atomically** (a temporary
  file, then rename). Then it rewrites a small **journal** file: a
  counter and the `Name`s just written.
- **The game polls the journal** from the existing file-watch thread
  (D40, D95: `Scope::Dev`, every 250 ms), one `metadata()` call. On a
  change it queues the named assets for reloading; each new version
  swaps in behind its handle at a frame boundary (D102). Shaders keep
  D40's path.
- **In development the baked folder is on the Windows side** when the
  game runs on Windows (e.g. `%LOCALAPPDATA%\kiln\<game>\baked`; the
  baker's output path and the game's `Config` point there). A shipped
  game reads packs next to its `.exe` (D99).
- A bad rebake (a broken source file) keeps the old version loaded and
  shows the error (D106).
- What can't reload: a change of baked format version (restart), or of
  data the simulation reads after its first tick (D106).

---

## D106. Asset lifetime: handles without reference counts, explicit unloading, placeholders, errors on screen

*2026-12-09, Phase 11 research.* Design, from the research agent's
survey of Bevy, Godot, Unity, Unreal, Bitsquid/Stingray, The Machinery
and Fyrox.

- Bevy frees an asset when its last strong handle (an `Arc`) drops;
  Unity's Addressables count references but can only free a whole
  bundle, and "churn" when released and reloaded; Bitsquid loads and
  unloads explicit packages per level or area. Streaming worlds use
  explicit groups (packages, bundles, zones).
- Bevy marks an asset loaded only when its dependencies are; Fyrox has
  Pending / Ok / LoadError; Bevy and Godot report a failed load as an
  event or a state; Unity and Unreal draw an obviously wrong material.

**Decision:**
- **Asking for an asset returns its handle at once** (`Copy`, D79; no
  reference count: kiln handles are plain numbers). Until the data
  arrives, the renderer draws a **placeholder**: a neutral grey texture;
  a mesh that isn't there yet isn't drawn.
- **Unloading is explicit**: by handle, or by **group** (a level's
  assets; a pack when shipped). A stale handle never reaches another
  asset's data (generations, D79); it draws as the placeholder.
- **A model's dependencies** (its textures, materials) are requested
  with it; "loaded" for a group means everything in it has arrived.
- **A bad asset never crashes the game**: a failed load draws as the
  **error placeholder** (a magenta/black checker texture; a magenta
  cube for a mesh) and the overlay lists the asset, its file and the
  reason. Errors are also returned to the game for its own handling.
- **Memory:** the asset store counts GPU bytes per kind; the overlay
  shows them. Budgets and automatic eviction wait for streaming (the
  action RPG).
- **After a lost GPU** (D46), textures are read again from disk (fast,
  D99: no CPU copy is kept); baked meshes stay in the game's `Meshes`
  store (D90) and go up again with it.
- **Determinism (D57–D65):** textures and meshes may arrive on any
  frame: only drawing sees them. **Data the simulation reads (levels,
  tuning tables, maps) is loaded completely before the first tick that
  uses it** (a blocking `wait` on a loading screen), so a replay runs
  the same ticks whatever the disk's speed. Such data may not hot
  reload while ticks run.

**Sources:** Bevy `bevy_asset` (0.20.1, `server/mod.rs`,
`processor/mod.rs`); Godot `ResourceLoader`
(<https://docs.godotengine.org/en/stable/classes/class_resourceloader.html>);
Unity Addressables "Memory management"
(<https://docs.unity3d.com/Packages/com.unity.addressables@2.3/manual/MemoryManagement.html>);
Bitsquid "Read my lips" (D100); Fyrox book, "Resources" and "Hot
reloading" (<https://fyrox-book.github.io/resources/resources.html>);
Stingray compiled resource names
(<https://help.autodesk.com/cloudhelp/ENU/Stingray-Help/stingray_help/managing_content/compiled_resource_names.html>).

---

## D107. Phase 11 as built: the store, materials, the loader's back-pressure, and where the build left the research

*2026-12-09, Phase 11 build.* What was built (ROADMAP's Phase 11), and
each place the build departed from D99–D106, with the reason.

**How a game uses it:**

```rust
// Once (Game::new or before kiln::run):
let mut assets = Assets::open(path)?;            // or Assets::from_env(..)
let ship = assets.load_model(name!("models/ship.gltf"));
let level = assets.load_data(name!("levels/1.txt"));
assets.wait();                                   // simulation data: whole before tick 0
// setup_gpu (again after a lost GPU):
assets.setup_gpu(gpu);
// render, each frame:
assets.update(ctx.encoder());                    // install arrivals (≤ 8 MB of textures)
ctx.set_problems(assets.problems());             // the overlay's red list
let s = assets.stores().unwrap();
renderer.prepare(ctx.encoder(), s.meshes, s.materials, s.textures, &mut instances, &vp);
// place instances from assets.parts(ship) when assets.model_version(ship) moves
```

**Built** (crate docs give the details):
- `kiln-core::Name` + `name!` (D101): the hash runs over 64-byte
  lower-cased chunks, so `Name::new` never allocates; golden-tested.
- `kiln-format` (D100), a crate of its own so the baker and the game
  share one definition: header, section table, checksum, `BakedFile`
  (every offset checked; `records::<T>` via `bytemuck::try_cast_slice`),
  `Writer`, `AlignedBytes` (16-byte-aligned reusable buffer), textures,
  meshes (the `Vertex` moved here from `kiln-render`), materials,
  models (parts: mesh, material, TRS), data, packs, the journal.
  Golden file, every damage class, and 5,000 random damages tested.
- `tools/kiln-bake` (D104, D105): as researched, plus `names.txt`
  (name → source path, for messages) and `errors.txt` (sources it
  couldn't bake), atomic writes, pruning of stale files only after an
  error-free bake, and a journal with an end-of-bake marker.
- `kiln-render`: `Material`/`Materials`, `Textures` (bindless, D103),
  `TextureLoader` + `PendingTexture` (the loader thread's half, D102),
  four mesh pipelines (opaque / alpha-tested × one / two-sided),
  `Meshes::{add_with_material, set_material, material}`.
- `kiln-assets`: `Assets` (see the crate docs), the loader thread
  (`Scope::Assets`, new in `kiln-alloc`), groups, `wait`, `poll` (for
  programs with no GPU), `problems`, `stats`.
- `kiln-debug`: `Overlay::set_problems`; `RenderCtx::set_problems`.

**Where the build departed from the research:**

1. **Materials belong to meshes, not instances** (D103 left "how the
   material index rides with instances" to the build). glTF gives each
   primitive one material, and the baker makes a mesh per primitive, so
   the mesh's slot carries it: `BatchRaw`'s spare word holds the
   material index, and the vertex shader reads it through the instance's
   mesh. Instances stay 48 bytes (D75); a game wanting one mesh in two
   materials adds the mesh twice (they share nothing on the GPU but the
   cost is a copy of the geometry). Batches are ordered by pipeline
   class, then index width: still one multi-draw per class and width.
2. **OpenGL draws material colours only** (`mesh_flat.wgsl`), instead
   of D103's bind group per material on the batch-by-batch path. GL is
   the last-resort backend (no Windows or Linux machine this engine
   targets lacks Vulkan or DX12); a second texture path would double the
   draw code for it. Alpha masks from the base colour and two-sided
   materials still work there; the tests check both paths.
3. **The journal is polled by the loader thread**, not D40's
   shader-watch thread (D105 named that): the loader is the one that
   acts on it, and it already wakes every 250 ms. One `metadata` call
   when nothing changed.
4. **Texture sizes are resampled up to a multiple of 4**, not padded
   (D103/D104 said "padded"): padding would shift the image inside its
   UV range, so a 10 × 6 logo would no longer fill 0–1. Bilinear
   resampling in linear light; only images whose sides aren't multiples
   of 4 are touched (Sponza has none).
5. **The staging buffer is `MAP_WRITE | COPY_SRC`.** D102's test buffer
   was `COPY_SRC` only; wgpu then maps a hidden staging buffer and, at
   unmap, queues a second copy under the queue's lock that runs in the
   main thread's next submit. Measured: 0.7–1.8 ms submits on frames that
   installed nothing; with `MAP_WRITE`, ~60–70 µs per MB of copy against
   70–100.
6. **The loader waits for the frames (back-pressure)**, and **the
   budget is 8 MB, not 32.** The first build let the loader prepare
   every texture of a set as fast as it could read (~5 GB/s), creating
   ~100 textures and staging buffers within 25 ms: frames at 144 Hz
   took **19–33 ms** while it did (the device calls contend with the
   main thread's submit and poll), and the whole set's staging memory
   existed at once. Now the loader prepares textures only while less
   than twice the budget is waiting to be installed; textures held back
   wait in a queue, so meshes, materials and data behind them still
   load (and `wait` can't deadlock). With 32 MB a frame, one 32 MB frame
   still took 1–29 ms; with 8 MB the worst frame of a whole load is
   0.5–0.7 ms (D108). At 144 Hz, 8 MB a frame is still 1.1 GB/s:
   Sponza is on screen in 100 ms.
7. **Data files hot reload too** (D106 said simulation data may not
   reload while ticks run). The store can't know what the simulation
   reads, so it swaps every data file behind its handle and counts
   `data_version`; a game whose ticks read a file applies a new version
   only at a reset. The sandbox's `showcase.txt` is drawing-only.
8. **The fragment shader samples a texture only if the material has
   one** (`textureSampleGrad` with derivatives taken first, which may sit
   in a branch). Measured the same as sampling all five white built-ins
   (Vulkan 579 against 570 µs, DX12 564 against 562 for 100,000 cubes:
   noise); kept because it does less work on GPUs short of bandwidth.

**Errors on screen (D106):** `Assets::problems()` is the baker's
`errors.txt` (as `bake: <source>: <why>`) and every asset that failed
(`<source path>: <why>`, the path from `names.txt`); the overlay draws
it bottom left in red, even with the panels hidden, the first 12 lines
and a count of the rest. A reload that fails keeps the version already
drawing and lists the error; fixing the file clears it.

**Rejected:** a ring of persistent staging buffers (wgpu can't keep a
buffer mapped while the GPU reads it; remapping needs `map_async` and a
device poll from the main thread); making textures on the main thread
(D102's 0.16–0.2 ms per MB).

---

## D108. Phase 11 measurements

*2026-12-09, Phase 11 build.* RTX 5070 Ti, Windows 11, Vulkan unless
said; the machine idle (30 s over 92% in `/proc/stat` first).

**Baking** (`cargo bench -p kiln-bake`, in WSL, 8 cores):

| | Time |
|---|---|
| 1024² colour (BC7 perceptual), mips, one thread | 91 ms (15.4 MP/s) |
| 1024² alpha-tested colour (coverage kept) | 109 ms |
| 1024² data (BC7) | 159 ms |
| 1024² normal map (BC5) | 21 ms |
| 1024² one channel (BC4) | 19 ms |
| Sponza, 198 assets, 103 MB, 8 threads | **1.25 s** |
| Sponza, one thread | 5.92 s |
| Sponza again, nothing changed | 4.5 ms |
| The sandbox's demo (12 assets) | 43 ms; 0.5 ms cached |

**Loading** (`cargo bench -p kiln-assets` on Windows, files on `C:`).
"Frame" includes the GPU finishing it (`wait_idle`); "144 Hz" starts a
frame every 6.94 ms as a game would.

| Set, budget | Load | Worst frame | Frame p99 | `update` p50 / worst |
|---|---|---|---|---|
| Sponza (95 MB textures), 144 Hz, 8 MB | **100 ms** | **0.51 ms** | 0.48 ms | 26 / 133 µs |
| Sponza, 144 Hz, 4 MB | 240 ms | 0.48 ms | 0.43 ms | 12 / 251 µs |
| Sponza, 144 Hz, 32 MB | 29 ms | 1.39 ms | 0.98 ms | 124 / 325 µs |
| Synthetic (140 MB), 144 Hz, 8 MB | 143 ms | 0.71 ms | 0.57 ms | 15 / 236 µs |
| Synthetic, 144 Hz, 32 MB | 61 ms | **30.5 ms** | 7.6 ms | 81 / 654 µs |
| Sponza, frames back to back, 8 MB | 21–26 ms | 0.25–2.1 ms | 0.19–0.21 ms | 0.1 / 16–39 µs |
| Synthetic, back to back, 8 MB | 33–37 ms | 2.6–3.4 ms | 0.27–0.38 ms | 0.1 / 90–117 µs |

- **GPU copy: 60–80 µs per MB** (12–16 GB/s). The loader reads and
  checks at 4–6 GB/s from the OS's cache; a cold first read of Sponza
  ran at 135 MB/s (763 ms).
- An idle frame's `update`: under 0.1 µs, **0 allocations** in every
  scope (tested).
- Back to back (frames every ~50 µs, not a real game) a frame still
  meets the loader's device calls now and then (2–3 ms, the GPU wait or
  the submit); at 144 Hz they didn't show. The first frame of a fresh
  GPU takes 13–21 ms (driver start-up), loading or not.
- Before D107's fixes (no back-pressure, 32 MB, `COPY_SRC` staging):
  144 Hz frames of 19–33 ms while loading.

**Hot reload** (the end-to-end test, in WSL, files local): saving a
source → the store has the new version: **250–350 ms** (the baker's
150 ms settle, the bake, up to 250 ms until the loader's journal poll).

**Memory:** Sponza's 103 MB of baked files hold 95 MB of textures on the
GPU (the BC data copied as is) and its meshes in the game's memory
(plus a GPU copy per renderer); no CPU copy of a texture is kept.

**Materials' cost** (`cargo bench -p kiln-render --bench meshes`,
against D88; the cubes untextured, the default material):

| | D88 Vulkan | Now | D88 DX12 | Now |
|---|---|---|---|---|
| forward (23,000 in view) | 209 µs | 214–222 µs | 190 µs | 201–204 µs |
| overview (100,000) | 544 µs | 570–579 µs | 528 µs | 562–564 µs |
| sky (757) | 104 µs | 106–108 µs | 90 µs | 98–100 µs |
| forward, no MSAA | 147 µs | 150–157 µs | 143 µs | 148–149 µs |
| CPU, overview | 52 µs | 46–48 µs | 79 µs | 85–96 µs |

GPU +2–6% (DX12's sky +10%): the vertex shader's material lookup and
three more outputs (uv, world position, material) for every mesh,
textured or not. Accepted; skipping textures for untextured materials
didn't change it (D107, point 8).

**Checks:** `cargo test --workspace --all-features` on Linux and `cargo
wtest --workspace --all-features` on Windows pass (the GPU tests on
llvmpipe and the RTX; the texture tests also on DX12 and, colours only,
on GL); `zero_alloc` (kiln 0, wgpu 175–185); `flight.replay` still
matches (the sandbox's simulation is untouched).

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.40 s | 0.41 s | 0.42 s | 0.43 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.46 s | 0.48 s | 0.48 s | 0.49 s | 5 s |
| Engine (`crates/render/src/meshes.rs`) | 0.65 s | 0.65 s | 0.65 s | 0.65 s | 5 s |
| Engine (`crates/core/src/pool.rs`) | 0.72 s | 0.71 s | 0.74 s | 0.73 s | 5 s |
| Engine (`crates/assets/src/lib.rs`) | 0.47 s | 0.45 s | 0.49 s | 0.49 s | 5 s |
| Engine (`crates/format/src/file.rs`) | 0.71 s | 0.69 s | 0.71 s | 0.67 s | 5 s |

**Not yet checked by hand at the machine:** the sandbox in its window
with `KILN_ASSETS` and `kiln-bake --watch` (saving a texture, the
showcase file); the problems list's look at window sizes other than
1280 × 720. A headless render of the sandbox with the demo models (and
with a texture deleted: magenta checker, the problems list) looked
right.

---

## D109. Entities: a typed store per kind of thing, not an ECS

*2026-12-09, Phase 12 research.*

**Question:** how does a game on kiln store its things (ships, bullets,
monsters, pickups)? The options were an archetype ECS (each entity is a
row in a table of its component set; Bevy, hecs, Unity Entities,
Unreal Mass), sparse sets (one array per component plus an index;
EnTT, shipyard), or plain typed arrays with handles (one store per kind
of thing; Bitsquid's component managers, Catherine West's generational
indices).

**Evidence** (scratch program `world`: release, thin LTO, mimalloc v2,
best of 30 runs on an idle machine; `x86-64-v3`, which decides (D80);
the same code and data for each model. A thing has a position,
velocity, rotation, health, tint and mesh; 30% also carry poison, an
optional component. Half the things were despawned and respawned first,
so the order is that of a game that has been running):

| 100,000 things | bevy_ecs 0.20.1 | hecs 0.11.2 | shipyard 0.11.5 | **typed store, one struct (64 B)** | typed store, a `Vec` per field |
|---|---|---|---|---|---|
| Spawn, first fill (ns each) | 182 | 62 | 100 | **14** | 17 |
| … allocations | 709 | 214 | 22,197 | **0** (room reserved) | 0 |
| Move: `pos += vel * dt` (µs) | 86 | 68 | 520 | **51** | 17 |
| Poison, the 30% that have it (µs) | 20 | 13 | 45 | 204 branching, **57** branchless | 199, 29 |
| Extract to 48-byte instances (µs) | 196 | 171 | 434 | **89** | 83 |
| Look up by handle (ns, 10,000 random) | 5.7 | 12.0 | 31.8 | **1.2** | 1.1 |
| Despawn + spawn (ns) | 139 | 83 | 183 | **23** | 37 |
| Add + remove a component (ns) | 129 | 134 | 36 | **6.1** (a field set) | 5.0 |
| Allocations, steady state | 0 | 0 | 0 | 0 | 0 |

At 10,000 things the order is the same (move 8.3 / 6.6 / 37 / 5.2 /
1.0 µs; lookup 3.0 / 11.1 / 34 / 0.8 / 0.8 ns).

- **The typed store wins every case except one:** an optional
  component held by a minority. An archetype ECS visits only the
  poisoned 30%; a store of all monsters visits everyone, and a branch on
  a 30% random flag mispredicts (204 µs). Written branchless it is 57 µs
  against 13–20. kiln's answer is to keep state that comes and goes in
  its own store, listing who has it (D110: four times faster again).
- **A `Vec` per field (SoA) is 3× faster on narrow loops** (move 17
  against 51 µs) and the same on wide ones (extract). Written by hand it
  is awkward (seven `swap_remove`s per despawn); a game splits a hot
  part into a second store when a profile says so. Our Machinery's
  advice is the same: an array of structs by default, SoA for the hot
  loops.
- **Under `native` (AVX-512) one struct is slower:** move 176 µs,
  extract 450 µs (v3: 51, 89). That is D86's scatter-store effect; SoA
  doesn't show it. v3 decides (D80), and the build keeps an eye on it.
- Bevy's per-thing cost includes change detection: every `&mut` access
  writes a tick. Its 0.19 `contiguous_iter`, which hands out whole table
  slices, measured 5.58 → 1.58 µs for 10k things in Bevy's own post.

**Compile time** (scratch workspace `compile`: the same small game
three ways, with 6 kinds of data, 6 systems, spawning and despawning.
kiln's `dev` profile; edit = change a constant in the game's file and
rebuild; median of 7):

| | bevy_ecs | hecs | typed store (60-line `Store<T>`) |
|---|---|---|---|
| Clean build with dependencies | 19.2 s (87 crates) | 1.65 s | 0.18 s |
| Edit to built, `dev` | 0.37 s | 0.20 s | **0.15 s** |
| Edit to built, `fast` | 0.33 s | 0.20 s | **0.15 s** |

All fit D28's 2 s. Bevy's generic system and query code is
monomorphized in the game crate, so its share grows with the game.

**What others do** (the survey; sources linked):
- Godot is not an ECS: its nodes are "just interfaces to the actual
  data being processed inside servers", and it calls ECS's benefits
  "very limited" for its goals
  (<https://godotengine.org/article/why-isnt-godot-ecs-based-game-engine/>).
- Bitsquid / Our Machinery: per-type managers owning arrays, and weak
  handles of index + generation. Niklas Gray's default is "an array of
  structs with holes"
  (<https://bitsquid.blogspot.com/2014/09/building-data-oriented-entity-system.html>,
  <https://ruby0x1.github.io/machinery_blog_archive/post/data-structures-part-1-bulk-data/index.html>).
- Catherine West (RustConf 2018): an ECS isn't essential; "just use
  Vecs and indexes" (<https://kyren.github.io/2018/09/14/rustconf-talk.html>).
  LogLog Games: most of what people credit to ECS comes from generational
  arenas (<https://loglog.games/blog/leaving-rust-gamedev/>). Dennis
  Gustafsson (Teardown) prefers plain structs with explicit update
  functions (<https://blog.voxagon.se/2025/03/28/thoughts-on-ecs.html>).
- Unity Entities warns: "Avoid adding components one at a time" (1M
  adds: 35 ms by array, 170 ms through a command buffer)
  (<https://docs.unity3d.com/Packages/com.unity.entities@1.4/manual/optimize-structural-changes.html>).
  Flecs 4.1 added "non-fragmenting" components and hierarchies because
  archetype splits hurt (<https://github.com/SanderMertens/flecs/releases>).

**Decision:** **`kiln-world` gives a game typed stores, not an ECS.**
A game declares its world as plain Rust:

```rust
struct World {
    ships: Store<Ship>,
    bullets: Store<Bullet>,
    enemies: Store<Enemy>,
}
```

- **`Store<T>`** is a dense `Vec<T>` (no holes), plus an index from
  `Handle<T>` (kiln-core's index + generation, D79) to the position in
  that `Vec`. `add` returns a handle; `remove` swaps the last item into
  the hole; `get`/`get_mut` by handle check the generation (a stale
  handle gets `None`, never another thing). `as_slice` / `as_mut_slice`
  give the live things in one slice: `ctx.jobs.for_each_chunk` takes it
  directly (D66), and the state hash reads it (D113). `handle_at(i)`
  goes from a position back to a handle.
- **The order is deterministic:** the same adds and removes give the
  same order on every machine and thread count. There is no hash map
  and no address-dependent ordering (D1, D69).
- **Removing while iterating:** `retain(|t| ..)`, or mark things in a
  job and `retain` after it. Things added mid-tick go into the store at
  once (their handles are valid); a loop over a slice never sees them.
- **Optional state goes in its own store**, which names its owner by
  handle (D110), not an `Option` in every thing. That is the case where
  an archetype ECS was faster.
- No systems, scheduler or queries: a tick is the game's own functions
  in the order it writes them. That is what kiln already does, and the
  order is visible in the code.
- `T: Copy` (no heap inside a stored thing). Snapshots are then a
  `memcpy` (D113), and a tick that touches stores can't allocate
  through them. Room is reserved up front (`with_capacity`); growing
  past it is counted, like the arena (D70).
- Cross-kind references are typed handles (`Handle<Enemy>`). Code that
  must refer to "any thing" (physics bodies, Phase 13) holds a small
  `(kind, handle)` value the game defines.

**Costs accepted:** an archetype ECS's flexibility of adding behaviour
to any entity at run time, its automatic parallel scheduling and its
change detection. kiln's games know their kinds of things when they are
written; change tracking happens where it pays, per 256-instance block
in the renderer (D84).

---

## D110. Timed effects: one flat list per kind of effect, naming its target, with an end tick

*2026-12-09, Phase 12 research.* The action RPG's core loop: poison,
slows and drains, many at once on many monsters, stacking.

**Evidence** (scratch `world`, `x86-64-v3`; steady state after 600
ticks; effects land at random (seeded) and last 2–6 s; about 10 alive
per monster. Kinds: two damage-over-time kinds summed, slows take the
strongest. ns per live effect per tick, then µs per tick):

| Layout | 1,000 monsters (~10,000 effects) | 10,000 | 100,000 | Allocations |
|---|---|---|---|---|
| `[Effect; 16]` inline per monster, countdown | 2.14 (21.6 µs) | 3.36 | 3.40 | 0; **3% of new effects dropped** (full) |
| One flat list of all effects, target index, countdown, `retain` | 1.23 (12.4 µs) | 2.71 | 2.81 | 0 |
| **A flat list per kind, target index, end tick, one `retain` pass** | **0.71 (7.1 µs)** | **0.76** | **0.85** | 0 |
| `Vec<Effect>` per monster | 2.14 (21.6 µs) | 3.76 | 3.95 | yes (92 per 60 ticks at 10,000) |
| bevy_ecs: effect entities with a `Target` | 4.35 (43.9 µs) | 5.35 | 6.30 | 0 |

`native` gave the same order (0.68 / 0.74 / 0.85 for the list per
kind). The flat lists and the per-kind lists give bit-identical health
totals: same maths, same order per target.

- **Per kind** removes the `match` on the effect's kind, a branch on
  random data that mispredicts. The **end tick** (`ends: u32`, against
  the tick number) means the list is only read each tick; a countdown
  writes every effect every tick. Together they are 4× faster than the
  usual layouts.
- **Inline arrays need a cap:** with a mean of 10 effects, 16 slots
  overflowed for 3% of new effects (a Poisson tail). Unity's dynamic
  buffers spill to the heap and never come back.
- Effects as entities (the Bevy way, e.g. `bevy_alchemy`) pay for a
  random lookup of the target and an entity spawn/despawn per effect.

**Decision:**
- **`Effects<E>`** in `kiln-world`: a flat, dense list per kind of
  effect, each entry `{ target: Handle<T>, value, ends: tick, source }`.
  Ticking is one pass that applies each live effect to a per-target
  accumulator the game reads (a sum or a max), and drops the expired
  ones in place (`retain`, order kept: deterministic). New effects push
  to the end. No allocation once reserved.
- **Stacking rules per kind**, after Unreal GAS's three axes: separate
  instances (each poison ticks on its own; PoE 2's rule of only the
  strongest N counting is a rule on top), or one per target refreshed
  or merged. Merging needs a find by target: a per-target "has one at
  index i" array, kept by the list, not a search.
- A target that dies: its effects are dropped on the next pass (the
  handle no longer resolves), not searched for.
- Effects tick on the fixed tick only (D45), so replays match. The
  accumulators are per-target arrays indexed by store position, filled
  in list order. That stays deterministic on any thread count when the
  game splits the work by kind or by chunks of targets (D69).
- 1,000 monsters × 10 effects: **7 µs a tick** on one thread. The
  roadmap's "Measure it" asked for that.

---

## D111. Transforms: position-rotation-scale, roots never propagate, hierarchies in level order with dirty flags

*2026-12-09, Phase 12 research.*

**Evidence** (scratch `world`; 100,000 nodes: 10,000 lone roots,
10,000 "ships" with 4 turrets each, and a barrel on each turret, so
three levels; ns per node, `x86-64-v3`; `native` within ±20%):

| Method | ns/node | 100,000 nodes |
|---|---|---|
| **Level order (parents before children), TRS compose**, all nodes | **4.3** | 430 µs |
| Level order, `Mat4` (build + multiply) | 5.2 | 520 µs (native: 384) |
| Level order, TRS, parents scattered in memory | 6.5 | 648 µs |
| **Level order, TRS, dirty flags, 1% of ships moved** | **0.53** | 53 µs |
| Tree walk from roots, child lists, nodes stored in random order | 12.2 | 1,219 µs |
| Rebuilding the level order from parent links (depth, counting sort) | 1.2 | 122 µs |

- Level order is a straight loop: `world[i] = world[parent[i]] ∘
  local[i]`, the parent always already done. The tree walk chases
  pointers: 2.8× slower.
- TRS (position, quaternion, scale) composes about as fast as a matrix
  under v3, and it is what the renderer's instance holds already (D75):
  no conversion at hand-off. A rotated child of a non-uniformly scaled
  parent picks up shear that TRS can't hold. Unity calls this "lossy
  scale" and accepts it; Unity Entities restricts `LocalTransform` to
  uniform scale.
- Bevy runs parentless entities on a separate path
  (`sync_simple_transforms`) and marks dirty trees so propagation skips
  whole clean subtrees. Bitsquid kept chains short (n ≤ 5) and updated
  immediately (survey: <https://docs.rs/crate/bevy_transform/0.19.0/source/src/systems.rs>,
  <https://bitsquid.blogspot.com/2014/10/building-data-oriented-entity-system.html>).

**Decision:**
- **`Transform` = position `Vec3`, rotation `Quat`, scale `Vec3`**,
  composed as TRS (`parent ∘ child`); non-uniform scale under rotation
  is lossy, documented. Matrices only at the GPU.
- **Most things are roots and never propagate:** bullets and monsters
  keep their own transform in their own struct and hand it straight to
  the renderer.
- **`Hierarchy`** in `kiln-world`, for the few things that are
  attached (a boss's turrets, a weapon on a ship, a loaded scene's
  nodes): nodes `{ parent, local, world }` in level order with dirty
  flags. A propagation pass costs ~0.5 ns a node when little moved. The
  order is rebuilt only when links change, never per tick. A node's
  owner (a game struct) holds its handle; parents may be any node.
- Deterministic: one serial pass in a fixed order. A level is a
  natural parallel chunk if a game ever needs it.

---

## D112. The render hand-off: instances written per tick, interpolated on the GPU by the cull pass

*2026-12-09, Phase 12 research.* D75 left this for Phase 12: "upload
per tick, interpolate on the GPU".

**Question:** the simulation ticks 60 times a second; frames come at
144 (or 240). Between ticks the picture should move smoothly
(interpolation between the last two ticks, alpha from D45). Who does
the blending, and when are instances sent?

**Evidence, CPU** (scratch `world`, 100,000 instances, one thread,
`x86-64-v3`):

| Per frame | µs |
|---|---|
| Copy the current state into 48-byte instances | 90 |
| Interpolate previous → current (lerp position and scale, nlerp rotation) | 307 (native: 632) |
| Upload all 100,000 changed instances (D88, "all changed", CPU) | +160 |

**Evidence, GPU** (`cargo bench -p kiln-render --bench meshes` on
Windows, RTX 5070 Ti, Vulkan, 1080p, MSAA 4×, in a scratch copy of the
repository whose cull pass reads a *previous* buffer beside the
instances, blends them by alpha, culls the blended instance, and writes
it to a third buffer the vertex shader reads):

| Camera | Today | Interpolated in the cull pass | + a 4.8 MB GPU copy current → previous every frame |
|---|---|---|---|
| forward (23,000 visible) | 220.9 µs | 224.6 µs | 225.3 µs |
| overview (100,000 visible) | 578.5 µs | 594.8 µs | 597.3 µs |
| sky (757 visible) | 106.9 µs | 111.1 µs | 110.4 µs |
| overview, no MSAA | 497.0 µs | 514.0 µs | — |
| CPU per frame | 47–52 µs | 47–48 µs | 49–50 µs (+4–7 wgpu allocations) |

(The bench's "cull only" timings read 1.4 µs in both builds, so they
don't see the extra work. The totals do.)

- **On the GPU interpolation costs 4–17 µs a frame at 100,000
  instances.** On the CPU it costs ~470 µs a frame on one thread (blend
  + upload), or about 200 µs spread over the jobs, at every frame rate.
  Moving things also need no upload on frames without a tick: at
  144 Hz, 58% of frames send nothing.
- The survey found no shipped engine that interpolates instances in a
  shader. Godot's MultiMesh keeps a previous buffer and blends on the
  CPU; its maintainers said two GPU buffers "should scale better"
  (<https://github.com/godotengine/godot/pull/91818>). Unreal's
  `StateStream` hands closed ticks to the render side, which
  interpolates (<https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/StateStream>).

**Decision:**
- **The game writes instances on the tick**, from its stores (D109),
  usually as one chunked job per kind of thing (`map_into` into a run,
  D88). `render` doesn't touch them for moving things.
- **`MeshRenderer` keeps a previous and a current GPU copy.** When a
  frame follows one or more ticks, the renderer first copies current →
  previous on the GPU (≤3 µs for 4.8 MB), then uploads the blocks
  changed since the last upload (D84). **The cull pass blends by the
  frame's alpha** (`RenderCtx` has it, D45). It culls the blended
  instance and writes it for the vertex shader.
- **Teleports:** `instances.snap(handle)` (spawned, respawned, warped)
  makes that slot draw its current value at any alpha. Without it, a
  respawn would slide across the map for one tick.
- Two ticks in one frame (under 60 fps) blend the last uploaded tick to
  the newest, which is a small visual skip at a frame rate where
  smoothness is already gone. Keeping the previous blocks on the CPU
  too would fix it; the build decides if it shows.
- What isn't instanced (2D, debug lines, the camera) is blended on the
  CPU by the game with `alpha`, as the sandbox's camera is now. A
  helper `Transform::lerp(prev, cur, alpha)` makes that one line.
- Rendering on its own thread later (the roadmap's hand-off) is easier
  this way: the tick's instances are already the closed state handed
  over.

---

## D113. Snapshots, save games, scene files and the state hash

*2026-12-09, Phase 12 research.*

**Evidence** (scratch `world`, 100,000 monsters of 64 bytes + the
store's index, 7.6 MB):

| | `x86-64-v3` | `native` |
|---|---|---|
| Copy the stores into a kept buffer (a snapshot) | 104 µs | 90 µs |
| XXH3-64 of the snapshot | 133 µs | 48 µs |
| Copy back (restore) | 87 µs | 76 µs |
| Hash through `StateHasher::write_f32s` (D92: ~0.9 ns per 36 bytes) | ~190 µs one thread; the sandbox splits it into chunks | |

**What others do** (the survey):
- **Factorio:** replays can't seek or rewind and break across versions
  (<https://wiki.factorio.com/Replay_system>). Saves write an ID mapping
  first, then the migrations applied, then the data; references become
  IDs assigned at save time
  (<https://gist.github.com/Rseding91/a309cf0a30782a2e96ef081c39326f42>).
- **Protobuf's rule** for formats that must outlive versions: field
  numbers are never reused, and adding fields is safe
  (<https://protobuf.dev/programming-guides/proto3/>).
- **Rollback netcode** (GGPO, GGRS) saves raw state every frame through
  callbacks and never across builds.
- **Bevy's scenes** go through reflection and a type registry; its new
  BSN format can't load files yet. **Godot's `.tscn`** has a format
  version, a `uid` per file, references by id, and leaves out
  properties at their defaults
  (<https://docs.godotengine.org/en/stable/engine_details/file_formats/tscn.html>).

**Decision:**
- **Snapshots** (for replays, D57): a copy of every store (`T: Copy`,
  so a `memcpy`, ~0.1 ms for 100,000 monsters) and its index, so
  handles stay valid after a restore. They are valid only for the same
  build (`Config::build_id`, as replays are) and never versioned. The
  replay keeps one every few seconds in a bounded ring (memory budget
  first: 7.6 MB × a snapshot every 10 s is 2.7 GB an hour, so the
  interval follows the world's size). F6 and seeking then start from
  the nearest snapshot before the wanted tick, not from tick 0.
  `Game::save_snapshot` / `load_snapshot` (provided as "can't", like
  `hash_state`) let the runtime ask.
- **Save games** must survive a new build, so they are a different
  format: **tagged fields**, protobuf's rule (a field number is never
  reused; unknown fields are skipped; missing ones get defaults),
  written by the game for the state worth keeping (the player, the
  unlocks, the run), not a dump of every store. References between
  saved things are saved as IDs assigned at save time, never as slot
  numbers. A format version and a migration list in the header, after
  Factorio. Saved through the asset writer's atomic temp + rename
  (D105).
- **Scene files are baked** like any asset (D99–D101). Source: a glTF
  scene from Blender, where a node's custom properties (glTF `extras`;
  the `gltf` crate's `extras` feature) say what it is (`kind =
  "turret"`, `hp = 40`), or a small text file listing the same. Baked:
  records `{ kind: Name, parent, local Transform, model: Name, params }`
  in level order (D111), read in place. Loading calls the game's
  spawner for each record: a sorted table of `(Name, fn)` the game
  registers, searched at load only (D101). There is no reflection. A
  `kind` the game doesn't know is an error in the problems list (D106).
  The shoot-'em-up's waves are timed lists of spawns: the same records
  plus a tick.
- **The state hash** stays the game's `hash_state` (D59). Stores make
  it short: `store.hash_into(h)` for `T: bytemuck::Pod` writes the
  slice as words through `write_f32s` (−0.0 and NaNs canonicalized,
  D61). That can only make two different states look equal, never
  equal ones differ. A store of non-`Pod` things hashes through a
  per-thing function the game gives. Chunked on the jobs, as the
  sandbox does (D69, D92).

---

## D114. Phase 12 as built: stores, effects, the hand-off, scenes, snapshots, saves, and where the build left the research

*2026-12-09, Phase 12 build.* What was built (ROADMAP's Phase 12), and
each place the build departed from D109–D113, with the reason.

**How a game uses it:**

```rust
// The simulation: a struct of stores, cloned whole into snapshots.
#[derive(Clone)]
struct World {
    monsters: Store<Monster>,                 // T: Copy (D109)
    poison: Effects<Monster, f32>,            // a flat list per kind (D110)
    tree: Hierarchy,                          // attached things only (D111)
}
// Game::reset: `store.reset()` (not `clear`) so handles start over.
// Game::update, each tick:
w.poison.tick_sum(ctx.tick, &w.monsters, &mut damage);   // accumulators by place
ctx.jobs.for_each_chunk(w.monsters.as_mut_slice(), 2048, |job, chunk| ...);
w.poison.add(Effect::new(handle, ctx.tick, 240, 5.0));
instances.run_mut(run)...;                    // written on the tick (D112)
instances.snap_in_run(run, i);                // a respawn jumps, never slides
// Game::save_snapshot / load_snapshot: s.save(&self.world) / s.load(&mut self.world)
// A level: assets.load_scene(name!("levels/1.scene")); assets.wait();
spawners.add(name!("tower"), spawn_tower);    // fn(&mut World, &Spawn) -> Option<NodeHandle>
spawners.spawn(&mut world, &assets.scene(h).unwrap(), 0..=0, &mut problems);
// A save game: numbered fields (kiln_world::save)
let mut w = SaveWriter::new(name!("my game"), 1);
w.vec3(1, player.position).u32(2, player.hp);
kiln_world::save::write_file(&path, &w.finish())?;
```

**Built** (crate docs give the details):
- **`kiln-world`** (new): `Store<T>` (dense `Vec<T>` + handles +
  its own slot index; `add`, `remove` (swap-remove), `retain`, slices,
  `hash_into`, `clone_from` reusing memory, `reset`), `Effects<T, V>`
  (`Separate` or `OnePerTarget`; `tick`, `tick_sum`, `tick_max`,
  `add_or_merge`, `hash_into`), `Hierarchy` (level order, dirty and
  moved flags, `set_parent` re-sorts with a counting sort), `Spawners`
  (D113's table), `save` (writer, reader, `write_file`). Property tests
  against simple models for all of them; random save files and damaged
  ones (3,000) never panic.
- **`kiln-math::Transform`** (TRS, `*` composes, `lerp`, `to_mat4`).
- **`kiln-render`**: `Blend { alpha, tick }` on the `FrameEncoder` (the
  runtime sets it); `MeshRenderer` keeps `previous` and a `drawn`
  buffer beside the instances; `cull.wgsl` blends, culls the blended
  instance and writes it to `drawn`, which the vertex shader reads;
  `Instances::{snap, snap_in_run, snap_run}`; `Instance::from_transform`.
- **`kiln-format::scene`** + **`kiln-bake`**: `.scene` text files and
  glTF `extras` baked into scene records; **`kiln-assets`**:
  `load_scene`, `scene`, `scene_version` (its models are asked for when
  it arrives, so `wait` covers them).
- **`kiln-runtime`**: `Snapshot`, `Game::save_snapshot` /
  `load_snapshot`, a ring of them, `Runner::seek`, **F7 rewinds 5 s**,
  `Config::{snapshot_every, snapshots}`; **`kiln-replay`**:
  `Recording::{end, cursor_at, truncate}`.
- **The sandbox** (`games/sandbox/src/world.rs`): the crowd in a
  `Store<Monster>` with poison, slow and drain lists; monsters die and
  are replaced (the store's churn, and snaps); an arena of towers and
  props from `levels/arena.scene`; **G** carries a tower, **R**
  restarts, **F3** saves, **F4** loads.

**Where the build departed from the research:**

1. **`Transform` lives in `kiln-math`**, not `kiln-world`: the
   renderer's `Instance::from_transform` needs it, and `kiln-render`
   doesn't depend on `kiln-world`. `kiln-math` stays dependency-free.
2. **A store's handle index is its own**, not `kiln-core`'s `Pool<u32>`:
   a slot is (generation, place), a free list threaded through `place`,
   one compare per lookup. The effects tick went 1.23 → 0.98 ns an
   effect with it (the pool's enum states cost a branch per lookup).
3. **An effect's end tick is `u32`** (the low 32 bits of the tick): an
   effect is 16 bytes, not 24, 10% faster; it wraps after 2.3 years at
   60 ticks a second (documented). The `Separate` stacking has its own
   loop without the one-per-target bookkeeping (1.99 → 1.23 ns).
4. **Effects name their target by handle, not by place** (D110's
   scratch used the place): stores swap-remove, so a place changes
   hands. The handle check is a random read of the store's index, so
   the tick costs 0.97 ns an effect at 1,000 monsters (research 0.71),
   1.64 at 10,000 (0.76) and 2.54 at 100,000 (0.85). 1,000 monsters × 10
   effects: 9.8 µs a tick against the research's 7. Accepted for now; a
   list kept in target order (or places fixed up on removal) would win
   it back if a game needs a million effects.
5. **The hand-off** is as D112 says, with three details: the alpha and
   the tick number ride on the `FrameEncoder` (`Blend`), so
   `MeshRenderer::prepare` keeps its signature; current → previous is
   copied on the GPU **only on the first frame after a tick, and only
   if they differ** (a static scene copies nothing); snaps are kept per
   change epoch for 16 epochs, so a renderer that missed a few frames
   still snaps, and one further behind resends everything. Instances
   added to a store snap by themselves (no slide in from the slot's
   last owner).
6. **A snapshot is a list of typed parts** (`Snapshot::save(&value)` /
   `load(&mut value)`, each a `Box<dyn Any>` kept and overwritten with
   `clone_from`), not raw bytes: any `Clone` value works, and for stores
   of `Copy` things it is the same `memcpy`. After the first few, saving
   allocates nothing. The ring is **24 snapshots, one every 300 ticks**
   (2 minutes back), set by `Config`, not by a memory budget: the
   runtime can't see a part's size, so the docs give the sum (the
   sandbox: ~6 MB each, ~140 MB for the ring, in `Scope::Dev`).
   A snapshot also keeps the action state (presses are edges) and a
   cursor into the recording. **Seeking runs the ticks from the
   snapshot to the exact tick at once** (≤300 at 60 a second) and
   replays on from there, checking hashes; F6 still replays from tick 0.
7. **Save games keep a version number, not a migration list**: one game
   owns its format, and `if file.version() < 3 { … }` in its loading
   code is the migration. A list (Factorio's) waits for mods. Wire
   format: protobuf's keys and varints; floats as 4 bytes; lists of
   floats packed; messages nested with a 5-byte length filled in at
   `end()`; names as 8 bytes. Header: `KILNSAVE`, layout version, the
   game's `Name` (another game's save is refused), the game's version;
   XXH3-64 at the end.
8. **Scenes:** the text form is a line per record, `kind x y z
   key=value…` (`name`, `parent` by an earlier name, `model`,
   `yaw/pitch/roll` in degrees, `scale`, `tick`; any other key is a
   parameter, a number or a name). glTF nodes with a `kind` property
   become records; plain nodes between them pass on their transform.
   Records are parents first (checked: a parent comes before its child),
   which is all `Hierarchy` needs. Name values keep their text in the
   file, for messages. A record whose kind has no spawner is skipped and
   named in the problems text; its children still spawn under its
   parent. `Spawners::spawn` takes a tick range, for waves.
9. **`Store::reset`, `Hierarchy::reset` and `Pool::reset`** (new, not
   in the research): `clear` bumps every handle's generation, so stale
   handles never match, but then a second `Game::reset` hands out other
   handle bits than the first, the effect lists hash their targets'
   handles, and every replay diverged at tick 0. `reset` starts the
   generations over; the docs say to use it only when no handle is
   kept (a game's reset). Found by the sandbox's end-to-end test.
10. **`Effects::hash_into` stages words and hashes them in bulk** (three
    hasher calls an effect before): the sandbox's `hash_state` 218 → 98
    µs, its tick 1.06 → 0.83 ms. Like `hash_pod`, words that read as
    `-0.0` or NaN are made canonical: two states may rarely hash alike,
    never two equal ones differently.
11. **Loading a save mid-recording**: a replay records input, not files,
    so F4 in a replay reads the save file again; the replay matches
    while the file is unchanged. An edited scene takes effect at a
    restart (R) or reset, as D106 says for simulation data. A shipped
    game would start a new recording at a load.

**Checked by hand** (Windows, 2026-12-09): the arena loads and a tower
can be carried (G). Not yet confirmed one by one: R, F3, F4, F7, and
editing `arena.scene` under `kiln-bake --watch`.

**CI:** the research push's Linux job died of a segfault in
`kiln-render`'s unit tests (llvmpipe), as `tests/gpu.rs` once did (D65).
Not reproduced here in 240 runs on 1, 2, 4 and 8 cores. The unit tests
that open a GPU now run one at a time and write their names to stderr
past the test framework's capture (`gpu_test`), so another crash would
say which test it was in.

---

## D115. Phase 12 measurements

*2026-12-09, Phase 12 build.* WSL2 on the 8-core machine, the RTX 5070
Ti on Windows for the GPU; idle first (30 s over 92%).

**Stores** (`cargo bench -p kiln-world`, 64-byte things):

| 100,000 things | `x86-64-v3` | `native` | D109's research (v3) |
|---|---|---|---|
| spawn (room reserved) | 2.28 ns | 2.06 ns | 14 ns ¹ |
| move (`pos += vel * dt`) | 49.7 µs | 156.6 µs ² | 51 µs |
| extract to 48-byte instances | 87.6 µs | 85.5 µs | 89 µs |
| look up by handle | 0.98 ns | 0.84 ns | 1.2 ns |
| despawn + spawn | 12.6 ns | 13.2 ns | 23 ns |
| snapshot (`clone_from`) / restore | 99 / 99 µs | 116 / 99 µs | 104 / 87 µs |
| `hash_into` (things + handles) | 218 µs | 177 µs | ~190 µs |

All with 0 allocations (despawn + spawn in steady state too). At
10,000: move 4.8 µs, snapshot 10 µs.
¹ The research timed spawning with the index's growth. ² The
array-of-structs loop under AVX-512 again (D86); v3 decides.

**Effects** (3 kinds, ~10 live per monster): 1,000 monsters 9.8 µs a
tick (0.97 ns an effect), 10,000 164 µs (1.64), 100,000 2.54 ms (2.54);
0 allocations; `native` the same. See D114 point 4.

**Hierarchy** (100,000 nodes, 3 levels): every node moved 624 µs
(6.2 ns; research 4.3 ns without the moved flags), 1% of the ships moved
43 µs (0.43 ns; research 0.53), nothing moved 38 µs.

**The hand-off** (`cargo bench -p kiln-render --bench meshes`, 1080p,
MSAA 4×, 100,000 cubes; new rows):

| | Vulkan GPU | Vulkan CPU p50 / p99 | DX12 GPU | DX12 CPU p50 / p99 |
|---|---|---|---|---|
| overview (all in view), alpha 1 | 596 µs | 61 / 223 µs | — | — |
| overview, alpha 0.5 (blending) | 598 µs | 58 / 255 µs | 571 µs | 100 / 297 µs |
| the cull alone, alpha 0.5, all in view | 1.5 µs | 21 µs | 19.7 µs | 33 µs |
| 144 Hz, all 100,000 written on each tick | 226 µs | 110 / 285 µs | 200 µs | 176 / 464 µs |

The research's scratch build (D112) measured 595–597 µs for the
overview with blending, against 579 µs without, on its day; this build
matches it (D88's 544 µs was another day's driver and clocks). DX12's
cull grows with what is in view (19.7 µs at 100,000, 7.6 µs at 23,000):
it writes each visible blended instance (4.8 MB at 100,000).

**The sandbox** (100,000 monsters, ~105,000 live effects, two towers;
after 2,700 ticks; a frame of one tick with no GPU, so the crowd, the
effects, the fake work and the runtime):

| | `native` | `x86-64-v3` |
|---|---|---|
| a one-tick frame, p50 | 0.83 ms (1.06 before D114 point 10) | 1.01 ms ³ |
| `hash_state` | 98 µs (218 before) | 244 µs ³ |
| snapshot save / load (after the first) | 100 / 100 µs | 102 / 102 µs |
| the first snapshot (allocates, `Scope::Dev`) | 1.7 ms | 1.8 ms |
| save game: 2.0 MB, write / load | 10–17 ms / 0.6–0.7 ms | |

³ Measured before point 10's change.
In the window (Windows, RTX, `--profile fast`, 144 Hz vsync, the baked
arena): 137 fps, GPU 0.42 ms p50, CPU 0.64 ms p50, **0 kiln
allocations a frame**.

**Checks:** `cargo test --workspace --all-features` (Linux, GPU tests
on llvmpipe) and `cargo wtest --workspace --all-features` (Windows, the
RTX) pass; the blend test also on DX12; `zero_alloc` 0 kiln
allocations on both. `flight.replay` was re-recorded on Windows (the
crowd changed, and the script now presses R) and replays bit-identically
on Linux and Windows, on 1, 2, 4 and 8 threads.

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.43 s | 0.43 s | 0.45 s | 0.45 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.50 s | 0.49 s | 0.53 s | 0.51 s | 5 s |
| Engine (`crates/render/src/meshes.rs`) | 0.66 s | 0.70 s | 0.68 s | 0.69 s | 5 s |
| Engine (`crates/core/src/pool.rs`) | 0.77 s | 0.76 s | 0.77 s | 0.78 s | 5 s |
| Engine (`crates/world/src/store.rs`) | 0.50 s | 0.49 s | 0.51 s | 0.51 s | 5 s |
| Engine (`crates/assets/src/lib.rs`) | 0.50 s | 0.51 s | 0.53 s | 0.53 s | 5 s |
| Engine (`crates/format/src/file.rs`) | 0.75 s | 0.76 s | 0.73 s | 0.76 s | 5 s |

---

## D116. Moving things: a uniform grid over the ground, rebuilt every tick from the game's stores

*2026-12-09, Phase 13 research.*

**Question:** which broad phase finds the pairs of moving things that
touch (monsters in a crowd, bullets and enemies), from 1,000 to 100,000
of them? The candidates: a uniform grid, sort-and-sweep (SAP), a
dynamic bounding-volume tree (what Box2D v3, Jolt and rapier 0.27+ use),
a tree rebuilt every tick.

**Evidence** (scratch program `physics`, module `broad`: release, thin
LTO, mimalloc v2, `x86-64-v3`, idle machine, best of 30 ticks. Bodies
are spheres of radius 0.3–0.6 m on the ground moving 3 m/s (5 cm a
tick); "crowd" packs them at 1.5 m² each, "+1% big" makes 1% of them
3 m wide (bosses, towers), "sparse" puts them in 40 packs over a 2 km ×
2 km world. Every method returns the same pair set, checked against
brute force or the grid; µs per tick for every overlapping pair):

| µs per tick | 1,000 | 10,000 | 100,000 | +1% big, 10,000 | +1% big, 100,000 | sparse, 10,000 | sparse, 100,000 |
|---|---|---|---|---|---|---|---|
| Brute force | 318 | | | | | | |
| **Grid, dense cells (counting sort)** | **21** | **248** | **2,615** | **269** | **3,226** | 2,226 | 5,228 |
| … pairs on the job pool (8 threads) | 9 ¹ | **151** | **975** | 164 | 1,595 | 1,276 | 2,633 |
| **Grid, sorted cell keys** (no per-cell memory) | 26 | 327 | 3,465 | | | **262** | **3,189** |
| … pairs on the job pool | 15 | 197 | 1,479 | | | **174** | **1,209** |
| Grid, cells hashed into buckets | 12 | 609 | 7,896 | | | 488 | 6,902 |
| Sort and sweep on X (insertion sort kept between ticks) | 44 | 800 | | 867 | | 353 | 9,915 |
| parry 0.31 BVH, driven as rapier 0.36's `BroadPhaseBvh` (fat leaves, refit, incremental optimise) | 54 | 655 | 7,234 | 766 | 8,396 | 648 | 9,757 |
| parry BVH rebuilt each tick (binned / PLOC) | 152 / 483 | 2,427 / 5,453 | 29,146 / 63,079 | | | | |

¹ Best run; the median at 1,000 is 49 µs: waking the workers costs
more than the work, so small counts stay on one thread.

- **The grid wins every packed case by 2.6–2.8× over the tree** that
  rapier, Box2D and Jolt use, and the tree's "new pairs only" mode
  (change detection) didn't help here: everything moves every tick. A
  tree pays off for big static worlds where most things sleep, which
  kiln's games don't have (their static level is a separate structure,
  D117).
- **Sort and sweep collapses in 2D crowds** (O(n√n): the sweep on X sees
  every body in a strip of the whole world) and the hashed grid loses
  its memory order (neighbour cells land in random buckets): 3× slower
  than the dense grid when packed.
- **A dense grid needs its bounds filled:** sparse 10,000 spends 982 µs
  clearing 2.8 million mostly empty cells. Sorting the bodies by cell
  key (a two-pass radix sort) needs no per-cell memory: the right-hand
  cell follows in the order, and the next row's three cells are found
  by a cursor that only moves forward. It is 1.3× slower than dense
  cells when packed and 8.5× faster when sparse.
- **Where the time goes:** at 100,000 the dense grid's build (counting
  sort) is 490 µs and the pair loop ~2.1 ms, about 4 ns per pair test.
  It is bound by mispredicted short loops, not memory: cells of 1.6 or
  2.4 m (more tests, fewer loops) cost the same, and a branchless write
  saves 20%.
- **Range queries** (200 towers, 9 m reach, 30,000–37,000 found):
  35–66 µs on the grid.
- **Big things** (wider than half a cell) are kept aside and test the
  cells they cover; 1% big costs +8–23%.
- **Parallel and deterministic:** the pair loop splits into 64 bands of
  rows (or of the sorted order); each band writes its own list and the
  lists are joined in band order, so the pairs come out in the same
  order on any thread count (D69). The build stays on one thread
  (≤0.5 ms at 100,000).

**The shoot-'em-up's case** (module `shmup`: a 60 × 34 m screen,
enemies 0.4–1.2 m, bullets 0.1 m at 40 m/s; µs per tick):

| Enemies × bullets | Brute force | Grid of enemies, bullets ask | **Grid of bullets, enemies ask** | Swept bullets (grid of enemies) |
|---|---|---|---|---|
| 200 × 2,000 | 276 | 21 | **15.5** | 34 |
| 200 × 10,000 | 1,383 | 206 | **48** | 368 |
| 1,000 × 10,000 | 6,775 | 414 | **77** | 733 |
| 1,000 × 50,000 | 33,898 | 2,125 | **551** | 3,755 |

- **Put the many small things in the grid and let the few big ones
  ask:** 1.4–5× faster than the reverse, 18–90× faster than brute
  force.
- Testing each bullet's path this tick (a segment against a circle)
  instead of its point costs +60–80% and can't miss a thin or fast
  target; a game picks it for bullets that move more than a target's
  width in a tick.

**Sources:** rapier's changelog (0.27 replaced its sort-and-sweep with
parry's BVH; 0.35 reworked it for large, mostly static worlds):
<https://github.com/dimforge/rapier/blob/master/CHANGELOG.md>. Box3D
(Erin Catto, June 2026) aims its broad phase at "hundreds of thousands
of entities": <https://box2d.org/posts/2026/06/announcing-box3d/>.

**Decision:**
- **`kiln-physics` has no "physics world".** The game's stores
  (D109) hold its things; each tick the game hands a grid its
  positions and radii (slices) and gets back pairs or query results.
  Nothing is kept between ticks, so nothing goes out of sync, and
  snapshots and replays need nothing new (D113).
- **`Grid` is a uniform grid over the ground plane (X and Z)**, rebuilt
  each tick. Height is checked in the exact test, so things at
  different heights still separate; a game with many floors gets more
  candidates, not wrong answers. It **picks its layout each build:
  dense cells when the bounds hold at most 4 cells per body, sorted
  cell keys otherwise.** Cell size is set by the game (twice the usual
  radius); bigger things are kept aside.
- Queries: every pair (one thread or the job pool, in band order),
  everything within a radius of a point, along a segment (swept), or
  in a box. Results are handles' positions in the game's slice, in a
  fixed order. Room is reserved up front: 0 allocations a tick.
- Two groups (bullets against enemies) use two grids or one grid and
  queries; the docs teach "grid the many, query with the few".

---

## D117. The static level: a triangle BVH baked offline, built at run time for generated maps

*2026-12-09, Phase 13 research.*

**Question:** how are rays, sweeps and overlaps answered against a
level's triangles (walls, floors, ramps)? A bounding-volume hierarchy
(BVH) against a 2D grid of triangles; kiln's own against parry's
`TriMesh` (rapier's).

**Evidence** (module `level`: a generated 256 × 256 m level of 138,420
triangles: a hilly floor, 600 boxes and thin walls, stairs, two ramps.
10,000 queries of each kind; ns per query):

| | kiln BVH (binary, binned SAH, 32-byte nodes) | parry 0.31 `TriMesh` | 2 m grid of triangles |
|---|---|---|---|
| Build, 138,420 triangles (1 thread) | 50 ms (9.5 MB) | 24.5 ms | 2.4 ms |
| Ray: picking, down from 30 m | **358** | 361 | |
| Ray: line of sight, 60 m level | **517** | 570 | |
| Ray: a bullet's 5 m | **261** | 309 | |
| Box the size of a character's move (16 triangles found) | 429 | **319** | 370 |
| Build, 64 m map (15,540) / 128 m (40,116) | 5.6 / 14.3 ms | | |

Hit distances agree with parry's to 2×10⁻⁴ m.

- A straightforward binary BVH matches parry on rays and is 1.3×
  slower on box queries (parry tests nodes with SIMD and stops at
  leaf boxes). The grid of triangles is fast for boxes but can't answer
  long rays without a grid walk and duplicates big triangles.
- Building is 50 ms for a big level: fine **offline in `kiln-bake`**
  (read in place from the baked file like meshes, D100) and fine **at
  run time for the tower defense's generated maps** (5–15 ms once, at
  map generation). Parry builds 2× faster; the build can catch up
  (bounds kept in arrays, the top levels split over the job pool) if a
  game needs it.

**Decision:**
- **`Level`: a binary BVH over the level's triangles** (binned SAH,
  16 bins, leaves of ≤4 triangles, children side by side in 32-byte
  nodes, triangles stored in leaf order). Rays (nearest hit, any hit),
  box overlaps, capsule and sphere sweeps, and the planes a character
  touches (D119).
- **Baked by `kiln-bake`** from the glTF meshes a scene marks as
  collision (or its render meshes, by a setting), as a new baked kind;
  **`Level::build`** for maps made at run time. Hot reload swaps it
  like other baked data (D105).
- A 4-wide BVH and a height-field shape for big terrains are later
  options, measured when a game shows rays or terrain as hot spots.

---

## D118. Shapes: spheres, capsules, boxes and static triangles; exact sweeps

*2026-12-09, Phase 13 research.*

**What the games need:** the shoot-'em-up needs circles and boxes on a
plane (ships, bullets, lasers as segments); the tower defense needs
circles for mobs and towers, picking cells with a ray, and box
footprints; the action RPG needs capsules for characters and monsters,
spheres for projectiles and area effects, and static triangle levels.
Nobody needs convex hulls, compound bodies or height fields yet.

**Evidence:** the exact capsule sweep against a triangle (module `cc`)
is built from small pieces with no iteration: the two end spheres swept
against the triangle (face plane, then edges as capsules), each
triangle corner as a ray against the moving capsule, and each triangle
edge against the capsule's side (where the closest points are inside
both segments). It costs about 0.1 µs per triangle tested (a walking move: 3.1 µs for
25 triangles, query included), and it is what
makes the character mover tunnel-free at any speed (D119). Every piece
uses `+ − × ÷` and `sqrt` only.

**Decision:**
- **Shapes: sphere (circle on the ground), capsule, box (oriented),
  static triangles.** Tests between each pair that a game uses:
  overlap, closest points, ray, and sweeps of spheres and capsules
  against triangles and against the grid's spheres and capsules.
- **2D on the ground plane is the grid's job** (D116); the shapes stay
  3D so one set of tests serves all three games.
- Convex hulls (GJK/EPA), height fields and compound shapes wait for a
  game that needs them.

---

## D119. The character controller: an exact capsule sweep, then slide, up to four times

*2026-12-09, Phase 13 research.*

**Question:** how does a character (capsule 0.35 m × 1.8 m) move
through a level without passing through walls, at walking speed and at
a dash? Candidates: the classic sweep-and-slide (Fauerby's "Improved
Collision Detection and Response"; PhysX's and Unity's character
controllers work this way), Box2D 3.1 / Box3D's geometric mover
(gather the planes the capsule touches, solve for the position closest
to the target that satisfies them, cast, repeat), and rapier 0.36's
`KinematicCharacterController` as the baseline.

**Evidence** (module `cc`: 300 capsules × 600 ticks on a 40,116
triangle level (64 m of hills, boxes, 5 cm thin walls, stairs, ramps),
a new random direction every half second, gravity 20 m/s².
"Tunnelled": the capsule's centre crossed a surface in one move.
"Deeper": the capsule ends a move more than 2 cm inside the level):

| Speed | Mover | µs per move, mean / p50 / p99 | Tunnelled | Deeper than 2 cm (worst) | Triangles tested |
|---|---|---|---|---|---|
| 6 m/s (walk) | **sweep and slide** | **3.1 / 2.7 / 9.1** | 0 | 0 | 25 |
| | planes (Box2D's design, kiln's port) | 4.8 / 4.1 / 15.0 | 0 | 0 | 47 |
| | rapier 0.36 | 44 / 28 / 267 | 0 | 0 | |
| 40 m/s (a dash: 0.67 m a tick) | **sweep and slide** | **4.5 / 4.5 / 13.8** | 0 | 0 | 34 |
| | planes | 8.5 / 6.3 / 34 | 0 | 1,988 (6 cm) | 76 |
| | rapier 0.36 | 80 / 47 / 357 | 0 | 190 (3.8 cm) | |
| 150 m/s (2.5 m a tick) | **sweep and slide** | **6.1 / 6.2 / 23** | 0 | 33 (24 cm) | 46 |
| | planes | 15 / 14 / 82 | 218 | 94,298 (35 cm) | 144 |
| | rapier 0.36 | 90 / 55 / 394 | 0 | 3 (3.9 cm) | |

- **Sweep and slide is the fastest and never tunnelled**, at any
  speed, because the sweep is exact (D118): it stops at the first
  touch, slides along the hit plane (along the crease of two), and
  repeats up to 4 times. It is 14–18× cheaper than rapier's controller
  (which casts through parry's general shape-cast code) and needs far
  fewer triangle tests than the plane solver.
- **The plane solver** works at walking speed but its gather radius
  grows with the move, so it tests 2–3× the triangles, and the port
  failed at 150 m/s. That may be the port, not Box2D's design (its docs
  call the mover experimental and give no numbers); its advantage, soft
  limits for pushing through crowds, isn't needed: crowds separate
  themselves (D120).
- **The 33 deep endings at 150 m/s** (one move in 5,500) come from
  creases of three surfaces; the build adds a recovery step (push out
  along the planes of what overlaps, as Godot's `move_and_slide` and
  PhysX's controller do).
- 500 characters moving at once would cost ~2 ms on one thread and
  ~0.3 ms on the pool (estimated from the per-move cost, not measured;
  each mover reads the level and writes only its own character).

**Sources:** Box2D's and Box3D's character mover docs (cast, collide,
solve planes, clip the velocity; "experimental"):
<https://box2d.org/documentation/md_character.html>,
<https://box2d.org/documentation3d/md_character.html>; Box2D 3.1's
release post: <https://box2d.org/posts/2025/04/box2d-3.1>.

**Decision:**
- **`kiln-physics` gives a capsule mover: exact sweep, stop a skin
  (1 cm) short, slide, up to 4 iterations, then a recovery step.**
  On top: a ground probe (grounded, the ground's normal), a slope limit
  (a cosine compared with the normal's height, so no `acos`), stepping
  up stairs (up, across, down: two more sweeps), snapping down to the
  ground when walking off a small step, and a list of what was hit
  (for the game to react).
- The mover reads the static level (D117) and, optionally, a grid of
  moving things the character can't walk through (D116): monsters
  block the player.
- It runs on the fixed tick only. It is a function of (level, position,
  move): no state is kept, so replays and snapshots need nothing new.

---

## D120. No rigid-body dynamics now: crowds push apart on the job pool; rapier is the option if a game needs stacking

*2026-12-09, Phase 13 research.*

**Question:** is full rigid-body dynamics (stacking, friction,
rotation, joints; what rapier, Box2D and Jolt solve) in scope now?

**What the games need:** the shoot-'em-up: none (hits, not bounces).
The tower defense: none (mobs follow a flow field, Phase 13b). The
action RPG: monsters that don't overlap and that the player can't walk
through, knock-back (a scripted push), maybe debris and ragdolls much
later.

**Evidence** (module `crowd`: bodies of radius 0.3–0.6 m walk at 3 m/s
to one point and pile up; each tick every body sums a soft push away
from each body it overlaps (40% of the overlap a tick), read from the
3×3 cells around it, then all move. µs per tick, ticks 60–180):

| Bodies | kiln, 1 thread | kiln, job pool (8) | rapier 0.36 full step (1 thread; balls on a plane, rotation locked) |
|---|---|---|---|
| 1,000 | 99 | 95 | 981 |
| 10,000 | 644 | **238** | 9,126 |
| 100,000 | 5,819 | **1,524** | |

- **Each body sums its own pushes** (a gather, not a scatter over
  pairs), so no two chunks write the same body and the sum's order is
  the grid's order: the hash after 180 ticks is the same on 1 and 8
  threads.
- A full solver costs 10–38× more for the same crowd and gives what the
  games don't use (stacking, friction, rotation).
- rapier as a dependency: 61 crates, a 13 s clean `dev` build and 17 s
  `release`, plus its own maths types (glam) at the boundary. Its `enhanced-determinism` feature
  (libm for transcendentals, canonical signed zeros) makes it
  cross-platform deterministic, and since 0.35 bit-identical on any
  thread-pool size.

**Decision:**
- **Phase 13 builds no rigid-body solver.** It builds crowd separation
  (`separate`: soft pushes from the grid, on the job pool, any thread
  count giving the same bits), knock-back as a game-applied move
  through the mover (D119), and contact lists the game reacts to.
- If a later game needs stacking, joints or ragdolls, the first option
  measured is rapier with `enhanced-determinism`, kept behind
  `kiln-physics` so games never see its types (D28).

---

## D121. Physics determinism: plain arithmetic, fixed orders, checked across OS, CPU target and thread count

*2026-12-09, Phase 13 research.*

**Evidence:**
- Box2D v3 needs three things for cross-platform determinism: no fast
  maths, its own `sin`/`cos`/`atan2`, and `-ffp-contract=off` so the C
  compiler doesn't fuse `a * b + c` into FMA; `sqrt` is exact
  everywhere. Jolt has a `JPH_CROSS_PLATFORM_DETERMINISTIC` build
  option (~8% slower) that turns FMA off. **Rust never fuses on its own**
  (only an explicit `mul_add`, which clippy bans, D30), and kiln already
  has deterministic `sin`/`cos` (D6, D91).
- The scratch program's hashes (crowd separation after 180 ticks; every
  character mover's final positions) were **identical on Linux and
  Windows, under `native` (AVX-512) and `x86-64-v3`, and on 1 and 8
  threads**. rapier's controller (default features) also matched across
  OS in this test.
- Order is the other half: Box2D v3 keeps contacts in creation order by
  merging per-thread bit sets. Here, pairs come out in grid order, and
  parallel work is joined in chunk order (D69).

**Sources:** <https://box2d.org/posts/2024/08/determinism/>; Jolt's
build options: <https://jrouwe.github.io/JoltPhysics/md__build_2_r_e_a_d_m_e.html>.

**Decision:**
- `kiln-physics` uses `+ − × ÷` and `sqrt` only (slope limits compare
  cosines; nothing calls `acos` or `atan2`), and every result list is
  in an order fixed by the inputs: grid order, then band order.
- **Tests:** a golden hash of a scripted run (crowd + movers on a
  generated level) checked in, run on Linux and Windows in CI and on
  1–8 threads; the sandbox's replay covers the rest (Phase 8).

---

## D122. Phase 13 as built: `kiln-physics`, baked levels, the sandbox's walk, and where the build left the research

*2026-12-09, Phase 13 build.* What was built (ROADMAP's Phase 13), and
each place the build departed from D116–D121, with the reason.

**How a game uses it:**

```rust
use kiln::physics::{Body, Grid, Level, Mover, Obstacles};
// Once: room for every body (no allocation per tick), the level.
let mut grid = Grid::with_capacity(1.2, MONSTERS + 1, MONSTERS * 4);
let level = Level::build(&triangles);              // a generated map (5–15 ms)
let course = assets.load_level(name!("levels/x.gltf#level")); // or baked (D117)
// Each tick: the stores' positions in, answers out.
grid.build_with(n + 1, |i| if i < n {
    Body::sphere(monsters[i].pos, 0.35)            // or Body::upright(center, half_height, r)
} else {
    Body::upright(player.pos, 0.55, 0.35)
});
grid.separate(Some(ctx.jobs), 0.5, &mut pushes);    // crowds part (D120)
grid.pairs_on(ctx.jobs, &mut pairs);                 // or touching, in_reach, in_box, along
let out = mover.move_by(Obstacles::with_bodies(&level, &grid, n as u32),
                        player.pos, motion, player.grounded, &mut hits);
level.ray(eye, dir, 60.0);                           // picking, line of sight
kiln::physics::draw::capsule(&mover.capsule(out.position), colors::CHARACTER);
```

**Built** (crate docs give the details):
- **`kiln-physics`** (new): `shapes` (sphere, capsule, oriented box,
  triangle; closest points, overlaps, rays, exact sweeps of spheres and
  capsules against triangles, spheres and capsules), `Grid` (dense or
  sorted layout picked per build; pairs on one thread or 64 bands on
  the pool; `touching`, `in_reach`, `in_box`, `along`, `first_along`,
  `sweep_capsule`, `sweep_sphere`; `separate`), `Level` (binned-SAH
  BVH; `ray`, `ray_any`, `query`, `sweep_capsule`, `sweep_sphere`,
  `contacts`, `deepest`, overlaps; `from_records` / `to_records`),
  `Mover` (sweep and slide, steps, slopes, snapping, recovery, ground
  probe, a hits list; blocked by the level and by a grid's bodies),
  `draw` (every shape, a grid's bodies near a point, a level's
  triangles in a box, sweeps, hits).
- **`kiln-format::level`** (`AssetKind::Level`, sections 15 and 16:
  32-byte nodes, 36-byte triangles; `check` validates a tree before
  anything walks it) and **`kiln-bake`**: glTF nodes with a
  `collision` custom property (`true`; `"only"`, not drawn; `false`
  unmarks a branch) or a scene with `"collision": "all"` bake into
  `file.gltf#level`, triangles in world space. A mesh only
  collision-only nodes use gets no mesh file.
- **`kiln-assets`**: `load_level`, `level`, `level_version`; the loader
  thread checks the records and builds the `Level`, so the main thread
  only swaps it in. Hot reload as for every asset; a game applies a new
  version at a reset (D106).
- **`kiln-debug`**: `capsule` and `circle`. **`kiln`**: `kiln::physics`;
  the `debug-draw` feature turns on `kiln-physics/debug-draw`.
- **Tests:** unit tests per module; property tests (`tests/
  properties.rs`) against fine sampling and brute force: sweeps against
  4,000-step sampling, closest points, box overlaps, every grid query
  in both layouts against brute force and `pairs_on` on 1, 2, 4 and 8
  threads, the level's sweeps and contacts against every triangle, and
  movers at 6, 40 and 150 m/s that never tunnel or end deep; a golden
  hash (`tests/golden.rs`: 3,000 monsters parting and 24 characters
  walking a generated level among them, hashed every tick) checked in,
  equal on Linux and Windows, `native` and `x86-64-v3`, 1–8 threads; a
  zero-allocation program for both grid layouts, pairs, every query,
  `separate`, level queries and the mover.
- **The sandbox:** a course (`games/sandbox/src/course.rs`): stairs,
  ramps of 20°, 40° and 55°, ledges of 15, 30 and 45 cm, a zig-zag of
  5 cm walls, a tunnel with a 2 m roof, pillars turned 45°, walls
  round the clearing. **V** walks it: a capsule character, a
  third-person camera behind it (pulled in by a sphere sweep where the
  level is in the way), **Space** jumps, **Shift** runs. Each tick the
  100,000 monsters and the character go into one grid; `separate`
  parts the monsters (and moves them out of the character's way); the
  character's mover is blocked by the course and by the monsters. Its
  debug shapes: the capsule, its hits, the bodies within 6 m, the
  level's triangles near it. The character is hashed, snapshotted and
  saved (fields 10–13).

**Where the build departed from the research:**

1. **Bodies are upright capsules** (`Body { center, radius,
   half_height }`; 0 is a sphere), not circles: two bodies touch when
   the distance over the ground and the vertical gap between their
   segments say so, so things on different floors, or a flyer over a
   crowd, don't pair. A grid entry is 24 bytes. It costs: the build is
   6.2 ns a body (research 4.9) and pairs 5–18% more (D123).
2. **A grounded move is one up, across, down** (PhysX's controller),
   **and ground much lower is a ledge, not a slope.** The down cast
   reaches the rise, the snap and the drop a 50° slope makes over the
   move (up to 3.6 m at 150 m/s). The property test found a fast move
   off a box landing at its foot in one tick. Now ground further below
   than the snap plus the drop of the slope it lands on is left to fall
   to. Cutting fast grounded moves into pieces a radius long was tried
   and dropped: 40 m/s moves 5.3 → 8.8 µs, and 3 of 540,000 moves went
   through 5 cm walls.
3. **What counts as tunnelling:** the research counted a move whose
   centres' straight line crosses a surface. That counts a step off a
   ledge (up, across, down) as a tunnel. The tests and the benchmark
   count a move only when the straight line *and* the step's path
   (up past the higher end, across, down) cross a surface, which any
   real pass through a wall or floor does.
4. **Bodies are never ground** (a crowd isn't a floor; the character
   slides off a monster), and when the level and a body are hit at the
   same `t` the level wins.
5. **`first_along` counts starting inside a body as a hit at 0** (a
   point-blank shot): found by the property test.
6. **Layers:** `kiln-physics` sits at layer 3, above `kiln-debug` (its
   optional drawing), and `kiln-assets` moves to layer 4, because it
   holds levels (ARCHITECTURE).
7. **The sandbox's crowd now wanders ±200 m** (was ±60): 100,000
   monsters on 14,400 m² was 6.9 a square metre, too packed for
   `separate` ever to part them or for the character to pass. At ±200
   it is 0.63 a square metre. Monsters collide as 0.35 m balls, the
   size they are drawn; they walk flat ground and pass through the
   course's boxes (colliding 100,000 of them with the level isn't
   the point of the demo).
8. **The course is built, and baked identically:** `course.rs` makes
   the boxes; `assets/levels/course.gltf` holds the same triangles in
   the same order as one collision-only mesh (positions as written,
   `−0` made `+0`), so `kiln-bake`'s level equals `Level::build`'s
   (`kiln-bake`'s end-to-end test compares them). With `KILN_ASSETS`,
   the sandbox walks on the baked one; replays match either way. A test
   checks the file still matches the code; an ignored test rewrites it.

**Tests that needed a fixed seed:** the sandbox's course tests and
`zero_alloc` now set `config.seed`: without one the crowd differs every
run, and so does what the walking character bumps into.

**Checked by hand** (Windows, 2026-12-09): the user played the sandbox,
walking the course among the crowd, and reported everything felt good.
That closes the open hand checks of Phases 7–13 too.

---

## D123. Phase 13 measurements

*2026-12-09, Phase 13 build.* WSL2 on the 8-core machine, idle first
(30 s over 92%); `cargo bench -p kiln-physics`, best of 30 runs per
case unless said; `x86-64-v3` decides (D80).

**The grid** (cell 1.2 m; packed: 1.5 m² a body; spread: 40 packs over
2 km; build + every pair, µs a tick):

| | `x86-64-v3` | `native` | D116's research |
|---|---|---|---|
| packed 1,000 | 12.3 | 12.7 | 21 |
| packed 10,000 | 262 (164 on 8 threads) | 257 (171) | 248 (151) |
| packed 100,000 | 2,961 (1,151) | 3,006 (1,171) | 2,615 (975) |
| spread 10,000 (sorted layout) | 318 (175) | 313 (183) | 262 (174) |
| spread 100,000 | 3,612 (1,284) | 3,566 (1,303) | 3,189 (1,209) |
| build alone, 100,000 packed | 617 | 632 | 490 |
| 200 towers' reach (9 m) in 10,000 | 40 | 42 | 35–66 |
| shmup: 10,000 bullets gridded, 1,000 enemies ask | 133 | 158 ¹ | 77 |

¹ A scratch program timing only this case (`native`, best of 50): 100
µs, half of it gridding the bullets (55 µs). It also checked the cell
size: 0.5 m is fastest (0.25 m: 142 µs; 1 m: 176; 2 m: 279). The
bigger entries cost this (point 1 of D122).

**The level** (generated: hilly floor, boxes, thin walls, stairs, two
ramps; ns a query, 10,000 each, the level loaded from records):

| | `x86-64-v3` | `native` | D117's research |
|---|---|---|---|
| build 10,140 / 36,516 / 138,420 triangles | 3.4 / 12.8 / 53 ms | 3.2 / 12.0 / 49 ms | 50 ms (138,420) |
| load from records (9.5 MB, checked) | 0.72 ms | 0.69 ms | |
| ray: picking, down from 30 m | 376 | 395 | 358 |
| ray: line of sight, 60 m | 529 | 563 | 517 |
| ray: a bullet's 5 m | 268 | 288 | 261 |
| `ray_any`, line of sight | 377 | 397 | |
| box query, a character's move | 416 | 420 | 429 |
| capsule sweep, 0.5 m | 961 | 933 | |

**The mover** (300 characters × 600 ticks on the 128 m level, turned
back at its edge; µs a move, mean / p50 / p99):

| Speed | `x86-64-v3` | `native` | D119's research | Tunnelled | Deeper than 2 cm |
|---|---|---|---|---|---|
| 6 m/s | 3.24 / 2.78 / 8.93 | 3.12 / 2.61 / 8.78 | 3.1 / 2.7 / 9.1 | 0 | 0 |
| 40 m/s | 5.46 / 4.90 / 14.2 | 5.18 / 4.58 / 13.9 | 4.5 / 4.5 / 13.8 | 0 | 0 |
| 150 m/s | 7.58 / 6.97 / 19.1 | 7.10 / 6.47 / 18.5 | 6.1 / 6.2 / 23 | 0 | 0 (research: 33) |

The build's moves step (up, across, down) where the research's only
slid, and none ends deep at 150 m/s (the recovery step and the ledge
rule).

**Crowd separation** (walk to a point and push apart; build + separate
+ apply, mean of ticks 60–180, µs a tick; the same bits on every thread
count):

| Bodies | 1 thread | 2 | 4 | 8 | D120's research (1 / 8) |
|---|---|---|---|---|---|
| 10,000 | 743 | 440 | 338 | 275 | 644 / 238 |
| 100,000 | 6,756 | 3,865 | 2,467 | 1,882 | 5,819 / 1,524 |

(`x86-64-v3`; `native` within 4%.) The grid build (0.62 ms at 100,000)
is one thread: a parallel counting sort is the next step if a game
separates crowds this big.

**The sandbox** (`cargo test -p sandbox --release --test world --
--ignored --nocapture`, a one-tick frame with no GPU, p50, 2,700 ticks
in): **2.32 ms, against 0.89 ms before Phase 13** (a HEAD worktree, same
day). The 1.4 ms is the grid of 100,000 monsters plus the character
(0.6 ms build) and `separate` on the pool: D120's cost for a crowd that
size. `hash_state` 91 µs, snapshot save / load 100 / 100 µs. In the
window (Windows, RTX, `--release`, vsync; the display ran at 59 Hz on
this run, not 144): the recorded flight with its walk replayed, every
one of 1,247 ticks matched; CPU 2.81 ms p50 (a tick every frame), GPU
0.57 ms p50, **0 kiln allocations a frame**.

**Checks:** `cargo test --workspace --all-features` (Linux, GPU tests on
llvmpipe) and `cargo wtest --workspace --all-features` (Windows, the
RTX) pass; `zero_alloc` 0 kiln allocations on both, now while walking;
clippy clean with and without features, and for `kiln-physics` alone.
`flight.replay` was re-recorded on Windows (the crowd and the script
changed: it now walks the course) and replays bit-identically on Linux
and Windows, on 1, 2, 4 and 8 threads. The golden hash matched on Linux
(debug, release `x86-64-v3`) and Windows.

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.45 s | 0.45 s | 0.47 s | 0.46 s | 2 s |
| Engine (`crates/physics/src/grid.rs`) | 0.55 s | 0.56 s | 0.58 s | 0.59 s | 5 s |
| Engine (`crates/physics/src/mover.rs`) | 0.57 s | 0.56 s | 0.59 s | 0.58 s | 5 s |
| Engine (`crates/assets/src/lib.rs`) | 0.51 s | 0.51 s | 0.53 s | 0.52 s | 5 s |
| Engine (`crates/format/src/file.rs`) | 0.82 s | 0.79 s | 0.81 s | 0.82 s | 5 s |

---

## D124. The audio device: cpal 0.18, WASAPI shared mode, mixing in its callback

*2026-12-10, Phase 14 research.*

**Question:** what plays kiln's sound on Windows (and later Linux and
macOS)? How often does the device ask for samples, how late is the
sound, and does anything allocate on the audio thread? The candidates:
`cpal` (the standard Rust device crate; `rodio` and `kira` sit on it),
`tinyaudio` 2.0, or WASAPI driven ourselves through the `wasapi` crate
for Windows' low-latency mode (`IAudioClient3`).

**Evidence** (scratch program `audio`, module `device`: a native
Windows `.exe`, release, the default output device, whose mix format is
**44,100 Hz stereo `f32`**. Each run plays 3 s of silence; the callback
writes zeros and logs its time, frame count and cpal's latency estimate
(`playback − callback` timestamp) into preallocated atomics, and a
counting allocator counts allocations on the callback's thread):

| Stream | Frames a callback | Callback gap p50 / p99 / max (ms) | Latency, cpal's estimate (ms) | Allocations on the audio thread |
|---|---|---|---|---|
| `BufferSize::Default` | 441 | 10.00 / 10.14 / 10.20 | 31.9 | **0** |
| `Fixed(64)` | 441 | 10.00 / 10.12 / 10.22 | 32.0 | 0 |
| `Fixed(128 / 256 / 480)` | 441 | 10.00 / 10.13 / ≤10.35 | 31.9 | 0 |
| `Fixed(1024)` | 441 | 10.00 / 10.12 / 10.24 | 33.2 | 0 |
| **48 kHz stream** on the 44.1 kHz device (Windows converts) | 480 | 10.00 / 10.12–10.23 / 10.29–11.25 | **33.3** | 0 |
| `IAudioClient3` at its minimum period (`wasapi` 0.28) | 309 (7 ms) | 7.00 / 7.22 / 8.00 | 8.4 ms queued at each wake (678-frame buffer) | not measured |

- **Windows fixes the period at 10 ms in shared mode.** cpal 0.18.2
  opens WASAPI shared and event-driven; the requested buffer size only
  changes the ring buffer behind the period (cpal's own comment says
  so, and the table agrees). A stream starts in 4–14 ms and its first
  callback comes 5–34 ms after that.
- **The low-latency mode saves 3 ms here:** this device's engine offers
  periods of 309–441 frames (7–10 ms), not the 2.7 ms Microsoft's
  low-latency page describes for drivers that support it. Driving
  WASAPI ourselves would also mean our own device-change handling, so
  it isn't worth it now. If a game ever needs it, the `wasapi` crate
  wraps it safely.
- **cpal's audio thread allocated nothing** in any run. It runs at
  `THREAD_PRIORITY_TIME_CRITICAL`, and a stream on the default device
  follows the default device when it changes (`DefaultDeviceMonitor`:
  headphones plugged in, a monitor's speakers chosen).
- **A 48 kHz stream on a 44.1 kHz device costs +1.4 ms** of latency.
  cpal passes `AUTOCONVERTPCM | SRC_DEFAULT_QUALITY`, so Windows'
  audio engine converts the rate in its own process. Microsoft's docs
  describe that pair as the higher-quality converter. So kiln can mix
  at one rate everywhere (D127).
- **Linux:** cpal always links ALSA (`alsa-sys`, found with
  `pkg-config`). This WSL machine has the runtime library but not
  `libasound2-dev` or `pkg-config`, so cpal doesn't build here yet, and
  CI needs `apt-get install libasound2-dev`. WSL has no ALSA→PulseAudio
  plugin either, so even once it builds, WSL finds no device. cpal's
  optional pure-Rust `pulseaudio` host could reach WSLg's PulseServer;
  it isn't needed, since the game runs on Windows (D23).

**Sources:** cpal 0.18.2's WASAPI backend (`src/host/wasapi/device.rs`,
`stream.rs`): <https://docs.rs/crate/cpal/0.18.2>. Microsoft,
stream flags: <https://learn.microsoft.com/en-us/windows/win32/coreaudio/audclnt-streamflags-xxx-constants>;
low-latency audio and `IAudioClient3`:
<https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/low-latency-audio>.

**Decision:**
- **`kiln-audio` owns cpal**, the way `kiln-render` owns wgpu (D27): no
  cpal type in any public signature, so games compile without it
  (D28).
- **Mix inside cpal's callback.** There is no mixer thread of our own:
  the callback already runs at time-critical priority, and the mix costs
  0.2–2% of its period (D127). Open the default device at **48 kHz
  stereo `f32`** and let the OS convert the rate. If a backend refuses
  48 kHz, open at its own rate and convert the mix ourselves (D127).
- **No device is not an error.** If no device opens (CI, WSL, a PC
  without sound), the game runs silently and retries once a second,
  like a lost GPU (D46). cpal's error callback (device gone) triggers
  the same retry. Tests drive the mixer directly with no device, the
  way `Frame::headless` drives the frame (D44).
- Linux builds need `libasound2-dev` and `pkg-config`: CI installs them,
  and this machine needs them installed once (the build asks the user).

---

## D125. Game → audio: commands through a lock-free ring, nothing shared

*2026-12-10, Phase 14 research.*

**Question:** how does the game tell the audio thread what to play,
given that the callback may never lock or allocate? Which queue?

**Evidence** (module `queue`, Linux, release, `native`; a command is a
40-byte `Copy` struct; capacity 1,024; 4 million commands per row):

| Queue | Same thread, bursts of 64 (ns a command, push + pop) | Two threads flat out (ns a command) |
|---|---|---|
| **`rtrb` 0.4.1** | 1.78 (1.45 by chunks) | 7.72 |
| `ringbuf` 0.6.0 | 2.83 (1.11 by slices) | 6.51 |
| `crossbeam-queue` `ArrayQueue` (many producers) | 9.29 | 26.0 |
| std `sync_channel` | 10.79 | |

- **Every single-producer ring is fast enough:** a frame's 64 commands
  cost 0.75 µs at worst on the game thread (`rtrb`, consumer draining
  every 2 ms; 3.8 ns a push on average). The difference between `rtrb`
  and `ringbuf` is noise at this load, as `rtrb`'s author says of such
  benchmarks.
- A multi-producer queue costs 4–5× more and isn't needed: only the
  main thread sends (the runtime collects a tick's commands, D128).

**Sources:** `rtrb`: <https://docs.rs/crate/rtrb/latest> and its
benchmark discussion <https://github.com/mgeier/rtrb/issues/39>.

**Decision:**
- **Two `rtrb` rings:** commands from the game to the audio thread
  (play, stop, set volume or position, listener, music), and reports
  back (voices finished, the callback's timing for the trace and
  overlay, late commands). Both have fixed capacity. A full command ring
  drops the command and counts it; the game never blocks.
- **Commands are plain `Copy` data.** Sound sample data is immutable and
  reaches the audio thread once, through a "sound loaded" command that
  fills a slot of a fixed-size table. **The audio thread never frees
  memory:** an unloaded sound's data goes back through the report ring
  and is dropped on the main thread.
- `kiln-audio` needs no `unsafe`: `rtrb` holds it.

---

## D126. Sounds are baked to 48 kHz: PCM for effects, QOA for music and long sounds

*2026-12-10, Phase 14 research.*

**Question:** what does the baker write, and what does the game decode
while playing? Options: plain PCM, IMA ADPCM, QOA ("Quite OK Audio": a
fixed 3.2 bits a sample, simple integer decoding), Vorbis (decoded by
`lewton` or `symphonia`), FLAC (lossless).

**Evidence** (module `codec`, Linux, release, one thread; the
`x86-64-v3` build in brackets where it differs. Two test materials,
kept only in memory: Windows' own alarm, ring and system sounds (145 s,
mostly 22,050 Hz, made stereo) and 60 s of synthesized music at
48 kHz stereo. "Frame" = one stereo sample pair):

| Format | Size (vs 16-bit PCM) | SNR, sounds / music | Decode (ns a frame), sounds / music | Allocates while decoding |
|---|---|---|---|---|
| 16-bit PCM | 100% | exact | ~0.1 (a copy) | no |
| IMA ADPCM (own, 4 bits) | 25% | 31.1 / 36.7 dB | 4.2 / 4.2 | no |
| **QOA (own codec)** | **20.2%** | **33.6 / 37.7 dB** | 8.0 / 8.3 [5.4 / 5.3] | **no** |
| … channels decoded in pairs | 20.2% | same bits | **4.0 / 4.0** [5.8 / 5.9] | no |
| QOA (`qoaudio` 0.7 crate) | 20.2% | same bits | 17.6 / 18.4 | yes |
| Vorbis q0.2 (`lewton` 0.10) | 5.2% / 4.6% | lossy | 21.2 / 20.9 | yes |
| Vorbis q0.2 (`symphonia` 0.6) | 5.2% / 4.6% | lossy | 7.4 / 6.4 | **58–80 times a second of audio** |
| Vorbis q0.5 (`symphonia` 0.6) | 8.8% / 4.3% | lossy | 8.5 / 6.3 | yes |
| FLAC (`flacenc` 0.5 → `claxon` 0.4) | 29.5% / 26.4% | exact | 19.1 / 19.7 | yes |

- **Our QOA codec is written from the specification and matches it
  bit for bit:** the `qoaudio` crate decodes our files to the same
  samples (6,400,336 of 6,400,336, and 5,760,000 of 5,760,000), and our
  decoder is 2.2–4.4× faster than that crate.
- **QOA decoding is one dependency chain per channel** (each sample's
  prediction needs the one before). Decoding two channels together
  halves its time under `native`, but under `x86-64-v3` the compiler
  makes the plain loop faster (5.4 ns) and the pair loop slower
  (5.8 ns). Either way it is 2–3 ns a sample.
- **symphonia's Vorbis is 3× faster than lewton's** and as fast as QOA,
  but it allocates for each packet, so it can't run in the callback. It
  would need a decoding thread and a stream buffer per music track. Its
  files are 2–4× smaller than QOA's.
- In the mixer, a QOA voice costs 5–7 ns a frame against 0.6 for PCM
  (D127). That is fine for a few music and ambience voices, and a
  waste for dozens of short effects, whose PCM is small anyway (one
  second of mono 48 kHz is 94 KB).
- Size, for scale: a 3-minute stereo music track at 48 kHz is 34.6 MB as
  PCM and **7.0 MB as QOA**, so it can live in memory with no streaming.

**Sources:** QOA specification and the author's benchmarks:
<https://qoaformat.org/>, <https://phoboslab.org/log/2023/04/qoa-specification>.
Godot's proposal for QOA as its fast-decoding import format (Vorbis "not
viable for lots of sound effects playing at the same time"):
<https://github.com/godotengine/godot-proposals/issues/9133>.

**Decision:**
- **The baker decodes every source** (WAV, FLAC, Vorbis, MP3, with
  `symphonia` in the baker only, D32), **converts it to 48 kHz** with a
  windowed-sinc filter (bake time is free, so it uses a long one), and
  writes a new baked kind, *sound*: header, then **16-bit PCM or QOA**,
  mono or stereo.
- **The default: PCM for sounds up to 10 s, QOA for longer ones**
  (music, ambience loops). A per-file setting overrides it either way.
  QOA's 5,120-sample frames each start with their predictor state, so
  a loop or seek jumps straight to a frame.
- **No streaming from disk and no runtime Vorbis.** Everything a game
  plays is in memory, decoded in the callback with no allocation. If
  memory ever matters (dozens of music tracks), Vorbis via symphonia on
  a decoding thread is the measured option.
- The QOA codec (~150 lines of integer code) lives in kiln: the encoder
  in the baker, the decoder in `kiln-audio`.

---

## D127. The mixer: 48 kHz stereo `f32`, interpolation only for pitched voices

*2026-12-10, Phase 14 research.*

**Question:** how much does mixing cost per voice, which interpolation
should a voice whose speed isn't 1 use, and how is the mix converted when
the device runs at another rate?

**Evidence** (module `mix`, Linux, release; 2,000 blocks, best of 5. Each
voice adds its source into a stereo `f32` block with a gain that ramps
from the last block's value to this block's (no zipper noise), and its
position is a 32.32 fixed-point frame count. ns a voice-frame, `native`
/ `x86-64-v3`):

| Voice | ns a voice-frame | 64 voices × 480 frames | 256 voices × 480 |
|---|---|---|---|
| **16-bit mono, speed 1** | **0.59 / 0.60** | **18 µs (0.18% of the 10 ms period)** | 75 µs (0.75%) |
| 16-bit mono, linear interpolation | 0.84 / 0.89 | 26 µs | 106 µs |
| **16-bit mono, cubic Hermite** | **2.05 / 2.11** | 62 µs (0.62%) | 246 µs (2.5%) |
| QOA mono, speed 1 (decode + mix) | 5.45 / 6.55 | 160–201 µs (1.6–2.0%) | 650 µs (6.5%) |
| QOA mono, linear | 3.79 / 7.36 | 115–226 µs | 460 µs |
| `f32` stereo, speed 1 | 0.45 / 0.45 | 14 µs | 56 µs |
| `kira` 0.12, speed 1 (mock backend, 128-frame blocks) | 6.25 / 6.05 | 1.9% | |
| `kira` 0.12, speeds differ | 6.74 / 6.28 | 2.1% | |

Converting 48 kHz → 44.1 kHz (one channel; SNR against the exact sine
at the new rate; the sincs are Blackman-windowed, cutoff 0.9 × 22.05 kHz,
a 512-phase table):

| Tone | Linear | Cubic Hermite | Sinc, 16 taps (9 ns a sample) | Sinc, 32 taps (15 ns a sample) |
|---|---|---|---|---|
| 440 Hz | 70.4 dB | 113.1 dB | 96.9 dB | 106.1 dB |
| 2 kHz | 44.1 dB | 73.2 dB | 83.1 dB | 93.4 dB |
| 6 kHz | 25.1 dB | 42.1 dB | 96.7 dB | 101.2 dB |
| 12 kHz | 13.4 dB | 21.1 dB | 66.7 dB | 82.5 dB |
| 18 kHz | 7.0 dB | 9.7 dB | 11.8 dB | 20.8 dB |

- **Mixing is cheap:** 64 voices are 0.2% of one core and 256 are
  under 1%. The voice count is limited by what sounds clear, not by the
  CPU.
- **Per-voice interpolation is poor above a few kHz:** linear is only
  25 dB at 6 kHz, cubic 42 dB. So kiln doesn't use it to change rates.
  Sounds are baked at the mix rate (D126), and a voice playing at speed
  1 copies its samples exactly. Only a deliberately pitched voice
  (random pitch on repeated shots, slowed effects) interpolates. It
  uses cubic Hermite: 2.4× linear's cost, 17–29 dB better below 6 kHz,
  where most effect content is.
- **kira** (`kira` 0.12, the main Rust game-audio library) costs
  6.0–6.7 ns a voice-frame here: 10× our plain path and 3× our pitched
  one. It interpolates every voice and runs its per-sample parameters
  for each one. Its clocks are the scheduling model D128 adopts.
- **Converting the finished mix once** (stereo, 32-tap sinc) would cost
  ~13 µs a block, whatever the voice count, at 82 dB or better up to
  12 kHz. On Windows the OS does it instead (D124).

**Decision:**
- **One mix rate: 48 kHz, stereo `f32`.** Voices at speed 1 copy, and
  pitched voices use cubic Hermite. Gains ramp across each block, and
  a stopped or stolen voice fades out over ~5 ms (240 samples), so
  starts, stops and volume changes never click.
- **If the device isn't at 48 kHz and the OS won't convert, the mix is
  converted once** with the 32-tap sinc. Kiln never converts per voice.
- **Buses:** effects, music, UI and the game's own, each with a volume,
  summed into a master with a **peak limiter**, so that many sounds at
  once get quieter instead of clipping harshly.
- **Voices:** a fixed pool (default 128 mixed voices). Each sound has an
  instance limit (the oldest instance is stolen) and a priority. When
  the pool is full, the quietest, lowest-priority voice becomes
  *virtual*: it keeps its time without being mixed, and comes back if a
  voice frees up (FMOD's model). **The same sound started several times
  in one tick plays once**, louder (capped).
- Audio is output, not simulation: nothing here is hashed or replayed
  bit for bit. D30's float rules still apply (pan uses `kiln_math`'s
  `sin_cos`).

**Sources:** FMOD's virtual voices and channel limits:
<https://fmod.com/docs/2.03/api/managing-resources-in-the-core-api.html>.
kira 0.12: <https://docs.rs/kira/>.

---

## D128. When a sound starts: at its tick's time plus a delay that adapts

*2026-12-10, Phase 14 research.*

**Question:** sounds are started by ticks (60 a second, run in bursts
at the start of frames, D45), and the device takes a block every 10 ms.
If a sound simply starts in the next block, how uneven is its timing,
and what does fixing it cost in latency?

**Evidence** (module `sched`: a simulation driven by D124's measured
callback timing, a 10 ms period with 0.05 ms jitter. Tick *k*'s nominal
time is *k* × 16.67 ms; it runs at the start of the first frame after
that time and pushes its sound 0.3 ms later. The table shows a sound
fired every tick: its delay after the tick's own time, and how much
that delay varies. "Spread" = p99 − p1, in ms; 2 minutes per row):

| Frames | Next block: delay, spread | **Adaptive delay:** delay, spread, late | Fixed +20 ms: spread, late | Fixed +30 ms: spread, late |
|---|---|---|---|---|
| 144 Hz | 8.8, **13.4** | **16.8, 0.36, 0.1%** | 0, 0% | 0, 0% |
| 60 Hz | 16.5, **23.4** | 25.0, 4.2, 0.1% | 6.4, 29.5% | 0, 0% |
| Uncapped (2.5 ms) | 6.4, 6.9 | 12.8, 3.3, 0.3% | 0, 0% | 0, 0% |
| Swinging 4–40 ms | 15.9, **36.9** | 45.4, 7.4, 0.3% | 19.8, 26.0% | 9.8, 7.8% |

- **Starting in the next block makes rhythms uneven:** a weapon firing
  every few ticks lands up to 13 ms off at 144 Hz, 23 ms at 60 Hz and
  37 ms when frames swing. A steady pattern shifted by several ms at
  random is audible.
- **A fixed delay works only for the frame rate it was tuned for:**
  20 ms is perfect at 144 Hz and late 30% of the time at 60 Hz.
- **An adaptive delay** removes the jitter at any frame rate for a few
  ms more latency. The audio thread measures each command's lag (from
  its tick's time to the first block that could play it) and holds the
  peak: the delay jumps up at once and falls back 0.2 ms a second. A
  command that still misses its block plays at the start of the next.
- For scale: a tick's result reaches the screen about one tick later,
  through interpolation (D45), plus the display's own latency. Sound at
  +17 ms (plus the device's ~32 ms) stays within the range where it
  reads as in sync.

**Sources:** kira's clocks (sounds start at a clock time, not "now"):
<https://docs.rs/kira/>.

**Decision:**
- **Every command a tick sends carries that tick's time**, on the trace
  clock (`kiln_trace::now()`, the cycle counter, D9). At each callback
  the audio thread maps that clock onto its sample counter (the
  callback's start time and the samples played so far), so the mapping
  never drifts.
- **Sounds start at tick time + the adaptive delay**, at the exact sample
  inside the block. Commands sent from `render` (UI clicks, menus) play
  at once.
- The delay, and how many commands arrived late, are counters on the
  overlay (D129).

---

## D129. Positional sound, the trace's audio track, and replays

*2026-12-10, Phase 14 research.*

**Question:** the rest of the phase's outline: 3D panning and
attenuation, an audio track in the trace, and what pausing, replays and
rewinding mean for sound.

**Evidence:** no measurement decides these. Each voice's pan and
distance gain is a few dozen arithmetic operations once per block,
lost in D127's per-sample costs. The choices follow what engines do and
what kiln already has:
- kiln-trace's collector is behind a `Mutex` (D11), so the callback
  can't flush zones into it. But kiln-trace already takes externally
  timed zones for the GPU track (`gpu_zone(name, start, end)`, D41), and
  `kiln_trace::now()` is one `rdtsc` with no lock and no allocation.
- Panning and distance: OpenAL's "inverse distance clamped" model is the
  common default (gain = ref / (ref + rolloff × (d − ref)), d clamped to
  [ref, max]). Equal-power panning (left = cos θ, right = sin θ) keeps
  loudness steady across the stereo field.

**Sources:** OpenAL 1.1 specification, distance models:
<https://www.openal.org/documentation/openal-1.1-specification.pdf>.

**Decision:**
- **A listener and emitters.** A voice can carry a position, set when
  it is played and updated per tick. The game sets the listener (by
  default the camera passed to `ctx.set_camera`). Per block, the audio
  thread computes the distance gain (inverse distance clamped, with a
  minimum distance, maximum distance and rolloff per sound) and an
  equal-power pan from the direction in the listener's frame. Gains
  ramp across the block (D127), so a moving sound never clicks. **No
  HRTF and no Doppler now**: a top-down shooter pans by screen X and
  needs neither. Doppler is a pitch change that D127's cubic path
  already supports, when a game wants it.
- **The trace's audio track:** the callback reads `now()` at its start
  and end and sends that pair, with its voice count, through the report
  ring (D125). The main thread records them as zones on an "audio"
  track with a new `kiln_trace::audio_zone`, built like `gpu_zone`.
  Overlay counters: voices (mixed, virtual), callback time, the start
  delay, late commands, and dropped commands.
- **The callback allocates nothing:** a test drives the mixer through
  every command kind and counts allocations on its thread, with
  `kiln-alloc` (the device run measured 0, D124). Startup and device
  changes may allocate.
- **Replays, pause and rewind:** sounds come from ticks, so a replay
  plays the same sounds. F9 (pause) pauses the game's buses, and UI and
  music keep playing. A reset or seek (F7, `Runner::seek`) stops the
  game's voices, because their state isn't in a snapshot. Music keeps
  playing unless the game stops it. Audio state is never hashed.

---

## D130. Phase 14 as built: `kiln-audio`, sounds in the baker and the store, `ctx.audio`

*2026-12-10, Phase 14 build.*

**What was built** (D124–D129 as decided, with the changes below):
- **`kiln-audio`** (layer 2): `Audio`, the game's side (`ctx.audio`):
  `play(sound, Play) → Voice`, `stop`, `set_volume`/`set_pitch`/
  `set_position`, `set_listener` (else the camera), buses and master,
  `pause_ticks`, `stop_ticks`, `sync(&mut Sounds)`, `begin_frame`,
  `stats()`. `Sounds`, a store of samples (`SoundData`: 16-bit PCM or
  QOA, mono or stereo, 48 kHz) and `SoundSettings` per sound (volume,
  instance limit, priority, distances, rolloff). `Mixer`, run by the
  device's callback, or by hand (`Audio::headless`) in tests and tools.
  The device thread (cpal 0.18.2) opens 48 kHz stereo, or the device's
  own rate through a 32-tap sinc (512 phases, Blackman), and reopens or
  retries each second.
- **`kiln-format`** holds the sound file (`AssetKind::Sound`: an info
  section, then PCM or QOA's per-frame filter states and slices) and
  **the whole QOA codec**, encoder and decoder. That is one
  implementation, tested once, which the baker encodes with and
  `kiln-audio` decodes with. Its round trip and its tolerance of
  garbage slices are tested.
- **`kiln-bake`** bakes `.wav`, `.flac`, `.ogg` and `.mp3` (symphonia
  0.6.1, `mp3` feature): it folds more than 2 channels to stereo and
  converts to 48 kHz with a 128-tap Blackman-windowed sinc (1,024 phases,
  interpolated; cutoff at 95% of the lower Nyquist frequency). It writes
  PCM up to 10 s and QOA beyond. Sounds bake in parallel. Tested: tones
  at 100 Hz, 1 kHz and 8 kHz from 22.05, 32, 44.1 and 96 kHz sources
  come out over 80 dB clean, and 30 kHz in a 96 kHz file is over 70 dB
  down, with no alias at 18 kHz.
- **`kiln-assets`**: `load_sound(name) → Handle<Sound>`. The handle plays
  silently until the sound arrives; a reload swaps the samples (voices
  of the old ones stop); `sounds()` / `sounds_mut()`. A failed sound
  stays silent and is listed with the other problems.
- **`kiln-runtime`**: `Config::audio` (`KILN_AUDIO=0`: no device),
  `ctx.audio` in `UpdateCtx` and `RenderCtx`, `Runner::audio()`, and
  **`Game::sounds()`**: the runtime sends what changed in the game's
  store at each frame's start, before the ticks, so a sound loaded
  before tick 0 plays on tick 0. Each tick's commands carry its time:
  for tick *i* of *n* this frame, the frame's start minus
  (alpha + *n* − 1 − *i*) ticks. A step while paused (F10) and `render`
  play at once. F9 pauses the buses that follow the ticks. `play`,
  `seek` and F7 stop their voices, and a seek's catch-up ticks are
  muted. The listener follows the camera given to `set_camera`.
- **`kiln-trace`**: `audio_zone` and an "audio" track in the Perfetto
  export. **`kiln-alloc`**: `Scope::Audio`, the device thread (opening
  and reopening). The callback stays `Scope::Kiln` and must make 0.

**Changed from the research:**
1. **The start delay holds the largest lag of the last 4 seconds**
   (16 buckets of 250 ms) + 0.5 ms, not D128's "jump up, fall 0.2 ms a
   second". Lags over 60 ms (a stalled frame) don't count, and their
   commands start at once. The scratch simulation `sched` (D128's model
   of the callbacks, re-run with both rules, 2 minutes a row; "p99 jump"
   is the 99th percentile of the change in start delay between one
   tick's sound and the next, which is what makes a rhythm uneven) gave:

   | Frames | Fall 0.2 ms/s: delay p50, spread, late, p99 jump | **Max of 4 s:** delay p50, spread, late, p99 jump |
   |---|---|---|
   | 144 Hz, steady | 16.8, 0.28, 0.1%, 0.08 | **16.9, 0.12, 0.1%, 0.00** |
   | 60 Hz, steady | 25.7, 3.42, 0.1%, 0.02 | 23.6, 16.72, 0.1%, 0.01 |
   | Uncapped, steady | 13.2, 3.30, 0.2%, 0.00 | 13.5, 3.34, 0.2%, 0.01 |
   | Swinging 4–40 ms | 46.1, 7.06, 0.2%, 0.00 | 43.5, 13.30, 0.3%, 0.04 |
   | 144 Hz, a 250 ms frame every 20 s | **245.0**, 230, 0.1%, 0.00 | **16.9**, 230, 0.1%, 0.00 |
   | 60 Hz, the same | **254.4**, 232, 0.1%, 0.00 | **23.6**, 247, 0.1%, 0.01 |

   The two rules match while frames are steady. A rhythm's jumps are
   the same or smaller with the window, and its wider spread at 60 Hz
   is the delay drifting slowly, which a listener doesn't hear. **One
   long frame ruins D128's rule:** a quarter-second load hitch kept
   every sound ~¼ s late for the next 20 minutes of the decay. The
   window forgets it in 4 s, and the 60 ms cut (not in the simulation)
   stops it counting at all.
   The trace clock is mapped to samples by the *low envelope* of
   (callback time − samples played × ticks per sample), which may creep
   up at most 2 ms a second. A late callback can't move the mapping;
   clock drift still can.
2. **Sound-table changes travel in their own ring, in order** (load,
   settings, unload: `Change`), apart from voice commands: a sound's
   samples must land before a play of it, and its old samples must be
   cut before they come back to be freed. Without a device, the mixer
   waits in a parked slot and each frame drains its rings
   (`Mixer::idle`): loads land, voices end, handles come back.
3. **The same sound played twice in one tick plays once** (not placed,
   not looping, same bus, pitch and pan): the volumes add as powers, at
   most twice the louder, and both calls get one voice. A shotgun of 12
   pellets is then one voice, not 12 in the same sample.
4. **On Linux the device thread first checks for a sound card**
   (`/proc/asound/cards`, or an ALSA config that routes elsewhere):
   ALSA prints a screen of errors on every failed open, every second, in
   WSL and on CI. Silencing them needs `unsafe` FFI.

**Measured** (`cargo bench -p kiln-audio`; mix of one 10 ms block of
480 frames; best of 7; "ns" a voice-frame; 0 allocations in every
case):

| Voices of one kind | `native` 16 / 64 / 256 voices (µs a block) | **`x86-64-v3`** 16 / 64 / 256 (µs) | ns a voice-frame (v3) |
|---|---|---|---|
| PCM mono, speed 1 | 6.2 / 22.4 / 87.6 | 6.2 / 22.9 / 90.8 | 0.74 |
| PCM stereo, speed 1 | 4.9 / 17.3 / 66.8 | 4.9 / 17.4 / 67.7 | 0.55 |
| PCM mono, pitched (Hermite) | 16.7 / 64.8 / 258 | 17.0 / 65.6 / 263 | 2.14 |
| QOA mono, speed 1 | 51.4 / 206 / 821 | 28.1 / 111 / 445 | **3.62** |
| QOA mono, pitched | 64.3 / 251 / 1,007 | 40.3 / 157 / 636 | 5.18 |
| PCM mono, placed (distance + pan) | 6.3 / 23.0 / 89.4 | 6.4 / 23.3 / 91.5 | 0.74 |

- 512 voices, 128 mixed, 384 virtual: 54 µs a block (choosing included).
- A 44.1 kHz device: 64 voices + the sinc, 28 µs a block, of which the
  conversion takes 5.5 µs.
- QOA decoding alone: v3 2.66 ns a sample mono, 2.57 stereo; native
  5.90 / 4.07. **AVX-512 (`native`) slows the QOA loop ~2×**, as with
  D86's matrices. By D80's rule v3 decides: a QOA voice costs about 5×
  a PCM one, within D126's 5–7 ns a frame. Encoding 10 s of stereo
  (the baker's job) takes 40 ms.
- 64 plain voices take 0.23% of the 10 ms; the worst case above (256
  pitched QOA voices) 6.4% (v3).

**On the device** (`KILN_AUDIO_DEVICE=1 cargo wtest -p kiln-audio --test
device`: Windows, the default output, opened at 48 kHz stereo; master
volume 0, so silent. 16 looping stereo QOA voices pitched ±10% and a
click every tick; frames run the way the runtime runs them; 5 s per
row; all four rows ran one after another in one program):

| Frames | Callbacks | Mix (mean, worst µs) | Delay p50 (simulated, D128) | Late after the first second | Allocations: callback, frame, device thread |
|---|---|---|---|---|---|
| 144 Hz | 100/s | 79.5, 336 | 18.5 ms (16.8) | 1 | 0, 0, 0 |
| 60 Hz | 100/s | 100.5, 333 | 24.4 ms (25.0) | 0 | 0, 0, 0 |
| Uncapped | 100/s | 78.2, 252 | 24.4 ms (12.8): the 60 Hz row's, still in the 4 s window | 0 | 0, 0, 0 |
| Swinging 4–40 ms | 100/s | 88.1, 257 | 46.2 ms (45.4) | 1 | 0, 0, 0 |

- The delays match the simulation. Late commands come in the first
  second of a new pacing, while the window learns it.
- **0 allocations** on the callback's thread, the frame's and the
  device thread's, in every row. The zero-alloc tests agree:
  `kiln-audio`'s (a mixer thread taking every command kind, 3,000–3,900
  blocks, on Linux and Windows) and the sandbox's (200 frames with fire,
  jumps, pops and the towers' hums).
- **The loop:** `Runner::frame` costs ~40 ns more than in Phase 9
  (`cargo bench -p kiln-runtime`: 124 ns at 144 Hz, 157 at 60 Hz, 206
  at 30 Hz; it was 84.5 / 117 / 146). That is the audio bookkeeping:
  reports, the store sync, a flush per tick.

**The sandbox:** B fires (held, a shot every 6 ticks: ten a second, the
shmup's case for D128), M toggles the music (`assets/sounds/music.wav`:
12 s, generated by `tests/sounds.rs`, baked to QOA). Each tower hums,
placed where it stands (carry one with G). The walker's jumps chirp and
its landings thump, and monsters dying within 30 m pop (3 a tick at
most). None of it changes the simulation: `flight.replay` still
matches.

**Edit-to-run** (D28; touch and rebuild the sandbox, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/sandbox/src/lib.rs`) | 0.45 s | 0.45 s | 0.49 s | 0.46 s | 2 s |
| Engine (`crates/audio/src/mixer.rs`) | 0.57 s | 0.60 s | 0.60 s | 0.60 s | 5 s |
| Engine (`crates/audio/src/lib.rs`) | 0.57 s | 0.58 s | 0.61 s | 0.59 s | 5 s |
| Engine (`crates/format/src/sound.rs`) | 0.83 s | 0.84 s | 0.86 s | 0.84 s | 5 s |

**Not done, on purpose:** streaming (D126: none needed), HRTF and
Doppler (D129), gamepads' rumble (Phase 15's gamepad work), per-file
bake overrides (PCM against QOA by length only), loop points inside a
file (a looping voice loops the whole sound; MP3 and Vorbis pad their
ends, so loops should be WAV or FLAC).

---

## D131. The shoot-'em-up's look: low-poly shapes built in code, one colour per part, and the colour rules the user set

*2026-12-10, Phase 15 research.*

**Question:** there is no artist. What are the ship, the enemies, the
bullets and the ground drawn as, and what does that cost? The user
asked about `sculta` (wrong-nebula/sculta), a pure-Rust modeller that
builds solids from a text language and exports glTF.

**sculta:** a CAD tool (its examples are flanges, nuts, pipe tees,
gears). It is **GPL-3.0**, so it can never be a library inside kiln (an
MIT/Apache licence stays possible, D29's open question). As a separate
program it would be fine, since the baker already reads glTF. It is
also very young: v0.4.1 to v0.4.6 in about a week. It isn't used. If
shapes made in code ever look too plain, it can be tried outside the
repo.

**Evidence:** a scratch program (`shapes`) builds the models from five
helpers and renders them through kiln's own `MeshRenderer` (offscreen,
MSAA 4×, PBR Neutral) into PNGs the user looked at on Windows. The
helpers are a bevelled plate from a 2D outline (ear-clipped caps), a
faceted 7-sided fuselage through stations, a tapered tube, a two-pyramid
gem and a capsule. They come to about 250 lines, every face flat-shaded.

| Model | Parts (one colour each) | Triangles |
|---|---|---|
| Player ship (hull, wings + canards + canted fins, canopy, engines, glow) | 5 | 384 |
| Dart (arrowhead, spine, eye) | 3 | 84 |
| Gunship (hull, wings, pods, barrels + engine, eye) | 5 | 272 |
| Ground turret (base, dome, barrels, eye) | 4 | 120 |
| Bomber, the mid-boss (wing, hull, engines, glow, turrets) | 5 | 454 |
| Enemy bullet (core + flat ring) | 2 | 156 |
| Player shot (capsule) | 1 | 216 |
| Pickup (gem + six plates) | 2 | 80 |

**What the user decided, render by render (2026-12-10):**
- **Low-poly, faceted, made in code:** yes, with shapes to be tuned
  later.
- **"It must be very obvious that this is an enemy":** every enemy is
  bright red (`#E82226`) on a charcoal body (`#38373E`), with a yellow
  eye (`#FFD632`). The player's ship is white and blue, the only
  white-and-blue thing on screen.
- **The world must step back.** A sharp, blocky, high-contrast ground
  made depth hard to read. The user then asked for a pale, dull ground,
  "like we're really high up and seeing ground through clouds": every
  ground colour is blended **48% toward a pale blue-grey haze**
  (`#A8B2BE`). 62% was "slightly too pale". There are few, low
  buildings. "The contrast between the ground and my level feels
  better."
- **Flyers cast shadows; bullets don't.** Bullet shadows read as extra
  black dots to dodge. A shadow is the model's parts again at ground
  height: scale 0.01 vertically, moved along the sunlight by the flying
  height, tinted `#4E565E`. A rolled ship flattens its local Y before
  the roll, so shadows take the yaw only. Real shadows come with
  Phase 16.
- **Enemy bullets are yellow**, matching the enemies' eyes, drawn as a
  small deep-yellow core inside a thin **pale** ring (0.58 m across;
  the core is 0.26 m). Plain balls were "too big and goofy". The ring is
  for seeing the bullet; **the core is what hits**.
- **The player's shots are violet** (`#A854FF`) slim capsules (radius
  0.065 m, 0.48 m long): rounded, never the stretched diamonds that
  were tried first.
- **The pickup is a bright green gem in a ring of blue plates** (the
  player's wing blue), "feeling more natural to be something we want to
  run into". An all-green ring and a hexagonal badge were tried first.

**Genre conventions this departs from** (research summary in D134's
sources): shoot-'em-ups usually keep enemy bullets red, pink or purple
and avoid yellow and orange, which clash with explosions and gold
items. The user chose yellow for consistency with the enemies' eyes.
So **explosions must not be yellow or orange**: white-hot to red and
smoke-grey. No item is gold.

**Cost:** about 300 objects on screen at the worst moment, at 1–5 parts
each plus shadows, is 1,500–3,000 instances. Writing every instance
each tick costs 1.65 ns per instance (D88: +165 µs for all 100,000
changed), so 2.5–5 µs a tick. On the GPU, D88 drew 100,000 instances
in 0.54 ms, so this is noise. One mesh per model with per-face colours
(a palette texture read through the UVs) would cut the instances to
~600, but kiln has no way to make a texture in code yet, and the saving
is a few microseconds. **Parts stay instances.** A model's parts are
runs of equal length (part *k* of object *i* is slot *i* of run *k*),
so objects of one kind move together (D88's block rule).

**Decision:**
- **Models are built in the game's code** from the five helpers, flat
  shaded, one `Meshes` entry and one tint per part. Hit flashes use the
  shader's existing `values.z` (flash) on every part, at most 0.5 on
  bosses (a full white flash "hurts the eyes"). Engines and bullets get
  `values.y` (glow) once Phase 16's bloom makes it worth it.
- **The shape helpers stay in the game.** The sandbox uses only
  `MeshData::cube/sphere/plane`, and the project's rule is to move
  engine code down once it has been needed twice. The tower defense's
  generated terrain is the likely second use.
- The colour rules above are part of the game's design. Changing them
  is the user's call, not a build detail.

---

## D132. The camera: a shift lens over a fixed play area

*2026-12-10, Phase 15 research.*

**Question:** the mock screens used a perspective camera tilted 24°
from straight down, which shows the planes' sides and lets the ground
move slower than the planes. Where are the edges of play, and what does
a wider or narrower window change?

**Evidence:** the same scene with the play area (36 × 20.25 m on the
flight plane, 16:9) outlined in white, rendered with both cameras at
1600 × 900:

| Camera | The play area on screen |
|---|---|
| Tilted 24°, `look_at_rh` | A trapezoid: the top edge spans x = 105–1495 px, and the sides run off the bottom corners, so play would reach places the player can't see |
| **Shift lens:** straight down from 12.2 m behind the play area's centre, 27.4 m above it, picture shifted to centre it | **Exactly the screen's rectangle**, edge to edge; the planes' sides still show, and the ground still moves slower than the flight plane (perspective) |

A shift lens is a perspective projection whose image plane stays
parallel to the flight plane while the camera sits off-centre, the way
an architect's lens keeps walls upright. In clip space only column 2
changes: `y` gains `fy · b / d`, where `b` is how far the camera sits
behind the centre and `d` its height above the flight plane, with
`fx = 2d / width` and `fy = 2d / height`. kiln's GPU cull uses the
planes `Frustum::from_view_proj` reads off any projection matrix, and
it drew the shifted scene correctly.

**Decision:**
- **kiln-math gains an off-centre version of
  `perspective_infinite_reverse_rh`** (reversed depth, infinite far
  plane, D5) that frames a given rectangle at a given distance. Its
  frustum test is added to `Frustum`'s tests.
- **The play area is fixed: 36 × 20.25 m** at flight height, for every
  window. Replays and patterns can't depend on the monitor. A window
  wider than 16:9 shows more ground at the sides, a narrower one more
  above and below, and the camera always fits the whole play area. Only
  the play area holds play: nothing spawns, shoots or is hit outside
  it.

---

## D133. Scrolling: everything that flies lives in play-area coordinates; the camera moves over the ground

*2026-12-10, Phase 15 research.*

**Question:** a level scrolls for 3–4 minutes. Does the world move
under a still camera, or the camera over a still world? What happens to
float precision and to replays?

**Evidence (by arithmetic):** at 3 m/s, 4 minutes is 720 m. The gap
between neighbouring `f32` values at 1,024 m is 0.06 mm, so either way
is precise enough. Moving the ground every tick means rewriting every
ground instance's block (D88: 220 µs to resend scattered changes).
Moving the camera costs nothing.

**Decision:**
- **The scroll distance is `tick × speed`**, computed from the tick
  count, not added up tick by tick. It is the same bits everywhere, and
  a section's distance can be found without simulating the ticks before
  it.
- **Flyers (the player, enemies, bullets, pickups) live in play-area
  coordinates**: x across, z down the screen, the origin at the play
  area's centre. That is the space patterns are written in, and it
  doesn't change as the level scrolls. They become world positions only
  when written into instances (world z = play z − scroll).
- **Ground things (turrets, ground targets, the ground itself) live in
  world coordinates** and scroll past with the camera. A turret's
  screen position is world z + scroll, and its bullets join the flyers
  in play-area coordinates.
- **Ground is built in chunks from the level's seed** as the camera
  approaches, and chunks behind are reused. A chunk's instances are one
  run added together (D88's block rule).

---

## D134. Waves as data on the scroll; bullet patterns as small op lists run by an interpreter whose state is `Copy`

*2026-12-10, Phase 15 research.*

**Question:** how are enemy waves and bullet patterns written? As Rust
code, as data files, or in a script language? The need: deterministic
on every OS (Phase 8), snapshot-able as raw store copies (D113), quick
to change (D28: under 2 s), and cheap.

**Research:** classic tools are BulletML (Kenta Cho's XML: `fire`,
`wait`, `repeat`, `changeDirection`/`changeSpeed` over N frames, aim /
absolute / relative / sequence directions, `$rank` for difficulty) and
Danmakufu's per-frame coroutine `task`s. Enter the Gungeon writes
BulletML's model as C# coroutines. The usual advice is **waves as data
or a schedule, patterns as code** (composable functions, or state
advanced each frame). Waves are timed by **scroll position**, so ground
enemies sit in the world and an editor can show the spawn points.
Coroutines and VM state can't be copied raw or hashed, which kiln's
snapshots and state hash need. The building blocks everyone shares: an
aimed shot, an n-way spread, a ring, a spiral (the angle advances each
shot), speed or angle sequences, speed and direction changes over time,
child bullets. The Rust `bulletml` crate (0.2.1, Feb 2020) is
unfinished.

**Script languages:** **rhai** 1.27's built-in `sin` and `**` call
Rust's platform `f64` functions (registered functions can override
them). **Lua 5.x** calls the C library's maths (glibc on Linux,
mingw/UCRT on Windows). **Luau** compiles `math.sin` to a fast call
that ignores a replaced `math.sin` unless it is listed in
`disabledBuiltins`. In script-bench-rs (2026-10) rhai is 41× slower
than wasmtime and 9.5× slower than Luau.

**Evidence** (scratch program `shmup-bench`, `x86-64-v3`, best of 5,
machine idle. Four patterns, each on a quarter of the emitters: an
aimed 3-way spread every 40 ticks, a ring of 16 every 60, a spiral shot
every 4 ticks turning 13°, and a burst of 5 aimed shots then a 96-tick
pause. Bullets are struct-of-arrays, swap-removed off screen; enemies
drift and the player sweeps. µs per tick over 3,600 ticks; rhai over
600):

| Case | Rust code (`match` on a `Copy` enum) | **Data: op list + interpreter** | rhai (one call per emitter per tick) |
|---|---|---|---|
| 40 emitters, up to 946 bullets | 0.8 | **0.9** (same bits) | 37 |
| 400 emitters, up to 9,461 bullets | 7.3 | **8.1** (same bits) | 372 |

- **The interpreter costs what hand-written code costs** (+10%), and
  its bullets are bit-identical to the Rust version's. Its state is
  `{pc, wait, count, angle}`, `Copy`, 12 bytes: snapshots, hashing and
  replays need nothing new.
- **rhai is 41–46× slower** and would need every maths function
  replaced to be deterministic. Its per-emitter state lives in its own
  values, which kiln can't copy raw.
- **Aiming needs no `atan2`** (banned until kiln-math has one, D30):
  take the unit vector toward the player and rotate it by the spread
  offsets with `sin_cos`.

**Iteration speed:** a game edit rebuilds in 0.45 s (D130). A data file
reloads in the running game in about 250 ms, with no restart: the
journal poll (D105) delivers a new `data_version` (D107).

**Decision:**
- **The level is a text file of spawn records keyed by scroll
  distance:** the enemy kind, where across, its path, its pattern, and
  options as `key=value`. It is baked as data (D107) and parsed at
  load. A reload restarts the current section, from its start distance
  (D133). Applying new data mid-section would make the run unreplayable.
  The file's hash goes into the replay header with the build id.
- **Bullet patterns are op lists** in a data file, run by a small
  interpreter: `wait`, `fire n spread speed [aim]` (a ring when the
  spread is 360°), `turn`, `repeat`, `jump`, at most 32 ops per tick (a
  pattern without a wait can't hang the game). Later, from BulletML as
  needed: speed and direction changes over N ticks, child bullets,
  difficulty rank.
- **Enemy movement paths and behaviours are Rust code** (a few kinds:
  fly in, hover and fire, leave; dive; circle), chosen by name from the
  level file.
- **No script language.** It is slower, isn't deterministic without
  replacing its maths, and its state can't be snapshotted.
- The interpreter lives in the game first; it moves into the engine
  when a second game needs it (the tower defense's waves).

**Sources:** BulletML reference:
<https://www.asahi-net.or.jp/~cs8k-cyu/bulletml/bulletml_ref_e.html>;
Danmakufu ph3 tutorial: <https://sparen.github.io/ph3tutorials/ph3u1l7.html>;
HN on Firedancer / BulletML (Aug 2024):
<https://news.ycombinator.com/item?id=41221186>; wave timing devlogs:
<https://forum.godotengine.org/t/best-way-to-define-the-entrance-time-and-position-of-enemies-in-a-shootem-up/23826>,
<https://zub-zob.itch.io/protostar/devlog/901738/spawning-enemies>;
script-bench-rs: <https://github.com/khvzak/script-bench-rs>; rhai
performance and overriding built-ins:
<https://rhai.rs/book/about/benchmarks.html>,
<https://rhai.rs/book/rust/override.html>; Lua's maths library:
<https://github.com/lua/lua/blob/master/lmathlib.c>; Luau's fast calls:
<https://github.com/luau-lang/luau/blob/master/VM/src/lvmexecute.cpp>;
the Rust bulletml crate: <https://docs.rs/crate/bulletml/latest>.

---

## D135. Hit tests: brute force at this game's counts; small hitboxes; bullets hit with their core

*2026-12-10, Phase 15 research.*

**Question:** D116 measured the shoot-'em-up at 200–1,000 enemies and
2,000–50,000 bullets, where gridding the bullets wins 18–90×. The
user's game has classic density (D131). What wins at its counts?

**Evidence** (`shmup-bench`, `x86-64-v3`, best of 5 over 20,000 ticks.
The player's shots are tested against enemy circles of 0.5–1.6 m, and
enemy bullets against the player's hitbox. The grid holds the shots,
enemies ask `in_reach`, and a second grid holds the enemy bullets for
the player's query. µs per tick):

| Enemies, shots, enemy bullets | Brute force | Grid (kiln-physics) |
|---|---|---|
| 40, 100, 300 | **1.9** | 7.1 |
| 60, 200, 600 | **5.9** | 11.5 |
| 200, 1,000, 3,000 | 65 | **21** |

The crossover is near 100 enemies and 500 shots. Below it, building
the grid costs more than it saves.

**Genre conventions** (sources below): the player's hitbox is a small
centred circle, shown as a glowing dot. Touhou's is 3 px radius on a
384 px field; DoDonPachi's is 6 × 7 px; a 2026 devlog uses 3 px inside
a 28 × 32 sprite. Bullets hit with their core. Enemies wait about a
second after appearing before they fire. Enemy bullets are cancelled
when the player dies or bombs. The player is invulnerable for "a couple
of seconds" after respawning, and while bombing plus about 0.1–0.3 s.
Autofire is 30 Hz on older boards; some players prefer 7–10 Hz.

**Decision:**
- **Brute force** for shots against enemies and enemy bullets against
  the player, in fixed order, so results are the same everywhere. If a
  level grows past ~100 enemies on screen, switch to kiln-physics'
  grid (D116).
- **The player's hitbox is a circle of 0.15 m** at the ship's centre
  (the ship is 2.6 m wide: about Touhou's ratio), shown as a small
  bright dot. **Enemy bullets hit with their 0.13 m core**, not the
  ring. Enemies are circles of about their body.
- **No swept tests needed** at the planned speeds: 12 m/s is 0.2 m a
  tick, under the 0.28 m that core and hitbox add up to. A faster
  bullet uses D116's segment test.
- Starting values for tuning: 2 s of invulnerability after a respawn,
  the first shot a second after appearing, the player's gun every 4
  ticks (15 a second per stream), bullet cancel on bomb and death.

**Sources:** <https://en.touhouwiki.net/wiki/Hitbox>;
<https://shmups.wiki/library/DoDonPachi>;
<https://flukz.org/devlog/hitbox-design-shmup/>;
<https://shmups.wiki/library/Boghog's_bullet_hell_shmup_101>;
Molinari, "The Anatomy of a Shmup" (2010):
<https://gamedeveloper.com/design/the-anatomy-of-a-shmup>;
autofire rates: <https://shmups.system11.org/viewtopic.php?p=1512979>.

---

## D136. Sound effects made in code: a port of sfxr

*2026-12-10, Phase 15 research.*

**Question:** there is no sound designer either. Can shots,
explosions, hits and pickups be generated, at what cost, and without
the banned float functions (D30)?

**Research:** **sfxr** (Tomas Pettersson, 2007, **MIT**) is the
standard for retro effects. jsfxr (Unlicense) and bfxr (Apache-2.0)
follow it. ChipTone is closed source. It has a wave (square, saw,
sine, noise) and 22 sliders: envelope (attack, sustain with punch,
decay), frequency with slide and delta slide, vibrato, a one-shot
arpeggio, duty sweep, repeat, phaser, low-pass with resonance and
sweep, high-pass with sweep. It renders 8× oversampled and averages.
Every `pow` in it has an integer exponent (², ³), so multiplication
replaces it, and its slides are repeated multiplications. Only the sine
wave and vibrato need `sin`, which kiln-math has. jsfxr's presets
(pickup, laser, explosion, powerup, hit, jump, blip) are random ranges
over the sliders.

**Evidence** (`shmup-bench` module `synth`: sfxr's per-sample loop
ported from the original `main.cpp` and checked against jsfxr, plus
jsfxr's presets, seeded with kiln's `Rng`. `x86-64-v3`, best of 5).
Eighteen samples (3 per preset) are in
`%TEMP%\kiln-sounds` for the user to hear.

| Preset | Length | Time to make |
|---|---|---|
| laser | 139 ms | 0.30 ms |
| explosion | 530 ms | 0.51 ms |
| hit | 180 ms | 0.15 ms |
| pickup | 267 ms | 0.23 ms |
| powerup | 388 ms | 0.33 ms |
| blip | 63 ms | 0.06 ms |

- **About 1 ms of CPU per second of sound.** A game's few dozen effects
  take a few milliseconds at start-up.
- **sfxr's raw levels swing about 10× between presets and clip** (the
  first port clipped every file: punch × 3 plus the phaser doubling).
  Each sound is normalised to a 0.7 peak, and the game sets loudness
  per sound (`SoundSettings`).
- sfxr's timing assumes 44.1 kHz. Run as-is at kiln's 48 kHz, a sound
  is 9% higher and shorter, which only matters when matching a sound
  made in jsfxr. Sounds are tuned by ear here.

**Decision:**
- **The game makes its effects at start-up** with an sfxr port (MIT
  notice kept in the source and `THIRD-PARTY.md`), using only
  `+ − × ÷` and kiln-math's `sin`, into its `Sounds` store with
  `SoundData::from_f32` (D130). Each effect is a fixed parameter set
  with a seed, written in code and tuned by ear, not random at each
  start.
- It lives in the game until a second game needs it, then moves into
  `kiln-audio`.
- Music: the sandbox's generator (`games/sandbox/tests/sounds.rs`)
  shows a loop can be made in code too. The user chose effects only
  for this phase (2026-12-10).

**Sources:** <https://www.drpetter.se/project_sfxr.html>;
<https://github.com/grimfang4/sfxr/blob/master/sfxr/source/main.cpp>;
<https://github.com/chr15m/jsfxr/blob/master/sfxr.js>;
<https://github.com/increpare/bfxr>.

---

## D137. Runs, menus and replays: menus outside the simulation; the game asks the runtime to start a run or play one back

*2026-12-10, Phase 15 research.*

**Question:** the game needs a title screen, a pause menu, game over,
"watch how you died". Today a game can't reset itself through the
runtime: the runtime records from the last reset (`Runner::new`), and
only F-keys play or seek.

**What exists:** `Runner::play(Recording)`, `Runner::seek(tick)` (from
the snapshot ring, D113), F9 pause, `Game::reset(seed)`. `UpdateCtx`
offers only `quit` and `capture_mouse`.

**Decision:**
- **Menus aren't simulation.** The title, pause and game-over screens
  run in `render` on the frame's input (D47: `render` gets the frame's
  input, ticks get theirs). They don't touch tick state, so they are
  never recorded and can't break a replay.
- **A run is a recording.** The engine gains requests a game makes from
  `RenderCtx` (and `UpdateCtx`, for a game over decided on a tick):
  - **start a run with a seed:** the runtime calls `Game::reset(seed)`
    and starts a new recording at tick 0;
  - **pause or resume ticks** (the pause menu: F9's pause, asked for
    by the game);
  - **play the last run back,** optionally from a tick (game over →
    "watch the last 10 seconds" seeks to it from a snapshot).

  The runtime reports when a replay ends, so the game returns to its
  menu.
- Between runs, ticks keep running with the game idle (the title
  screen's background can still animate from `render`). Only the run is
  recorded and replayable.

---

## D138. Input, budgets and how the build will check them

*2026-12-10, Phase 15 research.*

- **Keyboard only.** The user has no gamepad (D48 stands: gamepads wait
  until one is at hand). The keys are arrows or WASD to move, Z or Space
  to shoot (hold), X to bomb, Esc or P to pause, and Enter for menus.
  They are actions (D47), so they can be rebound later and replays
  record them.
- **Budgets, from ROADMAP's Phase 15:** 0 kiln allocations per frame
  after loading (a `zero_alloc` test like the sandbox's, run through a
  scripted run); CPU frame time under 4 ms at p99 on an `x86-64-v3`
  build (expected well under: patterns ~1 µs, hit tests ~2–6 µs,
  instances ~5 µs a tick); replays matching on Linux and Windows (a
  recorded run in `tests/data`, the sandbox's cross-OS test pattern);
  edit-to-run under 2 s (0.45 s measured for a game edit, D130; data
  reloads ~250 ms).

---

## D139. Phase 15 as built: Strike Flight, runs the game asks for, the shift lens

*2026-12-10, Phase 15 build.*

**What was built** (D131–D138 as decided, with the changes below):
- **`games/strike-flight`**, depending only on `kiln`:
  - `sim`: the whole simulation in one `Clone` struct (`Sim`). The
    player; enemies on five paths (`dive`, `sweep`, `hover`, `boss`,
    `ground`); enemy bullets; the player's shots (four gun levels:
    two, four, six, eight streams); pickups; explosion shards; bombs;
    score (10 a hit, per kind a kill, a bonus for lives and bombs left
    at the clear); three lives and extends at 30,000 / 80,000 /
    150,000; game over and the clear. `step(&Script, Controls)`, then
    `events` (fire, hit, destroyed, died, powerup, bomb, boss down,
    extend) for sound. `hash_into` writes every value that decides the
    run; a snapshot is `s.save(&sim)`.
  - `level` and `pattern`: the two data files (`assets/data/level.txt`,
    `patterns.txt`, built in with `include_str!` and reloadable from
    baked assets) and their parsers, which name the line and the
    problem. The level holds 161 spawns (groups expanded at load); the
    patterns file 11 patterns.
  - `view`: the simulation into instances, the camera, the ground (six
    16 m chunks built from the seed as the camera reaches them: fields,
    building clusters, the river), shadows.
  - `models` (the shapes, D131), `synth` (the sfxr port, D136) and
    `sounds` (the five effects the user picked, played from `events`;
    the menus blip on the UI bus).
  - The screens (title, playing, paused, game over / mission complete,
    watching) and the HUD in `render`; high scores (the best five) in a
    save file (`kiln_world::save`) under `%LOCALAPPDATA%` (or
    `~/.local/share`), `KILN_SCORES` to move it.
- **`kiln-runtime`**: `RenderCtx::{start_run, start_run_with_seed,
  set_paused, play_run_from, skip_replay}`, the same on `UpdateCtx`
  except `skip_replay` (a replay's own ticks asking to skip it would
  end it from inside), and `RenderCtx::replay` (`(tick, of)` while a
  replay plays). The requests apply after the frame, in that order.
  `Runner::start_run(seed)` ends any replay, restarts the recording at
  tick 0 and resets the game; `Runner::skip_replay` seeks to the
  replay's end. A pause the game asked for shows no "PAUSED" status
  line (F9's still does).
- **`kiln-math`**: `Mat4::frustum_infinite_reverse_rh(left, right,
  bottom, top, near)`, the off-centre projection (glam's `frustum_rh`
  naming), with tests that it equals `perspective_infinite_reverse_rh`
  when centred, maps the shift lens's corners to the screen's, and that
  `Frustum::from_view_proj` culls by its edges.
- **`kiln-render`**: `Instances::reserve_snaps(n)`.
- `THIRD-PARTY.md`: sfxr's MIT notice.

**Changed from the research:**
1. **Fixed slots instead of `Store`s** (D109) for everything that
   flies. A `Store` swap-removes, so a removed bullet's slot would hold
   another bullet next tick, and the GPU's blend between ticks (D112)
   would draw one sliding into the other's place. `Slots<T>` keeps a
   thing in its slot for life (a free list, most recently freed first:
   deterministic), the slot number is its instance in every run of its
   kind, and a slot that holds something new is snapped. Spawning and
   dying never allocate. Iterating 1,024 bullet slots, most of them
   empty, costs less than the hit tests did in D135.
2. **Ground things are placed through the camera's perspective.** D133
   put a turret's play-area position at world z + scroll, but the
   ground is 4 m below the flight plane: at the play area's edge that
   is 2.3 m from where the turret is seen. `ground_to_play` projects the
   ground point along the camera's ray onto the flight plane (×0.873,
   about the camera's line of sight), so shots hit what the player
   sees.
3. **The menus pause the ticks** rather than letting them run idle
   (D137). The title, game-over and pause screens ask for a pause; the
   title's ground drifts on the frame's clock instead. A run's
   recording then ends where the run did, so "watch" ends there too
   and nothing records while a menu is up.
4. **A data reload restarts the run** with the same seed, not the
   section (D134): the level has no sections yet. The level and
   patterns files go into `Config::build_id` as a hash, so a replay
   recorded with other data warns.
5. **`UpdateCtx` has the run requests too** (D137 wanted it for a game
   over decided on a tick); Strike Flight decides its screens in
   `render` from `sim.phase`, so it doesn't use them.
6. **Extra lives and "watch the whole run"** came from the roadmap's
   description, not the research.

**Measured** (`cargo bench -p strike-flight`; each tick's time is the best of 5
identical runs, since the run is deterministic; idle machine; the bot
flies the whole level kept safe, then the boss's third stage alone):

| Case | `native`: mean, p99, worst | **`x86-64-v3`**: mean, p99, worst |
|---|---|---|
| `Sim::step`, the level (12,000 ticks; 47 kills, up to 93 bullets) | 1.00, 1.38, 2.73 µs | **0.89, 1.28, 2.56 µs** |
| `View::write` after it | 8.00, 8.45, 9.79 µs | **7.94, 8.47, 9.22 µs** |
| `Sim::step`, boss stage 3 (up to 339 bullets) | 1.08, 1.41, 2.53 µs | **1.00, 1.29, 2.42 µs** |
| `View::write` after it | 8.82, 9.39, 9.79 µs | **8.82, 9.46, 9.85 µs** |
| `View::ground`, all 6 chunks built | 3.73 µs | 3.97 µs |
| `View::ground`, steady | 0.02 µs | 0.02 µs |
| Snapshot (`clone_from` into a kept copy) | 0.74 µs | 0.76 µs |
| State hash | 0.38 µs | 0.38 µs |
| Making the 5 sound effects (start-up) | 1.86 ms | 1.83 ms |

- A tick is ~1 µs, as D134/D135 expected (patterns 0.9 µs, hits
  1.9 µs, measured apart). Writing instances (~8 µs) is the biggest cost:
  every part of every slot of every kind, and the flyers' shadows, each
  tick (an empty slot stays hidden at scale 0).
  No AVX-512 slowdown this time: native and v3 agree within noise.
- Snapshots every 300 ticks cost nothing visible; hashing every tick
  costs 0.4 µs.

**The window** (`x86-64-v3` release build, `cargo win`; Windows on the RTX
5070 Ti, Vulkan, uncapped, playing `tests/data/run.replay` and its
title, 120,000 frames, the default window, MSAA 4×):

| | p50 | p99 | worst |
|---|---|---|---|
| Frame | 0.213 ms | 0.408 ms | 0.683 ms |
| CPU | 0.205 ms | **0.399 ms** (budget 4 ms, D138) | 0.672 ms |
| GPU | 0.071 ms | 0.223 ms | 0.398 ms |

4,039 frames a second; 1,782 ticks, 0 dropped; live heap 51 MB.
**0 kiln allocations per frame** through every screen (`zero_alloc`:
title, playing, pause, back, game over, watching the last 10 seconds,
skipping, and the boss to mission complete; on llvmpipe and on the
RTX). The replay recorded on Windows replays on Linux bit for bit, on
1, 2, 4 and 8 workers.

**Edit-to-run** (D28; touch a file and rebuild Strike Flight, best of 3):

| Edit | Linux `dev` | Linux `fast` | Windows `dev` | Windows `fast` | Budget |
|---|---|---|---|---|---|
| Game (`games/strike-flight/src/sim.rs`) | 0.47 s | 0.45 s | 0.48 s | 0.48 s | 2 s |
| Engine (`crates/runtime/src/lib.rs`) | 0.53 s | 0.53 s | 0.53 s | 0.53 s | 5 s |
| Engine (`crates/math/src/mat4.rs`) | 0.84 s | 0.90 s | 0.90 s | 0.90 s | 5 s |

Data edits (the level or patterns file, with `kiln-bake --watch` and
`KILN_ASSETS`) take the journal's ~250 ms and restart the run.

**Not done, on purpose:** gamepads (no gamepad at hand, D48), music
(the user's choice), more than one level, a high-score name entry
(scores are kept by value only), rebinding keys in the game
(they are actions, so it is possible later).

---

## D140. Navigation data: one grid of walkable spans, built at run time; no navmesh

*2026-12-10, Phase 13b research.*

**Question:** what do monsters find their way on? The tower defense
needs a grid it can change whenever a tower goes down; the action RPG
needs walls, rooms, ramps and floors above floors in a baked level. The
candidates: a **navmesh** (convex polygons over the walkable ground, what
Unity, Unreal and Godot build with Recast), or a **2.5D grid of
"spans"** (per ground cell, every height where an agent can stand, each
linked to the spans it can step to in the four neighbouring cells: Recast's
own intermediate "compact heightfield").

**Evidence** (scratch program `nav`, module `level`: release, thin LTO,
mimalloc, `x86-64-v3`; `native` measured within noise of it. The levels
are generated dungeons: 12 m rooms with a 2.5 m door in every inner wall,
three pillars and sometimes a short wall per room, and in the "2 floors"
version a walkway at 4 m over two columns of rooms, reached by a 30°
ramp. The agent: radius 0.4 m, height 1.8 m, climbs 0.4 m. Navmeshes
by **rerecast 0.5.1**, a pure-Rust port of Recast checked against the
C++ output; shortest paths by **polyanya 0.18**, an exact any-angle
search on that navmesh.)

Baking (one thread, ms):

| Level | Triangles | Cell | rasterize + filter | compact + erode | regions | contours + polygons | detail | **navmesh total** | spans (walkable) | polygons |
|---|---|---|---|---|---|---|---|---|---|---|
| 60 m | 2,270 | 0.2 m | 5.8 | 2.6 | 6.0 | 2.4 | 1.1 | 18 | 86,621 (65,054) | 530 |
| 60 m | 2,270 | 0.4 m | 1.3 | 0.7 | 1.2 | 4.6 | 0.4 | 8 | 19,325 (15,552) | 417 |
| 120 m, 2 floors | 8,992 | 0.2 m | 17.4 | 10.8 | 19.0 | 12.7 | 4.0 | 64 | 378,472 (297,565) | 2,294 |
| 120 m, 2 floors | 8,992 | 0.4 m | 5.2 | 3.4 | 5.1 | 23.8 | 2.0 | 39 | 87,474 (72,004) | 1,900 |

The same spans **built from kiln-physics instead** (`Level::build` on
the triangles; per 0.4 m column, rays straight down find every upward
surface, an upright capsule the agent's size tests the room above each,
and neighbouring floors link when they differ by at most the climb):

| Level | Cell | rerecast, to eroded spans | **kiln-physics, rays + capsules** (one thread) | walkable spans: rerecast / physics | columns with 2+ floors |
|---|---|---|---|---|---|
| 60 m, 2 floors | 0.4 m | 4.5 ms | 9 ms | 18,457 / 22,176 | 2,630 |
| 120 m, 2 floors | 0.4 m | 9.2 ms | 36 ms | 72,004 / 83,829 | 6,962 |
| 120 m, 2 floors | 0.5 m | 7.1 ms | 24 ms | 44,587 / 52,342 | 4,310 |
| 240 m, 2 floors | 0.4 m | 36.9 ms | 135 ms | 272,047 / 322,540 | 15,612 |

- **The physics build finds 16–18% more ground** because it tests the
  agent's real capsule; Recast rounds the radius up to whole voxels and
  a wall's voxels reach past its face.
- **With the same agent, rerecast's spans had no way up the ramp**
  (0 of 8,630 walkway spans reached from the ground); the physics
  build reached all 8,857. At 0.4 m cells a 30° ramp rises 0.23 m a
  cell, and Recast's ledge filter compares a span's highest and lowest
  neighbours (0.46 m) with the climb (0.4 m): every ramp span is
  dropped. Recast's climb must be tuned against its cell size; the
  physics build checks each step as the character makes it.
- **It agrees with the character controller by construction**: the
  same `Level`, the same capsule. A navmesh is a second model of the
  world that can disagree with the collision one (doorways it thinks
  open, ledges it thinks closed).

Finding the way (D141–D143 have the details): over the **navmesh's
polygons**, a field from the player costs 20 µs (60 m) to 92 µs (120 m)
for the whole level, against 275–1,239 µs over 0.4 m spans: polygons
are 40× fewer. But **the paths were no better**: monsters following the
polygon field, each straightening its next 4–16 polygons with the
funnel algorithm, came out 1.5–3.3% longer than the shortest path
(worst 1.18–1.31×); following the span field with a look-ahead, 1.6–2.6%
(worst 1.18–1.24×). The polygon field picks its corridor by centre-to-
centre distances, which the funnel can only straighten, not correct.
And **walking a navmesh is fragile**: moving an agent from polygon to
polygon (Detour's `moveAlongSurface`) met three separate bugs in the
scratch (corners an agent stood on, crossings at a vertex within 0.6 mm,
a 1e-4 tolerance) and still lost 17–39% of the agents; the span
walker, 30 lines, lost none of 3,000.

**Memory:** spans need ~8 bytes each in a packed layout (height `u16`,
four 6-bit links to the neighbour column's layer, as Recast packs them,
plus a column table): 0.7 MB for the 120 m level at 0.4 m; a field over
it 8 bytes a span more while in use.

**Sources:** Recast and Detour (Mikko Mononen), the compact heightfield
and the funnel ("simple stupid funnel algorithm", 2010):
<https://github.com/recastnavigation/recastnavigation>; rerecast:
<https://github.com/janhohenheim/rerecast>; polyanya (Cui, Harabor,
Grastien 2017), Rust port <https://github.com/vleue/polyanya>.

**Decision:**
- **`kiln-nav` works on one data structure, a `NavGrid` of spans**:
  columns over X/Z at a cell size the game picks (0.4–0.5 m for
  people-sized agents; the tower defense's own tile size), any number of
  spans per column, each with four links. **A flat grid is the special
  case of one span per column**, so the tower defense and the 3D game
  share every algorithm. A span can be closed and reopened (a tower, a
  door) without rebuilding anything.
- **Built at run time, not baked:** flat grids from the game's own
  cells; 3D grids from the physics `Level` (D117) with the agent's
  radius, height, climb and slope, its rows split over the job pool.
  The level is already loaded or generated; the grid follows from it,
  before tick 0 (D106), and is the same bits on every machine (only
  rays and capsule tests, D121). A baked format can come later if a
  level's build gets slow.
- **No navmesh, no Recast in the engine.** rerecast + polyanya stay the
  measured alternative if a game ever needs kilometre-sized open
  worlds (where 40× fewer nodes would matter more than path quality)
  or links a grid can't express.

---

## D141. Fields: 8-way Dijkstra with whole-number costs, a bucket queue, arrows written as cells settle

*2026-12-10, Phase 13b research.*

**Question:** how is a field (every cell's distance to the goal, and
which way to step) built, and how fast? Many monsters with one goal
read one field instead of each searching for itself.

**Evidence** (module `td`; tower-defense maps with a 1-cell wall
border; "random 35%" places towers at random cells until 35% are taken,
never blocking; "serpentine" is the longest possible maze. **Each
timing rotates over 8 maps and goals**: run on one map 50 times, the
branch predictor learns the whole maze and small random maps measured
6–9× too fast (1.2 ns a cell at 64×64, 9–12 ns from 112×112). µs, best
/ median):

| Map | Cells | BFS, 4-way | Dijkstra 8-way, binary heap | **Dijkstra 8-way, Dial's buckets** | + arrows pass | Fast marching (eikonal) | `pathfinding` 4.17 `dijkstra_all` |
|---|---|---|---|---|---|---|---|
| open 32×24 | 768 | 1.2 / 1.3 | 12.4 / 13.8 | 4.0 / 4.3 | +6.1 | 12.5 / 15.9 | 41 |
| open 64×64 | 4,096 | 7.0 / 7.6 | 77.7 / 80.6 | 21.5 / 24.0 | +32.7 | 91.2 / 99.5 | 220 |
| random 35% 64×64 | 2,459 | 32.2 / 35.9 | 72.1 / 79.4 | 47.8 / 55.2 | +37.5 | 110.9 / 122.2 | 149 |
| random 35% 128×128 | 9,938 | 123.7 / 131.4 | 277.1 / 285.9 | 167.9 / 183.6 | +135.2 | 413.5 / 441.4 | 550 |
| random 35% 256×256 | 40,083 | 517.3 / 550.0 | 1,163 / 1,205 | 701.7 / 773.2 | +547.9 | 1,693 / 1,757 | 2,200 |
| serpentine 256×256 | 33,400 | 49.6 / 56.5 | 215.1 / 270.1 | 281.3 / 293.8 | +130.1 | 287.0 / 382.0 | 924 |

- **Mispredicted branches dominate** on mazes (13 ns a cell for BFS
  against 1.5 on an open map). Writing every neighbour into the queue
  and counting it only if it is new (`q[len] = n; len += fresh`), with
  walls pre-marked in the distance array: random 256×256 518 → 95 µs,
  64×64 29 → 5.6 µs; open and serpentine maps 1.6–2× slower (24 → 39,
  38 → 74 µs). **~2.4 ns a cell on every map**: a flat worst case.
- The same for 8-way Dijkstra, writing each cell's arrow (toward the
  neighbour it was reached from) as it is relaxed instead of a pass
  after: random 64×64 75 → 51 µs, 256×256 1,302 → 891 µs; open 256×256
  770 → 923 µs. A power-of-two bucket ring (no division) and 8 buckets
  instead of 2,048 changed nothing.
- **8-way BFS** (a diagonal costs the same as a step): 2× faster than
  8-way Dijkstra (458 µs at random 256×256) but monsters' worst paths
  were 10–18% long against 6–8% (D142).
- `pathfinding` (a general graph library: `HashMap` results, a `Vec`
  per expanded node) is 3–6× slower than Dial.
- **Several fields at once on the job pool** (8 goals, random 128×128):
  1,212 µs on 1 thread, 709 on 2, 371 on 4, 225 on 8 (5.4×).
- **Over 3D spans** (D140's 120 m level, 2 floors, 0.4 m): the whole
  level 1,239 µs; **within 40–45 m of the player 190–505 µs** (11,000–
  24,000 spans), stopping when the next bucket is past the limit and
  resetting only the spans the last field touched.
- `native` (AVX-512) and `x86-64-v3` match within noise.

**Decision:**
- **8-way Dijkstra over spans, no corner cutting** (a diagonal step
  needs both side cells open), costs 5 for a straight step and 7 for a
  diagonal (×1.4) times a per-span cost byte (1–254; the game's mud,
  danger, or a tower's slow), as whole numbers: no float in the search,
  the same result on every machine. **Dial's bucket queue**, branch-free
  relaxes, **arrows written as cells settle**, any number of goals
  (several exits, several players).
- **A limit** stops the search at a distance (a monster's interest
  range); only touched spans are reset next time.
- **Fields are values the game owns** (`Field`: distance + arrow per
  span), rebuilt when it says so: after a tower is placed (50 µs at
  64×64), or when the chased player has moved a cell (see D142 for why
  a slightly old field is fine). Several fields build in parallel on
  the pool, one per job.
- 4-way BFS stays inside for reachability checks only (D143).

---

## D142. Following a field: aim at the farthest cell in sight along it

*2026-12-10, Phase 13b research.*

**Question:** a field gives each cell an arrow; monsters following
arrows cell by cell walk in 45° zig-zags. How do they walk straight
and stay off the walls, and at what cost?

**Evidence** (modules `follow` and `level`: point agents step 0.1 cell
or 0.1 m a tick; the path's length divided by the true shortest path
from polyanya on the same obstacles; tower-defense maps 64×64, 8 maps ×
64 agents each; "bumps" are steps a wall stopped):

| Method | random 35%: mean / worst | random 15% | serpentine | open with walls | wall bumps per agent | ns per agent per step |
|---|---|---|---|---|---|---|
| 4-way BFS, the cell's arrow | 1.239 / 1.355 | 1.248 / 1.407 | 1.024 / 1.184 | 1.281 / 1.408 | 0 | 17–19 |
| 4-way BFS, look-ahead 8 | 1.040 / 1.143 | 1.073 / 1.262 | 1.006 / 1.021 | 1.139 / 1.320 | 0 | 75–123 |
| 8-way, the cell's arrow | 1.148 / 1.234 | 1.083 / 1.166 | 1.020 / 1.071 | 1.062 / 1.117 | 0 | 17–18 |
| 8-way, arrows blended between 4 cells | 1.080 / 1.139 | 1.048 / 1.180 | 1.017 / 1.046 | 1.051 / 1.101 | 0–0.8 | 29–33 |
| **8-way, look-ahead 4** | **1.027 / 1.084** | **1.017 / 1.062** | **1.006 / 1.021** | 1.028 / 1.076 | **0** | 60–73 |
| 8-way, look-ahead 8 | 1.026 / 1.082 | 1.013 / 1.062 | 1.006 / 1.021 | 1.014 / 1.065 | 0 | 73–137 |
| 8-way, look-ahead 16 | 1.026 / 1.082 | 1.012 / 1.062 | 1.006 / 1.021 | **1.005 / 1.058** | 0 | 69–254 |
| 8-way BFS (diagonal = 1), look-ahead 8 | 1.028 / 1.122 | 1.020 / 1.103 | 1.006 / 1.021 | 1.019 / 1.176 | 0 | 79–132 |
| eikonal gradient, blended | 1.074 / 1.136 | 1.035 / 1.133 | 1.015 / 1.036 | 1.010 / 1.081 | 0–1.5 | 20–23 |

"Look-ahead k" walks the field's arrows k cells from the agent's cell
and aims at the farthest one with a clear straight line to it (a grid
line-of-sight walk; through a corner both side cells must be open).
Looking again every step costs the 60–250 ns above; **looking again only
when the agent reaches its aim's cell, a wall stops it, or 10 ticks
pass** cost 12–30 ns per agent per tick in the 500-chaser run (D144).

On the 3D levels (D140; 500 chasers 5–60 m from the player):

| Level | Method | Mean | Worst | Arrived | ns per agent step |
|---|---|---|---|---|---|
| 60 m | spans 0.4 m, arrow to the next span | 1.071 | 1.230 | 500/500 | 19 |
| 60 m | **spans 0.4 m, look-ahead 8** | **1.026** | **1.180** | 500/500 | 35 |
| 60 m | polygons 0.2 m, funnel over 8 | 1.026 | 1.309 | 499/500 | 139 |
| 120 m | spans 0.4 m, arrow to the next span | 1.065 | 1.300 | 500/500 | 19 |
| 120 m | **spans 0.4 m, look-ahead 8** | **1.023** | 1.235 | 500/500 | 40 |
| 120 m | spans 0.4 m, look-ahead 16 | 1.016 | 1.233 | 500/500 | 56 |
| 120 m | polygons 0.2 m, funnel over 8 | 1.015 | 1.181 | 467/500 | — |

**A path from A to B** (click to move; 300 pairs 10–60 m apart):

| Level | A* over spans 0.4 m (5/7 costs, octile estimate, stamped so nothing is cleared) | + pulled straight by line of sight | length / shortest | polyanya (navmesh 0.2 m) |
|---|---|---|---|---|
| 60 m | 57 µs, 1,016 spans expanded | +3.5 µs | 1.018 (worst 1.062) | 36 µs, exact |
| 120 m | 97 µs, 1,502 spans expanded | +4.2 µs | 1.016 (worst 1.066) | 56 µs, exact |

**Decision:**
- **Agents aim at the farthest span in sight along the field's arrows**
  (look-ahead 8 by default, the game may change it), re-aiming when they
  reach the aim's cell, are blocked, or every 10 ticks. 0.5–2.7%
  longer than the shortest path on mazes, never against a wall. Arrows
  blended between cells are the cheap option for crowds of 10,000+ that
  don't need it (1–8% longer, they graze corners).
- An agent that can see its goal goes straight for it (the field's
  goal is one of the cells in sight).
- **`NavGrid::path(a, b)`: A* over spans with the field's costs, then
  pulled straight.** 60–100 µs a query is fine for clicks; for many
  agents with one goal, use a field.
- 4-way fields and the eikonal (fast marching) field are not used:
  4-way paths are 24–28% long; the eikonal field takes 1.5–3× as long
  to build, and its gradient grazes corners.

---

## D143. "Would this tower block the path?": a search per check, and every cell's answer at once

*2026-12-10, Phase 13b research.*

**Question:** in a maze tower defense, a tower may lengthen the path
but never close it, nor shut a monster in. How fast can a placement be
checked, for the cell under the mouse and for every cell (to colour
where building is allowed)?

**Reachability needs only 4-way links:** a diagonal step is allowed only
when both side cells are open (D141), and then the two cells are also
joined through either side cell; so cells reachable 8-way are exactly
those reachable 4-way.

**Evidence** (module `td`; required cells: the spawn plus the cells of
200 monsters; every open cell tried as a 1×1 tower, every open 2×2 as a
2×2 tower; µs a check):

| Map | Candidates (blocking) | Search per check: BFS from the goal with the cells closed, stopping once every required cell is reached | Ring test first, then the search | Fell through to the search | **Every cell at once** (1×1; one Tarjan pass, 8 maps rotated) |
|---|---|---|---|---|---|
| random 35% 32×24, 1×1 | 337 (187) | 0.52 | 0.21 | 22% | 4.7 / 10.6 |
| random 35% 32×24, 2×2 | 106 (102) | 0.21 | 0.08 | 7% | |
| random 35% 64×64, 1×1 | 2,513 (397) | 4.82 | 2.73 | 47% | **48.6 / 59.3** |
| random 35% 64×64, 2×2 | 658 (248) | 4.18 | 3.99 | 66% | |
| random 35% 128×128, 1×1 | 10,055 (396) | 70.6 | 35.3 | 48% | 216.6 / 243.6 |
| random 35% 128×128, 2×2 | 2,860 (388) | 70.8 | 64.1 | 80% | |
| open 64×64, 1×1 | 4,096 (193) | 9.09 | 0.017 | 0% | 34.8 / 69.5 |
| serpentine 64×64, 1×1 | 2,206 (1,929) | 2.12 | 1.64 | 79% | 19.3 / 21.2 |

- **The ring test**: walk the 8 (or 12) cells around the footprint; if
  its open side neighbours all lie in one unbroken run of open cells,
  closing the footprint can't separate anything (they stay joined
  around it). It decides at once on open ground, where an early game
  spends its time; in mazes half the checks still need the search.
- **Every cell at once**: one depth-first pass from the goal (Tarjan's
  articulation points) finds, for each cell, whether removing it cuts off
  a part of the map holding a required cell. 49 µs at 64×64 against
  2,513 searches × 4.8 µs = 12 ms: ~250× faster. It works for single
  cells only (removing a 2×2 block isn't removing one vertex). All
  three methods agreed on every candidate.

**Decision:**
- `NavGrid::would_block(cells, required)`: the ring test, then the
  early-stopping 4-way search. For any footprint; the hover check costs
  at most ~70 µs at 128×128.
- `NavGrid::cut_cells(goal, required, &mut out)`: every single cell's
  answer in one pass, rebuilt each frame the building overlay shows
  (monsters move, so the required cells change).
- **Required cells are the game's to give**: the spawns, the cells
  monsters stand on (a tower can't shut one in), any other goal. A
  2×2-tower game whose towers sit on a 2×2 lattice uses a grid of that
  size and gets the one-pass map too.

---

## D144. Crowds chasing: the field, then kiln-physics' separation, moving along the spans

*2026-12-10, Phase 13b research.*

**Question:** "500 monsters path to the player around walls ... inside
the frame budget": what does a tick cost, and how do the monsters keep
from piling into one spot?

**Evidence** (module `crowd`: D140's 120 m level, 2 floors, spans from
kiln-physics at 0.4 m; 500 monsters 5–35 m from a standing player, 4
m/s, 600 ticks; a field within 45 m: 505 µs, 24,310 spans; µs a tick):

| Avoidance | Threads | Steer (look-ahead) | Avoid | Move (along spans, sliding) | Within 3 m after 10 s | Pairs overlapping > 10 cm | Mean distance |
|---|---|---|---|---|---|---|---|
| none | 1 | 6 | 0 | 3 | 500 | 43,213 | 1.2 m |
| **kiln-physics `separate`** (D120) | 1 | 12 | **68** | 5 | 163 | 1,481 | 3.9 m |
| kiln-physics `separate` | 8 | 12 | 68 | 6 | 163 | 1,481 | 3.9 m |
| ORCA (`dodgy` 0.3) | 1 | 15 | 439 | 4 | 32 | 2 | 9.3 m |

- **Separation makes a ring round the player** at 1/6.5 of ORCA's cost.
  ORCA's polite velocities jam the monsters in the doorways: only 32 of
  500 reach the player in 10 s. A chaser game wants the crowd to press
  in; ORCA suits people walking past each other.
- Same results on 1 and 8 threads (at 500 bodies `separate` stays on
  one thread, below its threshold).
- **Moving along the spans** (step to the neighbouring span, slide on
  x or z if blocked, the height is the span's) is 6–12 ns a monster.
  The capsule mover (D119) costs 3–6 µs a move; it stays for the
  player and anything that jumps.
- A field within 45 m costs ~0.5 ms; rebuilt only when the player
  enters another cell (every ~6 ticks at 4 m/s on 0.4 m cells), it is
  ~0.1 ms a tick on average. Monsters that can see the player go
  straight at them, so a field a few ticks old shows nowhere.

**Decision:**
- The frame's work for chasers: build the field when the goal's cell
  changes (on a job, beside other tick work, if the game wants);
  `steer` each monster (look-ahead, D142); add `Grid::separate`'s
  push; `NavGrid::step` moves it along the spans. The done-when's
  budget is met with room: ~0.2 ms a tick for 500.
- **Each monster's speed is its own** (a slow effect scales it); the
  field is the same for every speed. Flying things ignore the grid.
- No ORCA in the engine; `dodgy` is the measured option if a game
  needs polite crowds.

---

## D145. Determinism and the job pool for navigation

*2026-12-10, Phase 13b research.*

**Decision** (from D141–D144's runs):
- Searches use whole-number costs and a fixed neighbour order; ties
  resolve the same way on every machine. Line of sight, steering and
  moving use `+ − × ÷`, `sqrt` and `floor` only (D121).
- Several fields build in parallel, one per job (5.4× on 8 threads);
  steering and moving split into fixed-size chunks of monsters (D69).
  Results never depend on the thread count.
- Fields, grids and search scratch are values the game owns and
  snapshots as it likes; a field can always be rebuilt from the grid
  and its goal, so a snapshot may leave it out and rebuild on load.
- Nothing allocates per tick: the grid, fields, queues and A*'s scratch
  are sized at build time (`with_capacity`) and reused.
