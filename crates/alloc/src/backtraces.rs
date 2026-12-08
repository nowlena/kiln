//! "Who allocated?": the call stack of every allocation, while armed.
//!
//! Needs the `backtraces` feature, and [`CountingAlloc`](crate::CountingAlloc)
//! installed as the global allocator.
//!
//! ```no_run
//! # fn one_frame() {}
//! kiln_alloc::backtraces::arm();
//! one_frame();                         // the code you suspect
//! kiln_alloc::backtraces::disarm();
//! print!("{}", kiln_alloc::backtraces::report());
//! ```
//!
//! prints each distinct call stack that allocated, with how many times and
//! how many bytes, most frequent first:
//!
//! ```text
//! 1 call stack allocated while armed
//!   300 allocations, 120000 bytes
//!     alloc::raw_vec::RawVec<T,A>::grow_one    raw_vec.rs:552
//!     sandbox::update                          games/sandbox/src/main.rs:88
//!     sandbox::main                            games/sandbox/src/main.rs:40
//! ```
//!
//! ## How it works (docs/DECISIONS.md D18)
//! While armed, each allocation and reallocation records its raw return
//! addresses (up to [`MAX_DEPTH`]) with the `backtrace` crate's
//! `trace_unsynchronized`, which takes no lock and doesn't allocate: about
//! 1.1 µs per allocation. Identical stacks share one entry in a fixed table
//! of [`MAX_STACKS`]. Turning addresses into names allocates a lot, so it
//! happens only in [`report`], never inside the allocator. Disarmed, the
//! feature costs one flag check per allocation (+0.1 ns).

use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::cell::Cell;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Return addresses kept per call stack (innermost first).
pub const MAX_DEPTH: usize = 24;
/// Distinct call stacks kept. Allocations from further stacks are counted in
/// [`Report::missed`].
pub const MAX_STACKS: usize = 128;

static ARMED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Set while this thread is capturing or reporting, so allocations made
    /// meanwhile aren't captured (that would recurse).
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy)]
struct Stack {
    frames: [usize; MAX_DEPTH],
    len: usize,
    count: u64,
    bytes: u64,
}

struct Table {
    stacks: [Stack; MAX_STACKS],
    len: usize,
    missed: u64,
}

impl Table {
    #[allow(
        clippy::large_stack_arrays,
        reason = "only initializes the static TABLE; never built on the stack"
    )]
    const EMPTY: Table = Table {
        stacks: [Stack {
            frames: [0; MAX_DEPTH],
            len: 0,
            count: 0,
            bytes: 0,
        }; MAX_STACKS],
        len: 0,
        missed: 0,
    };

    /// Counts one allocation of `bytes` from the stack `frames`. Never
    /// allocates.
    fn add(&mut self, frames: &[usize], bytes: u64) {
        let used = &mut self.stacks[..self.len];
        if let Some(s) = used.iter_mut().find(|s| &s.frames[..s.len] == frames) {
            s.count += 1;
            s.bytes += bytes;
        } else if self.len < MAX_STACKS {
            let s = &mut self.stacks[self.len];
            s.frames[..frames.len()].copy_from_slice(frames);
            s.len = frames.len();
            s.count = 1;
            s.bytes = bytes;
            self.len += 1;
        } else {
            self.missed += 1;
        }
    }
}

/// A plain `Mutex` (a futex on Linux): it never allocates, and nothing
/// inside the lock allocates, so taking it inside the allocator is safe.
static TABLE: Mutex<Table> = Mutex::new(Table::EMPTY);

fn table() -> MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts recording the call stack of every allocation, on every thread.
/// Each one then costs about 1.1 µs, so arm it only while hunting.
pub fn arm() {
    ARMED.store(true, Relaxed);
}

/// Stops recording. What was recorded is kept until [`clear`].
pub fn disarm() {
    ARMED.store(false, Relaxed);
}

/// Whether allocations are being recorded.
#[must_use]
pub fn is_armed() -> bool {
    ARMED.load(Relaxed)
}

/// Forgets everything recorded so far.
pub fn clear() {
    let mut t = table();
    t.len = 0;
    t.missed = 0;
}

/// Called by the allocator after each allocation or reallocation.
#[inline(always)]
pub(crate) fn on_alloc(bytes: usize) {
    if ARMED.load(Relaxed) {
        capture(bytes as u64);
    }
}

