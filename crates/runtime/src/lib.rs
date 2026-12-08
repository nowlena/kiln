//! # kiln-runtime (Phase 6, the main loop and the glue)
//!
//! Connects every other crate and runs the frame. A game implements the
//! `Game` trait and calls `kiln::run(config, my_game)`.
//!
//! ## What goes here
//! - `trait Game { fn update(&mut self, ctx: &mut UpdateCtx); fn render(&mut self, ctx: &mut RenderCtx); }`
//!   The engine calls it as `dyn Game`, so the loop here isn't recompiled
//!   inside every game on every edit (docs/DECISIONS.md D28).
//! - Fixed-timestep loop: the simulation always steps by exactly 1/60 s, no
//!   matter how fast frames are drawn. This makes physics stable and replays
//!   exact. Read "Fix Your Timestep!" by Glenn Fiedler.
//! - Per frame: zones around update/render/overlay/present; push alloc stats
//!   into trace counters; end the trace frame.
//! - Debug controls (Phase 8): F1 overlay, F5 record, F6 replay, F9 pause,
//!   F10 step one tick, F12 export a Perfetto trace.
//!
//! ## Ownership model
//! The runtime owns the input state, the debug queue and the game.
//! It lends them out as `&mut` inside context structs for the length of one
//! call. No `Rc<RefCell<_>>`, no globals except the tracer and the allocator.
//!
//! Start with `docs/ROADMAP.md`, Phase 6.
