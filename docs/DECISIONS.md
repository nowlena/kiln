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

*2026-12-07, after Phase 2.*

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

*Phase 3 research.*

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

*Phase 3 research.*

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
