# Rust primer for this project (from a web-dev background)

This doesn't replace the Book (<https://doc.rust-lang.org/book/>). It maps
Rust onto things you already know and covers the parts that matter most
for this engine.

## Web dev → Rust

| You know | Rust equivalent | Notes |
|---|---|---|
| npm package | crate | A library or program |
| `package.json` | `Cargo.toml` | Name, version, dependencies, features |
| `package-lock.json` | `Cargo.lock` | Exact versions; commit it for programs |
| npm registry | crates.io | Docs for every crate at docs.rs |
| npm/pnpm workspace monorepo | Cargo workspace | The root `Cargo.toml` here |
| `npm install x` | `cargo add x` | `-p crate-name` picks which crate gets it |
| `node_modules` + `dist` | `target/` | Build output and cache; safe to delete |
| `tsc --noEmit` | `cargo check` | Type-check only, fast |
| `npm run build` | `cargo build` (`--release` for speed) | |
| `npm start` | `cargo run -p sandbox` | |
| Jest / Vitest | `cargo test` | Tests live next to the code |
| ESLint | `cargo clippy` | |
| Prettier | `cargo fmt` | |
| `import { x } from './y'` | `mod y; use y::x;` | |
| `export` | `pub` | Everything is private by default |
| `null` / `undefined` | `Option<T>`: `Some(x)` or `None` | The compiler makes you handle `None` |
| `throw` / `try…catch` | `Result<T, E>` and `?` | Errors are return values, not exceptions |
| TypeScript interface | trait | Types opt in with `impl Trait for Type` |
| Garbage collector | ownership | Memory is freed when its owner goes out of scope, at a known moment |

## The cargo commands you'll use daily

```sh
cargo check                       # fast: does it compile?
cargo run -p sandbox              # build and run (debug)
cargo run -p sandbox --release    # build and run (fast): use for any timing
cargo test --workspace            # all tests
cargo test -p kiln-math          # one crate's tests
cargo clippy --workspace          # lints
cargo fmt                         # format all code
cargo doc --open                  # browse docs for your crates and dependencies
cargo add -p kiln-platform winit # add a dependency to one crate
```

## Ownership in one page

JavaScript lets any number of variables point to the same object, and a
garbage collector frees it later. Rust instead gives every value **one
owner**. When the owner goes out of scope the value is freed, right there,
with no GC pause. That's a big part of why Rust suits games.

```rust
let a = vec![1, 2, 3];
let b = a;            // ownership MOVES to b
println!("{:?}", a);  // compile error: a no longer owns anything
```

To use a value without taking it, you **borrow** it:

```rust
fn sum(v: &Vec<i32>) -> i32 { v.iter().sum() } // & = shared borrow (read-only)
fn push_one(v: &mut Vec<i32>) { v.push(1); }     // &mut = exclusive borrow (can modify)
```

**The borrowing rule:** at any moment you can have *either* any number of
`&` borrows *or* exactly one `&mut` borrow, never both. This is how Rust
prevents data races and "modified while iterating" bugs at compile time.

**`Copy` types** (numbers, `bool`, and small structs marked `#[derive(Copy)]`
like `Vec2`) are copied instead of moved, so the rule above rarely bites
them. Make small math types `Copy`.

## Types you'll see constantly

| Owned (allocates, can grow) | Borrowed view (no allocation) |
|---|---|
| `String` | `&str` |
| `Vec<T>` | `&[T]` (read) / `&mut [T]` (write) |
| `Box<T>` | `&T` / `&mut T` |

Functions should usually **take the borrowed form** (`&str`, `&[T]`) and
only take the owned form when they need to keep the data. A pixel buffer is
passed as `&mut [u32]`: the function can write any pixel, but can't resize
or free the buffer.

## Structs, methods, and `self`

```rust
pub struct Paddle { pub pos: Vec2, speed: f32 }

impl Paddle {
    pub fn new(pos: Vec2) -> Self { Self { pos, speed: 200.0 } } // constructor by convention
    pub fn top(&self) -> f32 { self.pos.y }          // &self: read
    pub fn nudge(&mut self, dy: f32) { self.pos.y += dy } // &mut self: modify
    pub fn into_pos(self) -> Vec2 { self.pos }       // self: consumes the paddle
}
```

## Enums and `match`

