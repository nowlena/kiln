//! # kiln-trace (Phase 2, observability core)
//!
//! Every other crate uses this one to report where time goes. It is built
//! before any pixels are drawn, so everything after it is measured from its
//! first line.
//!
//! ## What goes here
//! - **Frame stats:** a ring buffer of the last N frame times, plus p50 / p99
//!   / worst. Not average FPS: averages hide stutter.
//! - **Zones:** `zone!("physics");` records how long the rest of the current
//!   block takes. It works by returning a guard whose `Drop` records the end.
//! - **Counters:** named per-frame numbers (`allocs`, `entities`, `draw_calls`).
//! - **Export:** write recorded frames as Chrome Trace JSON. Open the file in
//!   <https://ui.perfetto.dev> to see a full timeline. No library needed.
//!
//! ## The `enabled` feature
//! With it off, `zone!` expands to nothing, so tracing costs zero in a
//! shipping build. The `kiln` crate turns it on by default.
//!
//! ## Performance rules for this crate
//! - All storage is allocated once at startup. Recording never allocates.
//! - Zone names are `&'static str` (string literals), interned to a small id.
//! - A recorded zone should be about 12 bytes. Assert it with
//!   `const _: () = assert!(size_of::<ZoneEvent>() == 12);`.
//!
//! Start with `docs/ROADMAP.md`, Phase 2.
