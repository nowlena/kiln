//! The baked folder: atomic writes, cache-key checks, the journal.

use kiln_core::Name;
use kiln_format::{FILE_HEADER_SIZE, LooseFileName, journal};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Where `name`'s loose file goes.
pub fn path_of(out: &Path, name: Name) -> PathBuf {
    out.join(LooseFileName::new(name).as_str())
}

/// The cache key in the header of `name`'s baked file, if it exists and
/// has a readable header.
pub fn existing_key(out: &Path, name: Name) -> Option<u64> {
    let mut f = std::fs::File::open(path_of(out, name)).ok()?;
    let mut head = [0u8; FILE_HEADER_SIZE];
    f.read_exact(&mut head).ok()?;
    kiln_format::BakedFile::header(&head).ok().map(|h| h.key)
}

/// Writes `bytes` to `path` atomically: a temporary file beside it, then
/// a rename (D105), so a game reading it sees the old file or the new
/// one, never half of one. Retries the rename a few times: a reader on
/// Windows can briefly hold the old file.
///
/// # Errors
/// The I/O error.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
    }
    let mut tries = 0;
    loop {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) if tries < 20 => {
                tries += 1;
                let _ = e;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
}

/// Journals over this size start again with a new session.
const JOURNAL_LIMIT: u64 = 1 << 20;

/// Appends `names` to the journal in `out` (creating it, or starting a
/// new session when it is missing, damaged or large), then the bake's
/// end marker ([`Name::NONE`]: "read errors.txt again").
///
/// # Errors
/// The I/O error.
pub fn journal(out: &Path, names: &[Name]) -> std::io::Result<()> {
    let path = out.join(journal::JOURNAL_FILE);
    let old = std::fs::read(&path).ok();
    let last = old.as_deref().and_then(|b| {
        let (_, entries) = journal::read(b).ok()?;
        Some(entries.last().map_or(0, |e| e.seq))
    });
    let fresh = last.is_none() || old.as_ref().is_some_and(|b| b.len() as u64 > JOURNAL_LIMIT);
    let mut seq = if fresh { 0 } else { last.unwrap_or(0) };
    let mut bytes = Vec::with_capacity(32 + (names.len() + 1) * 16);
    for &n in names.iter().chain(&[Name::NONE]) {
        seq += 1;
        bytes.extend_from_slice(&journal::entry(seq, n));
    }
    if fresh {
        #[allow(
            clippy::disallowed_methods,
            reason = "a session number for the journal, not simulation"
        )]
        let session = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        let mut all = journal::header(session).to_vec();
        all.extend_from_slice(&bytes);
        write_atomic(&path, &all)
    } else {
        // Appending: a reader that catches half an entry ignores it.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path)?;
        f.write_all(&bytes)
    }
}
