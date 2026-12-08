# kiln: notes for Claude

A from-scratch 3D game engine in Rust, aiming to be production grade (and
maybe public one day). **Claude writes the code; the user directs.** The user
is a web developer who is new to Rust and game dev. Explain choices in plain
terms (web analogies help), don't assign them Rust homework, and give them
something they can run at the end of each phase.

## How we work

1. **Research before every phase.** Before writing a phase's code, find
   current best practice for it and benchmark every choice that affects
   speed *on this machine*. Write a scratch experiment in the session
   scratchpad, never in the repo. Then record each decision in
   `docs/DECISIONS.md` (numbered D1, D2, ...), with the evidence table,
   sources, and the decision itself. Only then build.
2. **Speed beats the user's own suggestions.** If an idea the user raises
   measures slower, say so with the numbers and take the fast path.
3. **Finish a phase properly:** tests (unit, randomized property tests where
   rules apply, an end-to-end test), a `cargo bench` suite with results
   recorded in DECISIONS, docs on every public item, `cargo fmt`, a clean
   `cargo clippy --workspace --all-targets`, a sandbox demo, and the phase's
   section in `docs/ROADMAP.md` rewritten as "done".
4. **Commit and push straight to `main`** when the user asks: no feature
   branches, no PRs. Detailed commit messages.

## Rules the code enforces (don't fight them)

- No `HashMap`/`HashSet` (clippy `disallowed_types`): use handles plus a
  `Vec`, precompute, hoist, or step incrementally (D1).
- No `f32::sin/cos/tan/sin_cos` (clippy `disallowed_methods`): use
  `kiln_math::{sin, cos, sin_cos, tan}`, which are bit-identical on every
  platform (D6).
- `unsafe` is denied. The only exceptions: `kiln-alloc` (Phase 3) and the
  single `rdtsc` line in `crates/trace/src/clock.rs` (D9). Each needs a
  `// SAFETY:` comment.
- `missing_docs` is on: document every public item.
- Plain `f32` maths in hot code: no SIMD intrinsics, no `mul_add`, no
  alignment tricks; `.cargo/config.toml` sets `target-cpu=native` (D2, D3).
- No allocation in per-frame code; reuse buffers via `&mut Vec` + `clear()`.
- Conventions: right-handed, +Y up, camera looks down -Z, column-major
  `Mat4`, reversed depth with an infinite far plane (D5), radians. API names
  follow `glam`.

## Commands

```
cargo test --workspace                          # everything (50 tests)
cargo clippy --workspace --all-targets
cargo bench -p kiln-math
cargo bench -p kiln-trace --features enabled
cargo run -p sandbox --release                  # writes sandbox.pftrace
```

To check a Perfetto export for real, download `trace_processor_shell` from
the `linux-amd64.zip` asset of the latest release at
<https://github.com/google/perfetto/releases> (v59.1 was used) into the
scratchpad, then run SQL against the trace (`select ... from slice`). An
earlier session's scratchpad copy won't exist any more.

## Where things are

- `docs/ROADMAP.md`: the phases, and which are done
- `docs/DECISIONS.md`: every decision with its evidence (D1–D14)
- `docs/ARCHITECTURE.md`: crate layers and ownership
- `docs/PERFORMANCE.md`: the speed rules
- Each crate's `src/lib.rs` doc comment describes that crate.

## Status and next step

**Done:** Phase 1 `kiln-math` and Phase 2 `kiln-trace`. ROADMAP.md is the
source of truth.

**Phase 3 research is done** (`docs/DECISIONS.md` D15–D19). **Next: build
Phase 3** to those decisions:
- `kiln-alloc`: `CountingAlloc` over mimalloc v3 (`mimalloc` feature, on by
  default; off = `System`). Per-thread counter slots (256, recycled at
  thread exit, slot 0 = atomic overflow), `stats()` snapshot, sampled peak
  (D15–D17). Forward `realloc` and `alloc_zeroed`.
- Optional `backtraces` feature: `backtrace::trace_unsynchronized` into a
  fixed table when armed, names resolved at report time (D18).
- `kiln-trace`: recycle a dead thread's buffers through its collector slot.
- Sandbox: persistent worker (`sync_channel` pair, `flush_thread()` after
  each job), alloc counts fed to `counter!` each frame. An end-to-end test
  asserts 0 allocations per frame in steady state (D19).
- Update `docs/ARCHITECTURE.md`: `kiln-alloc` now has outside crates
  (`mimalloc`, optional `backtrace`).

**Pending decisions:**
- Confirm with the user before building Phase 3: mimalloc adds a C
  dependency (D16). It was proposed and not yet answered. The fallback is
  glibc with the `mimalloc` feature off.
- Phase 4 picks the renderer: `softbuffer` CPU pixels, `wgpu`, or raw Vulkan
  (D14). The user wants production grade, probably GPU. The dev GPU (RTX
  5070 Ti) is reachable in WSL2 only through D3D12: OpenGL works, but Vulkan
  falls back to the CPU. Native Windows builds may be needed for GPU work.
- A license, if kiln goes public. The Rust norm is MIT OR Apache-2.0. Ask
  the user; crates stay `publish = false` until then.
- Re-enable the `unused_dependencies` lint at Phase 7 (see root
  `Cargo.toml`).
