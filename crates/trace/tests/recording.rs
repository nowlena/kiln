//! End-to-end: record zones and counters on two threads across frames, read
//! them back, and export a Perfetto trace that decodes correctly.
//!
//! One test function, because the tracer is global to the process and the
//! steps depend on each other.

use kiln_trace::{CounterView, ZoneView, counter, zone};
use std::time::Duration;

fn spin(d: Duration) {
    #[allow(clippy::disallowed_methods, reason = "a test times itself")]
    let t = std::time::Instant::now();
    while t.elapsed() < d {
        std::hint::spin_loop();
    }
}

#[test]
fn record_read_back_and_export() {
    kiln_trace::set_thread_name("main");

    // --- Frame 1: nested zones and a counter.
    {
        zone!("outer");
        spin(Duration::from_millis(2));
        {
            zone!("inner");
            spin(Duration::from_millis(1));
        }
        counter!("things", 7u32);
    }
    kiln_trace::end_frame();

    let mut zones: Vec<ZoneView> = Vec::new();
    kiln_trace::last_frame_zones(&mut zones);
    // In the order they ended (D52: no sort): the inner zone first.
    let names: Vec<(&str, u8)> = zones.iter().map(|z| (z.name, z.depth)).collect();
    assert_eq!(names, [("inner", 1), ("outer", 0)]);
    let (inner, outer) = (zones[0], zones[1]);
    // The spins are timed by the OS clock and the zones by the calibrated
    // tick counter, which agree to about 0.01%, so "at least 1 ms" needs a
    // margin: without one this failed 17 runs in 30 on Windows (D23).
    assert!(
        outer.dur_ns >= 2_970_000 && outer.dur_ns < 50_000_000,
        "outer {} ns",
        outer.dur_ns
    );
    assert!(inner.dur_ns >= 990_000 && inner.dur_ns < outer.dur_ns);
    assert!(inner.start_ns >= outer.start_ns);
    assert!(inner.start_ns + inner.dur_ns <= outer.start_ns + outer.dur_ns);

    let mut counters: Vec<CounterView> = Vec::new();
    kiln_trace::last_frame_counters(&mut counters);
    assert_eq!(
        counters,
        [CounterView {
            name: "things",
            value: 7.0
        }]
    );

    // --- Frame 2: a worker thread records too.
    std::thread::scope(|s| {
        let worker = s.spawn(|| {
            kiln_trace::set_thread_name("worker");
            zone!("work");
            spin(Duration::from_millis(1));
        });
        // The worker flushes when it exits; main does some work meanwhile.
        {
            zone!("main work");
            spin(Duration::from_millis(1));
        }
        // Join by hand: a scope only waits for its threads' closures to
        // return, not for the threads to finish exiting, and the exit is
        // what flushes. Left to the scope, the worker's zone landed in the
        // next frame about one run in eight.
        worker.join().unwrap();
    });
    kiln_trace::end_frame();
    kiln_trace::last_frame_zones(&mut zones);
    let mut names: Vec<&str> = zones.iter().map(|z| z.name).collect();
    names.sort_unstable();
    assert_eq!(names, ["main work", "work"]);
    assert_ne!(zones[0].thread, zones[1].thread);

    // --- Short-lived threads with the same name reuse one slot (and one
    // timeline row) instead of piling up.
    for _ in 0..50 {
        std::thread::scope(|s| {
            // Joined by hand for the same reason: the slot is only free
            // for the next thread once this one has fully exited.
            s.spawn(|| {
                kiln_trace::set_thread_name("worker");
                zone!("work");
            })
            .join()
            .unwrap();
        });
    }
    kiln_trace::end_frame();
    kiln_trace::last_frame_zones(&mut zones);
    assert_eq!(zones.len(), 50);
    assert!(
        zones.iter().all(|z| z.thread == zones[0].thread),
        "worker slot not reused"
    );

    // --- More frames of known length, for the statistics: 2 ms each, the
    // second half of it reported as a wait (as the platform reports vsync).
    for i in 0..20 {
        spin(Duration::from_millis(1));
        let t = kiln_trace::now();
        spin(Duration::from_millis(1));
        kiln_trace::add_wait(kiln_trace::now() - t);
        kiln_trace::add_gpu_frame(0.25 + i as f32 * 0.01);
        kiln_trace::end_frame();
    }
    let stats = kiln_trace::frame_stats();
    assert_eq!(stats.frames, 23);
    assert!(stats.p50_ms >= 1.9 && stats.p50_ms < 6.0, "{stats:?}");
    assert!(stats.worst_ms >= stats.p99_ms && stats.p99_ms >= stats.p50_ms);
    // CPU time is the frame without its wait.
    assert!(
        stats.cpu.p50_ms >= 0.9 && stats.cpu.p50_ms < stats.p50_ms - 0.9,
        "{stats:?}"
    );
    assert_eq!(stats.gpu_frames, 20);
    assert!((stats.gpu.p50_ms - 0.34).abs() < 0.011, "{stats:?}");
    assert!((stats.gpu.worst_ms - 0.44).abs() < 1e-3, "{stats:?}");
    assert_eq!(stats.dropped_zones, 0);
    assert_eq!(stats.dropped_counters, 0);
    let last = kiln_trace::last_frame().unwrap();
    assert_eq!(last.index, 22);
    assert!(
        last.wait_ns >= 990_000 && last.cpu_ns() >= 990_000,
        "{last:?}"
    );

    // --- GPU work, as the renderer reports it: spans in trace ticks.
    let rate = kiln_trace::ns_per_tick();
    assert!(rate > 0.0 && rate < 100.0, "ns per tick {rate}");
    let t = kiln_trace::now();
    let us = (1_000.0 / rate) as u64;
    kiln_trace::gpu_zone("gpu scene", t, t + 50 * us);
    kiln_trace::gpu_zone("gpu overlay", t + 50 * us, t + 60 * us);
    // The audio callback's runs, as kiln-audio reports them (D129).
    kiln_trace::audio_zone("audio mix", t, t + 20 * us);

    // --- Export, then decode the protobuf and check its contents.
    let mut bytes = Vec::new();
    kiln_trace::write_perfetto(&mut bytes).unwrap();
    // A snapshot (D54) encodes to the same bytes, wherever it is encoded,
    // and refilling it reuses its memory.
    let mut snapshot = kiln_trace::TraceSnapshot::new();
    kiln_trace::snapshot_into(&mut snapshot);
    let copied = std::thread::spawn(move || {
        let mut out = Vec::new();
        snapshot.encode_perfetto(&mut out);
        (out, snapshot)
    });
    let (encoded, mut snapshot) = copied.join().unwrap();
    assert_eq!(encoded, bytes);
    assert_eq!((snapshot.zones(), snapshot.frames()), (4 + 50, 23));
    kiln_trace::snapshot_into(&mut snapshot);
    assert_eq!(snapshot.zones(), 4 + 50);
    let summary = decode(&bytes);
    assert_eq!(summary.slice_begins, summary.slice_ends);
    // 4 zones (outer, inner, main work, work), 50 more "work", 23 frames,
    // 2 GPU zones, 1 audio zone.
    assert_eq!(summary.slice_begins, 4 + 50 + 23 + 2 + 1);
    assert_eq!(summary.counters, 1);
    for n in ["outer", "inner", "work", "main work", "things"] {
        assert!(summary.strings.iter().any(|s| s == n), "missing name {n}");
    }
    for n in [
        "main",
        "worker",
        "frames",
        "GPU",
        "gpu scene",
        "gpu overlay",
        "audio",
        "audio mix",
    ] {
        assert!(summary.strings.iter().any(|s| s == n), "missing track {n}");
    }
    assert!(summary.timestamps_sorted);

    // --- R19: counter samples past a thread's buffer are counted.
    std::thread::spawn(|| {
        for i in 0..(1 << 12) + 3 {
            counter!("flood", i);
        }
        kiln_trace::flush_thread();
    })
    .join()
    .unwrap();
    assert_eq!(kiln_trace::frame_stats().dropped_counters, 3);
}

