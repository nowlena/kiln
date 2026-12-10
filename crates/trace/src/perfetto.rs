//! Export to Perfetto's native trace format (protobuf `TrackEvent`s), written
//! by hand: protobuf's wire format is simple enough that no library is
//! needed.
//!
//! Why this format and not Chrome JSON: Perfetto treats JSON as legacy,
//! supported "best effort", and recommends this one. For the same capture it
//! was half the size and twice as fast to write, with exact nanosecond
//! timestamps (docs/DECISIONS.md, D12). Field numbers come from Perfetto's
//! `protos/perfetto/trace/*.proto`; the output was checked with Perfetto's own
//! `trace_processor` (v59.1).
//!
//! Open the file at <https://ui.perfetto.dev>.

use crate::TraceSnapshot;

// Field numbers (see the module docs).
mod field {
    pub const TRACE_PACKET: u32 = 1; // Trace.packet
    // TracePacket
    pub const TIMESTAMP: u32 = 8;
    pub const SEQUENCE_ID: u32 = 10; // trusted_packet_sequence_id
    pub const TRACK_EVENT: u32 = 11;
    pub const INTERNED_DATA: u32 = 12;
    pub const SEQUENCE_FLAGS: u32 = 13;
    pub const TRACK_DESCRIPTOR: u32 = 60;
    // TrackEvent
    pub const TYPE: u32 = 9;
    pub const NAME_IID: u32 = 10;
    pub const TRACK_UUID: u32 = 11;
    pub const NAME: u32 = 23;
    pub const DOUBLE_COUNTER_VALUE: u32 = 44;
    // TrackDescriptor
    pub const UUID: u32 = 1;
    pub const DESC_NAME: u32 = 2;
    pub const PROCESS: u32 = 3;
    pub const THREAD: u32 = 4;
    pub const PARENT_UUID: u32 = 5;
    pub const COUNTER: u32 = 8;
    // ProcessDescriptor / ThreadDescriptor
    pub const PID: u32 = 1;
    pub const TID: u32 = 2;
    pub const PROCESS_NAME: u32 = 6;
    pub const THREAD_NAME: u32 = 5;
    // InternedData.event_names, EventName
    pub const EVENT_NAMES: u32 = 2;
    pub const IID: u32 = 1;
    pub const EVENT_NAME: u32 = 2;
}

const TYPE_SLICE_BEGIN: u64 = 1;
const TYPE_SLICE_END: u64 = 2;
const TYPE_COUNTER: u64 = 4;
const SEQ_INCREMENTAL_STATE_CLEARED: u64 = 1;
const SEQ_NEEDS_INCREMENTAL_STATE: u64 = 2;
const SEQUENCE: u64 = 1;

// Track ids ("uuids") within the file.
const PROCESS_TRACK: u64 = 1;
const FRAMES_TRACK: u64 = 2;
const GPU_TRACK: u64 = 3;
const AUDIO_TRACK: u64 = 4;
const THREAD_TRACK_BASE: u64 = 0x1_0000;
const COUNTER_TRACK_BASE: u64 = 0x2_0000;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn uint(out: &mut Vec<u8>, field: u32, v: u64) {
    varint(out, u64::from(field) << 3);
    varint(out, v);
}

