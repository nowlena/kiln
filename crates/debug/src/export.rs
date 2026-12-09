//! F12: export the trace without a hitch (D54). The frame's thread copies
//! the trace under its lock (about a millisecond); a background thread
//! encodes it (up to 110 ms) and writes the file (up to 320 ms into a WSL
//! folder from Windows). The same thread writes other developer files,
//! such as F5's replays (D57).

use kiln_alloc::Scope;
use kiln_trace::TraceSnapshot;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// How an export ended.
#[derive(Debug)]
pub(crate) struct Outcome {
    /// The file written, or why it couldn't be.
    pub result: Result<PathBuf, String>,
    /// Zones in the file; `None` for a file that isn't a trace.
    pub zones: Option<usize>,
    /// Bytes written.
    pub bytes: usize,
    /// Time to encode and to write, in ms.
    pub encode_ms: f64,
    pub write_ms: f64,
}

/// One export for the thread: what to write, and where.
enum Job {
    /// A trace, to encode first.
    Trace {
        snapshot: TraceSnapshot,
        path: PathBuf,
    },
    /// Bytes ready to write.
    File { bytes: Vec<u8>, path: PathBuf },
}

/// What the thread hands back: the job's memory, to reuse, and how it
/// went.
enum Done {
    Trace(TraceSnapshot, Outcome),
    File(Outcome),
}

/// Runs one export at a time on a thread started with it. A thread made
/// per export would allocate in kiln's scope as it starts and exits; this
/// one is started before the frames and waits on a bounded channel, which
/// never allocates per message.
#[derive(Debug)]
pub(crate) struct Exporter {
    /// `None` if the thread couldn't be started.
    jobs: Option<SyncSender<Job>>,
    done: Receiver<Done>,
    /// The last export's snapshot, reused by the next (copying into memory
    /// that is already there is quicker, D54).
    spare: Option<TraceSnapshot>,
    busy: bool,
}

impl Exporter {
    /// Starts the export thread. It waits, doing nothing, until an export
    /// is asked for, and stops when the exporter is dropped.
    pub fn new() -> Exporter {
        let (jobs, job_rx) = sync_channel::<Job>(1);
        let (done_tx, done) = sync_channel(1);
        let started = std::thread::Builder::new()
            .name("trace export".into())
            .spawn(move || {
                let _dev = kiln_alloc::enter(Scope::Dev);
                for job in job_rx {
                    let done = match job {
                        Job::Trace { snapshot, path } => {
                            #[allow(
                                clippy::disallowed_methods,
                                reason = "timing a file export, not the simulation"
                            )]
                            let t = Instant::now();
                            let mut bytes = Vec::new();
                            snapshot.encode_perfetto(&mut bytes);
                            let encode_ms = t.elapsed().as_secs_f64() * 1e3;
                            let mut outcome = write(&path, &bytes);
                            outcome.zones = Some(snapshot.zones());
                            outcome.encode_ms = encode_ms;
                            Done::Trace(snapshot, outcome)
                        }
                        Job::File { bytes, path } => Done::File(write(&path, &bytes)),
                    };
                    if done_tx.send(done).is_err() {
                        break;
                    }
                }
            });
        Exporter {
            jobs: started.is_ok().then_some(jobs),
            done,
            spare: None,
            busy: false,
        }
    }

    /// Whether an export is running.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Copies the trace and hands it to the thread to encode and write
    /// into `dir`. Does nothing and returns `false` if an export is already
    /// running (D54: one at a time) or there is no thread.
    ///
    /// Allocates, in [`Scope::Dev`]: an on-demand developer action, not
    /// part of a steady frame, so kiln's own count stays 0.
    pub fn start(&mut self, dir: &Path) -> bool {
        let Some(jobs) = &self.jobs else {
            return false;
        };
        if self.busy {
            return false;
        }
        let _dev = kiln_alloc::enter(Scope::Dev);
        let mut snapshot = self.spare.take().unwrap_or_default();
        kiln_trace::snapshot_into(&mut snapshot);
        let path = dir.join(file_name(now(), "pftrace"));
        self.busy = jobs.try_send(Job::Trace { snapshot, path }).is_ok();
        self.busy
    }

    /// Hands `bytes` to the thread to write into
    /// `dir/kiln-YYYYMMDD-HHMMSS.<extension>`. Returns `false`, doing
    /// nothing, if an export is already running or there is no thread.
    pub fn write_file(&mut self, dir: &Path, extension: &str, bytes: Vec<u8>) -> bool {
        let Some(jobs) = &self.jobs else {
            return false;
        };
        if self.busy {
            return false;
        }
        let _dev = kiln_alloc::enter(Scope::Dev);
        let path = dir.join(file_name(now(), extension));
        self.busy = jobs.try_send(Job::File { bytes, path }).is_ok();
        self.busy
    }

    /// The running export's outcome, once it has finished. Never waits.
    pub fn poll(&mut self) -> Option<Outcome> {
        if !self.busy {
            return None;
        }
        let outcome = match self.done.try_recv() {
            Ok(Done::Trace(snapshot, outcome)) => {
                self.spare = Some(snapshot);
                outcome
            }
            Ok(Done::File(outcome)) => outcome,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                self.jobs = None;
                Outcome {
                    result: Err("the export thread stopped".into()),
                    zones: None,
                    bytes: 0,
                    encode_ms: 0.0,
                    write_ms: 0.0,
                }
            }
        };
        self.busy = false;
        Some(outcome)
    }
}

/// Writes `bytes` to `path`, timed.
fn write(path: &Path, bytes: &[u8]) -> Outcome {
    #[allow(
        clippy::disallowed_methods,
        reason = "timing a file export, not the simulation"
    )]
    let t = Instant::now();
    let result = std::fs::write(path, bytes)
        .map(|()| std::path::absolute(path).unwrap_or_else(|_| path.to_owned()))
        .map_err(|e| e.to_string());
    Outcome {
        result,
        zones: None,
        bytes: bytes.len(),
        encode_ms: 0.0,
        write_ms: t.elapsed().as_secs_f64() * 1e3,
    }
}

/// The wall clock, for file names only: never the simulation's (D61).
#[allow(clippy::disallowed_methods, reason = "a file name, not the simulation")]
fn now() -> SystemTime {
    SystemTime::now()
}

/// `kiln-YYYYMMDD-HHMMSS.<extension>` for `now` (UTC).
fn file_name(now: SystemTime, extension: &str) -> PathBuf {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days(secs / 86_400);
    let s = secs % 86_400;
    PathBuf::from(format!(
        "kiln-{y:04}{m:02}{d:02}-{:02}{:02}{:02}.{extension}",
        s / 3600,
        s / 60 % 60,
        s % 60
    ))
}

/// Year, month (1–12) and day (1–31) of the day `days` after 1970-01-01,
/// by Howard Hinnant's `civil_from_days`
/// (<https://howardhinnant.github.io/date_algorithms.html>).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(59), (1970, 3, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(20_795), (2026, 12, 8));
        let t = UNIX_EPOCH + Duration::from_secs(20_795 * 86_400 + 13 * 3600 + 4 * 60 + 5);
        assert_eq!(
            file_name(t, "pftrace"),
            PathBuf::from("kiln-20261208-130405.pftrace")
        );
        assert_eq!(
            file_name(t, "replay"),
            PathBuf::from("kiln-20261208-130405.replay")
        );
    }
}