// ---- A tiny protobuf reader, just enough to check the export.

#[derive(Default)]
struct Summary {
    slice_begins: usize,
    slice_ends: usize,
    counters: usize,
    strings: Vec<String>,
    timestamps_sorted: bool,
}

fn varint(b: &[u8], i: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let byte = b[*i];
        *i += 1;
        v |= u64::from(byte & 0x7F) << shift;
        if byte < 0x80 {
            return v;
        }
        shift += 7;
    }
}

/// Calls `f(field, wire_type, varint_value, bytes)` for each field of a
/// message.
fn fields(b: &[u8], mut f: impl FnMut(u64, u64, u64, &[u8])) {
    let mut i = 0;
    while i < b.len() {
        let key = varint(b, &mut i);
        let (field, wire) = (key >> 3, key & 7);
        match wire {
            0 => {
                let v = varint(b, &mut i);
                f(field, wire, v, &[]);
            }
            1 => {
                f(field, wire, 0, &b[i..i + 8]);
                i += 8;
            }
            2 => {
                let len = varint(b, &mut i) as usize;
                f(field, wire, 0, &b[i..i + len]);
                i += len;
            }
            other => panic!("unexpected wire type {other}"),
        }
    }
}

fn decode(trace: &[u8]) -> Summary {
    let mut s = Summary {
        timestamps_sorted: true,
        ..Summary::default()
    };
    let mut last_ts = 0;
    fields(trace, |field, _, _, packet| {
        assert_eq!(field, 1, "top level must be Trace.packet");
        fields(packet, |pf, _, v, data| match pf {
            8 => {
                s.timestamps_sorted &= v >= last_ts;
                last_ts = v;
            }
            11 => fields(data, |ef, _, v, _| {
                if ef == 9 {
                    match v {
                        1 => s.slice_begins += 1,
                        2 => s.slice_ends += 1,
                        4 => s.counters += 1,
                        _ => {}
                    }
                }
            }),
            // TrackDescriptor / InternedData: collect every string inside.
            60 | 12 => collect_strings(data, &mut s.strings),
            _ => {}
        });
    });
    s
}

fn collect_strings(msg: &[u8], out: &mut Vec<String>) {
    fields(msg, |_, wire, _, data| {
        if wire == 2 {
            match std::str::from_utf8(data) {
                Ok(text) if !text.is_empty() && text.bytes().all(|c| (0x20..0x7F).contains(&c)) => {
                    out.push(text.to_owned());
                }
                _ => collect_strings(data, out),
            }
        }
    });
}
