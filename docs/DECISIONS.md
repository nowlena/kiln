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
- **Not verified yet:** the workflow itself has not run (it runs on the
  first push). GitHub's machines are shared, so the timing-based tests may
  need wider margins there.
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