fn bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    varint(out, (u64::from(field) << 3) | 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn double(out: &mut Vec<u8>, field: u32, v: f64) {
    varint(out, (u64::from(field) << 3) | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

/// One point on the timeline, before sorting.
struct Mark {
    ns: i64,
    /// Sort key at equal times: ends before begins, outer begins before
    /// inner, inner ends before outer.
    order: u16,
    kind: u64,
    track: u64,
    name: u64,
    value: f64,
}

/// Encodes a snapshot of the trace as a Perfetto trace, appending to
/// `out`.
pub(crate) fn encode(c: &TraceSnapshot, out: &mut Vec<u8>) {
    // An empty snapshot (never filled) encodes as an empty trace.
    let Some(mut calib) = c.calib else {
        return;
    };
    out.reserve(1 << 20);
    let (mut p, mut m, mut m2) = (Vec::new(), Vec::new(), Vec::new());
    let pid = u64::from(std::process::id());

    let packet = |out: &mut Vec<u8>, p: &[u8]| bytes(out, field::TRACE_PACKET, p);

    // Track descriptors: the process, a "frames" track, one per thread, one
    // per counter name.
    p.clear();
    m.clear();
    m2.clear();
    uint(&mut m2, field::PID, pid);
    bytes(&mut m2, field::PROCESS_NAME, b"kiln");
    uint(&mut m, field::UUID, PROCESS_TRACK);
    bytes(&mut m, field::PROCESS, &m2);
    bytes(&mut p, field::TRACK_DESCRIPTOR, &m);
    packet(out, &p);

    p.clear();
    m.clear();
    uint(&mut m, field::UUID, FRAMES_TRACK);
    uint(&mut m, field::PARENT_UUID, PROCESS_TRACK);
    bytes(&mut m, field::DESC_NAME, b"frames");
    bytes(&mut p, field::TRACK_DESCRIPTOR, &m);
    packet(out, &p);

    for (zones, track, name) in [
        (&c.gpu_zones, GPU_TRACK, &b"GPU"[..]),
        (&c.audio_zones, AUDIO_TRACK, &b"audio"[..]),
    ] {
        if zones.is_empty() {
            continue;
        }
        p.clear();
        m.clear();
        uint(&mut m, field::UUID, track);
        uint(&mut m, field::PARENT_UUID, PROCESS_TRACK);
        bytes(&mut m, field::DESC_NAME, name);
        bytes(&mut p, field::TRACK_DESCRIPTOR, &m);
        packet(out, &p);
    }

    for (i, t) in c.threads.iter().enumerate() {
        p.clear();
        m.clear();
        m2.clear();
        uint(&mut m2, field::PID, pid);
        uint(&mut m2, field::TID, pid + 1 + i as u64);
        bytes(&mut m2, field::THREAD_NAME, t.name.as_bytes());
        uint(&mut m, field::UUID, THREAD_TRACK_BASE + i as u64);
        uint(&mut m, field::PARENT_UUID, PROCESS_TRACK);
        bytes(&mut m, field::THREAD, &m2);
        bytes(&mut p, field::TRACK_DESCRIPTOR, &m);
        packet(out, &p);
    }

    let mut counter_names: Vec<u16> = c
        .threads
        .iter()
        .flat_map(|t| t.counters.iter().map(|e| e.name))
        .collect();
    counter_names.sort_unstable();
    counter_names.dedup();
    for &n in &counter_names {
        p.clear();
        m.clear();
        uint(&mut m, field::UUID, COUNTER_TRACK_BASE + u64::from(n));
        uint(&mut m, field::PARENT_UUID, PROCESS_TRACK);
        bytes(&mut m, field::DESC_NAME, c.names[usize::from(n)].as_bytes());
        bytes(&mut m, field::COUNTER, &[]);
        bytes(&mut p, field::TRACK_DESCRIPTOR, &m);
        packet(out, &p);
    }

    // Interned names: sent once, then events refer to them by id.
    p.clear();
    m.clear();
    for (iid, name) in c.names.iter().enumerate() {
        m2.clear();
        uint(&mut m2, field::IID, iid as u64);
        bytes(&mut m2, field::EVENT_NAME, name.as_bytes());
        bytes(&mut m, field::EVENT_NAMES, &m2);
    }
    uint(&mut p, field::SEQUENCE_ID, SEQUENCE);
    uint(
        &mut p,
        field::SEQUENCE_FLAGS,
        SEQ_INCREMENTAL_STATE_CLEARED | SEQ_NEEDS_INCREMENTAL_STATE,
    );
    bytes(&mut p, field::INTERNED_DATA, &m);
    packet(out, &p);

    // Timeline: every zone becomes a begin and an end, every frame a slice on
    // the frames track, every counter sample a point; then sort by time.
    let zone_count: usize = c.threads.iter().map(|t| t.zones.len()).sum();
    let mut marks: Vec<Mark> = Vec::with_capacity(
        zone_count * 2 + c.frames.len() * 2 + c.gpu_zones.len() * 2 + c.audio_zones.len() * 2,
    );
    for (i, t) in c.threads.iter().enumerate() {
        let track = THREAD_TRACK_BASE + i as u64;
        for e in t.zones.iter() {
            let depth = u16::from(e.depth()) + 1;
            let name = u64::from(e.name());
            let b = calib.ticks_to_ns(e.start);
            let en = calib.ticks_to_ns(e.end());
            marks.push(Mark {
                ns: b,
                order: 0x200 + depth,
                kind: TYPE_SLICE_BEGIN,
                track,
                name,
                value: 0.0,
            });
            marks.push(Mark {
                ns: en,
                order: 0x100 - depth,
                kind: TYPE_SLICE_END,
                track,
                name,
                value: 0.0,
            });
        }
        for e in t.counters.iter() {
            let track = COUNTER_TRACK_BASE + u64::from(e.name);
            marks.push(Mark {
                ns: calib.ticks_to_ns(e.ticks),
                order: 0x300,
                kind: TYPE_COUNTER,
                track,
                name: 0,
                value: e.value,
            });
        }
    }
    // The GPU runs its passes one after another, in the order they
    // arrive here; but their placement on the CPU's clock is an estimate
    // (D41) that moves, so a pass may land a little before the last one
    // ended. Overlapping slices on one track would nest wrongly (an end
    // closes the latest open slice), so each starts no earlier than the
    // previous ended (D90, R13).
    let mut gpu_free_at = 0u64;
    for e in c.gpu_zones.iter() {
        let name = u64::from(e.name());
        let (start, end) = one_after_another(&mut gpu_free_at, e.start, e.end());
        marks.push(Mark {
            ns: calib.ticks_to_ns(start),
            order: 0x201,
            kind: TYPE_SLICE_BEGIN,
            track: GPU_TRACK,
            name,
            value: 0.0,
        });
        marks.push(Mark {
            ns: calib.ticks_to_ns(end),
            order: 0x0FF,
            kind: TYPE_SLICE_END,
            track: GPU_TRACK,
            name,
            value: 0.0,
        });
    }
    // The audio callback runs one block after another on its own thread.
    let mut audio_free_at = 0u64;
    for e in c.audio_zones.iter() {
        let name = u64::from(e.name());
        let (start, end) = one_after_another(&mut audio_free_at, e.start, e.end());
        marks.push(Mark {
            ns: calib.ticks_to_ns(start),
            order: 0x201,
            kind: TYPE_SLICE_BEGIN,
            track: AUDIO_TRACK,
            name,
            value: 0.0,
        });
        marks.push(Mark {
            ns: calib.ticks_to_ns(end),
            order: 0x0FF,
            kind: TYPE_SLICE_END,
            track: AUDIO_TRACK,
            name,
            value: 0.0,
        });
    }
    for f in c.frames.iter() {
        marks.push(Mark {
            ns: calib.ticks_to_ns(f.start),
            order: 0x200,
            kind: TYPE_SLICE_BEGIN,
            track: FRAMES_TRACK,
            name: u64::MAX,
            value: 0.0,
        });
        marks.push(Mark {
            ns: calib.ticks_to_ns(f.end),
            order: 0x100,
            kind: TYPE_SLICE_END,
            track: FRAMES_TRACK,
            name: u64::MAX,
            value: 0.0,
        });
    }
    marks.sort_unstable_by_key(|k| (k.ns, k.order));

    let origin = marks.first().map_or(0, |k| k.ns);
    for k in &marks {
        p.clear();
        m.clear();
        uint(&mut p, field::TIMESTAMP, (k.ns - origin) as u64 + 1_000);
        uint(&mut p, field::SEQUENCE_ID, SEQUENCE);
        uint(&mut p, field::SEQUENCE_FLAGS, SEQ_NEEDS_INCREMENTAL_STATE);
        uint(&mut m, field::TYPE, k.kind);
        uint(&mut m, field::TRACK_UUID, k.track);
        if k.kind == TYPE_SLICE_BEGIN {
            if k.name == u64::MAX {
                bytes(&mut m, field::NAME, b"frame");
            } else {
                uint(&mut m, field::NAME_IID, k.name);
            }
        }
        if k.kind == TYPE_COUNTER {
            double(&mut m, field::DOUBLE_COUNTER_VALUE, k.value);
        }
        bytes(&mut p, field::TRACK_EVENT, &m);
        packet(out, &p);
    }
}

/// A slice on a track whose slices run one after another: starts no
/// earlier than `free_at` (the previous one's end), which it moves on.
fn one_after_another(free_at: &mut u64, start: u64, end: u64) -> (u64, u64) {
    let start = start.max(*free_at);
    let end = end.max(start);
    *free_at = end;
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R13: GPU passes placed a little early still come out in a row,
    /// never overlapping.
    #[test]
    fn gpu_slices_never_overlap() {
        let mut free = 0;
        assert_eq!(one_after_another(&mut free, 100, 200), (100, 200));
        assert_eq!(one_after_another(&mut free, 190, 260), (200, 260));
        assert_eq!(one_after_another(&mut free, 230, 250), (260, 260));
        assert_eq!(one_after_another(&mut free, 400, 450), (400, 450));
    }

    #[test]
    fn varint_encoding() {
        let mut v = Vec::new();
        varint(&mut v, 1);
        varint(&mut v, 300);
        varint(&mut v, u64::MAX);
        assert_eq!(v[..3], [0x01, 0xAC, 0x02]);
        assert_eq!(v.len(), 3 + 10);
    }
}