#[cold]
#[inline(never)]
fn capture(bytes: u64) {
    // Skip if this thread is already capturing or reporting.
    let Ok(false) = BUSY.try_with(|b| b.replace(true)) else {
        return;
    };
    let mut frames = [0usize; MAX_DEPTH];
    let mut len = 0;
    // SAFETY: `trace_unsynchronized` is `unsafe` only because it skips the
    // `backtrace` crate's global lock, and the platform unwinder underneath
    // might not be safe to call from two threads at once. The unwinders it
    // uses on our targets are thread-safe: libgcc's `_Unwind_Backtrace` on
    // Linux, `RtlVirtualUnwind` on 64-bit Windows. Calls on the same thread
    // can't nest, thanks to `BUSY`. The callback only writes into `frames`
    // and stops before it is full, so it can't panic. Taking that global lock
    // instead could deadlock if a panic on this thread were already
    // capturing (D18).
    unsafe {
        backtrace::trace_unsynchronized(|f| {
            frames[len] = f.ip().addr();
            len += 1;
            len < MAX_DEPTH
        });
    }
    table().add(&frames[..len], bytes);
    let _ = BUSY.try_with(|b| b.set(false));
}

/// What [`report`] returns. Its `Display` prints a readable summary.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Each distinct call stack that allocated, most allocations first.
    pub sites: Vec<CallSite>,
    /// Allocations not recorded because the table of [`MAX_STACKS`] stacks
    /// was full.
    pub missed: u64,
}

/// One call stack that allocated while armed.
#[derive(Clone, Debug, Default)]
pub struct CallSite {
    /// Allocations and reallocations made from this stack.
    pub count: u64,
    /// Bytes they asked for (for a reallocation, the new size).
    pub bytes: u64,
    /// The stack, innermost first, without the allocator's own frames or
    /// the runtime frames below `main`.
    pub frames: Vec<Frame>,
}

/// One function in a [`CallSite`]'s stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// The function's name, such as `sandbox::update`.
    pub function: String,
    /// Source file, if the binary has debug info for it.
    pub file: Option<String>,
    /// Line number in `file`.
    pub line: Option<u32>,
}

/// Every heap allocation reaches the global allocator through one of these
/// shims; the frames above them (innermost) are the allocator's own.
const SHIMS: &[&str] = &["__rust_alloc", "__rust_realloc"];

/// When the allocator was called directly, not through a shim: leading
/// frames that still belong to it. (Release builds name inlined frames
/// without their module path, which is why the shims are tried first.)
const ALLOCATOR_FRAMES: &[&str] = &["backtrace::", "kiln_alloc::", "<kiln_alloc::"];

/// Marks the frame where a thread's own code starts (std and the test
/// harness both use a function of this name); everything below is runtime.
const BOTTOM_FRAME: &str = "__rust_begin_short_backtrace";

/// Resolves everything recorded so far into names, files and lines.
///
/// Allocates (a lot) and takes milliseconds the first time, while it reads
/// the binary's debug info. Allocations it makes itself are not recorded.
#[must_use]
pub fn report() -> Report {
    let was_busy = BUSY.with(|b| b.replace(true));
    let mut stacks: Vec<Stack> = Vec::with_capacity(MAX_STACKS);
    let missed = {
        let t = table();
        stacks.extend_from_slice(&t.stacks[..t.len]);
        t.missed
    };
    stacks.sort_by_key(|s| std::cmp::Reverse(s.count));
    let sites = stacks
        .iter()
        .map(|s| CallSite {
            count: s.count,
            bytes: s.bytes,
            frames: resolve(&s.frames[..s.len]),
        })
        .collect();
    BUSY.with(|b| b.set(was_busy));
    Report { sites, missed }
}

