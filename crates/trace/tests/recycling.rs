//! A thread that exits leaves its recording buffers (about 1 MB) in its
//! slot, and the next thread to take the slot reuses them
//! (docs/DECISIONS.md D19). Checked by counting allocations: without
//! recycling, each short-lived thread below would allocate over 1 MB.

use kiln_trace::zone;

#[global_allocator]
static GLOBAL: kiln_alloc::CountingAlloc = kiln_alloc::CountingAlloc;

const THREADS: u64 = 100;

fn short_lived_worker() {
    std::thread::Builder::new()
        .name("worker".into())
        .spawn(|| {
            zone!("work");
        })
        .unwrap()
        .join()
        .unwrap();
}

fn main() {
    // The first worker allocates the slot's history and buffers.
    short_lived_worker();
    kiln_trace::end_frame();

    let before = kiln_alloc::stats();
    for _ in 0..THREADS {
        short_lived_worker();
        kiln_trace::end_frame();
    }
    let d = kiln_alloc::stats().since(before);
    let per_thread = d.bytes_allocated / THREADS;
    // What's left is std's own thread machinery: a few hundred bytes.
    assert!(
        per_thread < 16 * 1024,
        "{per_thread} bytes allocated per short-lived thread: buffers not recycled"
    );
    println!("recycling: ok ({per_thread} bytes allocated per short-lived thread)");
}