Rust enums can carry data, like TypeScript tagged unions, and `match` must
handle every case:

```rust
enum DebugShape { Line(Vec2, Vec2), Rect(Rect), Text(&'static str, Vec2) }

match shape {
    DebugShape::Line(a, b) => draw_line(a, b),
    DebugShape::Rect(r) => draw_rect(r),
    DebugShape::Text(s, at) => draw_text(s, at),
} // forget a case and it won't compile
```

## Errors: `Result`, `?`, `unwrap`

```rust
fn load(path: &str) -> Result<Vec<u8>, std::io::Error> {
    let bytes = std::fs::read(path)?; // on error, return it to the caller right here
    Ok(bytes)
}
```
- `?` is like `await` for errors: unwrap the success value or return the error.
- `.unwrap()` crashes on error. Use `.expect("why this can't fail")` for
  things that truly can't fail, and in tests.
- In this engine, startup code returns `Result`. Per-frame code doesn't fail.

## Traits and generics

A trait is a set of methods a type promises to have, much like a TypeScript
interface, except types opt in explicitly:

```rust
pub trait Game {
    fn update(&mut self, ctx: &mut UpdateCtx);
    fn render(&mut self, ctx: &mut RenderCtx);
}

struct Pong { /* ... */ }
impl Game for Pong { /* ... */ }

pub fn run<G: Game>(game: G) { /* compiled specially for Pong: fast */ }
pub fn run_dyn(game: Box<dyn Game>) { /* one version, indirect calls: flexible */ }
```

## Lifetimes, briefly

`'a` in `&'a T` names *how long a borrow lasts*. The compiler infers most
of them. You'll write them mainly when a struct holds a reference:

```rust
pub struct UpdateCtx<'a> { pub input: &'a InputState }
```
That reads: "an `UpdateCtx` can't outlive the `InputState` it points to."

**Project rule:** only short-lived context structs hold references. Long-lived
data (game objects, the world) never does. It stores owned data, or indices.

## Borrow-checker fights you'll hit in games, and the fixes

**1. "Cannot borrow `self` as mutable more than once."** You call a
`&mut self` method while holding a borrow of one of `self`'s fields.
Fix: borrow the fields directly, since Rust tracks separate fields
separately:
```rust
let Self { framebuffer, debug, .. } = self; // two independent &mut borrows
debug.draw(framebuffer);
```

**2. "I need two entities from the same `Vec` mutably" (collisions).**
Fix: `split_at_mut`, or work in two passes: compute changes while reading,
then apply them while writing.
```rust
let (left, right) = balls.split_at_mut(j); // left[i] and right[0] are both &mut
```

**3. "I want the enemy to keep a pointer to the player."**
Fix: store the player's **index** (or a handle). Look it up when needed.
This is how almost every Rust game engine works, and it also makes data
easy to save, copy and replay.

**4. "Just clone it."** Cloning makes the error go away but costs a copy,
and usually means the data has the wrong owner. Ask "who should own this?"
first.

## Modules and files

```
crates/math/src/
  lib.rs     ← mod vec2; mod rect; pub use vec2::Vec2; pub use rect::Rect;
  vec2.rs
  rect.rs
```
`mod vec2;` means "there's a file `vec2.rs`; include it". `pub use`
re-exports, so users write `kiln_math::Vec2` instead of
`kiln_math::vec2::Vec2`.

## Tests

```rust
#[cfg(test)]           // only compiled when running tests
mod tests {
    use super::*;
    #[test]
    fn rects_overlap() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert!(a.overlaps(Rect::new(5.0, 5.0, 10.0, 10.0)));
    }
}
```

## Reading compiler errors

Rust's errors are long because they are trying to help. Read the whole
message, especially the `help:` lines, which often contain the fix. For any
error code, `rustc --explain E0502` prints a full explanation with examples.

## Learning resources

- *The Rust Programming Language* (the Book): <https://doc.rust-lang.org/book/>
- Rustlings exercises: <https://github.com/rust-lang/rustlings>
- *Rust by Example*: <https://doc.rust-lang.org/rust-by-example/>
- Standard library docs: <https://doc.rust-lang.org/std/>. Search is good,
  and every type's page lists all its methods.
- *Game Programming Patterns* by Robert Nystrom:
  <https://gameprogrammingpatterns.com>. Not Rust-specific, but full of
  engine ideas.
