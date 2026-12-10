//! A copy of everything the trace holds, taken under the collector's lock
//! and encoded later, on any thread (D54).

use crate::clock::Calibration;
use crate::event::{CounterEvent, FrameRecord, ZoneEvent};
use std::io::{self, Write};
use std::path::Path;

/// A copy of the trace's history (every thread's zones and counters, the
/// frames, the GPU track), made by [`snapshot_into`](crate::snapshot_into)
/// in about a millisecond. Encoding it as a Perfetto file takes far longer
/// (5–110 ms, D54), so a game copies on its own thread and encodes on
/// another: F12 in the overlay does exactly that.
///
/// Keep one and reuse it: copying into memory it already has is faster
/// than into fresh pages.
#[derive(Debug, Default)]
pub struct TraceSnapshot {
    pub(crate) names: Vec<&'static str>,
    pub(crate) threads: Vec<ThreadSnapshot>,
    pub(crate) frames: Vec<FrameRecord>,
    pub(crate) gpu_zones: Vec<ZoneEvent>,
    pub(crate) audio_zones: Vec<ZoneEvent>,
    /// `None` until filled.
    pub(crate) calib: Option<Calibration>,
}

/// One thread's part of a [`TraceSnapshot`].
#[derive(Debug, Default)]
pub(crate) struct ThreadSnapshot {
    pub name: String,
    pub zones: Vec<ZoneEvent>,
    pub counters: Vec<CounterEvent>,
}

impl TraceSnapshot {
    /// An empty snapshot; fill it with [`snapshot_into`](crate::snapshot_into).
    #[must_use]
    pub fn new() -> TraceSnapshot {
        TraceSnapshot::default()
    }

    /// Zones held, on every thread (not counting the GPU track).
    #[must_use]
    pub fn zones(&self) -> usize {
        self.threads.iter().map(|t| t.zones.len()).sum()
    }

    /// Frames held.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    /// Encodes the snapshot as a Perfetto trace into `out` (appended).
    /// Allocates; takes about 150–230 ns per zone (D54).
    pub fn encode_perfetto(&self, out: &mut Vec<u8>) {
        crate::perfetto::encode(self, out);
    }

    /// Encodes the snapshot and writes it to the file at `path`. Open it at
    /// <https://ui.perfetto.dev>.
    ///
    /// # Errors
    /// Any error from creating or writing the file.
    pub fn write_perfetto_file(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let mut bytes = Vec::new();
        self.encode_perfetto(&mut bytes);
        let mut file = std::fs::File::create(path)?;
        file.write_all(&bytes)?;
        file.flush()
    }
}