/// Turns return addresses into frames, trimming the allocator's frames at
/// the top and the runtime's at the bottom.
fn resolve(addresses: &[usize]) -> Vec<Frame> {
    let mut frames = Vec::new();
    for &a in addresses {
        // An inlined call resolves to several functions at one address.
        backtrace::resolve(core::ptr::without_provenance_mut(a), |sym| {
            frames.push(Frame {
                function: sym
                    .name()
                    .map_or_else(|| format!("{a:#x}"), |n| format!("{n:#}")),
                file: sym.filename().map(|f| f.display().to_string()),
                line: sym.lineno(),
            });
        });
    }
    let top = match frames
        .iter()
        .rposition(|f| SHIMS.iter().any(|s| f.function.contains(s)))
    {
        Some(shim) => shim + 1,
        None => frames
            .iter()
            .position(|f| !ALLOCATOR_FRAMES.iter().any(|p| f.function.starts_with(p)))
            .unwrap_or(frames.len()),
    };
    let bottom = frames
        .iter()
        .position(|f| f.function.contains(BOTTOM_FRAME))
        .unwrap_or(frames.len())
        .max(top);
    frames.truncate(bottom);
    frames.drain(..top);
    frames
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.sites.len();
        let s = if n == 1 { "" } else { "s" };
        writeln!(f, "{n} call stack{s} allocated while armed")?;
        if self.missed > 0 {
            writeln!(
                f,
                "  ({} more allocations not recorded: over {MAX_STACKS} distinct stacks)",
                self.missed
            )?;
        }
        for site in &self.sites {
            writeln!(f, "  {} allocations, {} bytes", site.count, site.bytes)?;
            // Of each run of standard-library frames (inside `Vec`,
            // thread-locals, ...), show only the outermost: the call your
            // code made. Drop the runtime's frames below `main`.
            let frames = &site.frames;
            let mut shown = 0;
            for (i, fr) in frames.iter().enumerate() {
                let next_is_own = frames.get(i + 1).is_some_and(|n| !is_std_library(n));
                if !is_std_library(fr) || next_is_own {
                    write_frame(f, fr)?;
                    shown += 1;
                }
            }
            // All standard library (std's own thread setup, say): show where
            // it started.
            if let (0, Some(last)) = (shown, frames.last()) {
                write_frame(f, last)?;
            }
        }
        Ok(())
    }
}

fn write_frame(f: &mut fmt::Formatter<'_>, fr: &Frame) -> fmt::Result {
    write!(f, "    {:<40}", WithoutGenerics(&fr.function))?;
    if let Some(file) = &fr.file {
        write!(f, " {}", short_path(file))?;
        if let Some(line) = fr.line {
            write!(f, ":{line}")?;
        }
    }
    writeln!(f)
}

/// Displays a function name without its generic arguments, which can run to
/// hundreds of characters: `try_with<RefCell<Local>, ...>` becomes
/// `try_with`. Qualified paths like `<Vec<u8>>::push` are kept whole.
struct WithoutGenerics<'a>(&'a str);

impl fmt::Display for WithoutGenerics<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::with_capacity(self.0.len());
        let mut depth = 0usize;
        let mut prev = ' ';
        for c in self.0.chars() {
            match c {
                // `<` right after a name (or `{closure#0}`) opens generic
                // arguments; anywhere else it opens a qualified path.
                '<' if depth > 0 || prev.is_alphanumeric() || prev == '_' || prev == '}' => {
                    depth += 1;
                }
                // `->` inside `fn() -> T` isn't a closing bracket.
                '>' if depth > 0 && prev != '-' => depth -= 1,
                _ if depth > 0 => {}
                _ => out.push(c),
            }
            prev = c;
        }
        f.pad(&out)
    }
}

/// Whether a frame is inside Rust's standard library (by its source path).
fn is_std_library(fr: &Frame) -> bool {
    fr.file.as_deref().is_none_or(|p| p.contains("/library/"))
}

/// A path short enough to read: `library/...` for the standard library,
/// `crate-1.2.3/...` for outside crates, and relative to the current
/// directory for the project's own files.
fn short_path(path: &str) -> &str {
    if let Some(i) = path.find("/library/") {
        return &path[i + 1..];
    }
    // ~/.cargo/registry/src/<index>/<crate-version>/...
    if let Some(i) = path.find("/registry/src/") {
        let rest = &path[i + "/registry/src/".len()..];
        return rest.find('/').map_or(rest, |j| &rest[j + 1..]);
    }
    std::env::current_dir()
        .ok()
        .and_then(|d| d.to_str().and_then(|d| path.strip_prefix(d)))
        .map_or(path, |p| p.trim_start_matches('/'))
}
