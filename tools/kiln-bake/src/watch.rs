//! `kiln-bake --watch` (D105): bake, then rebake whenever a source file
//! changes. Only assets whose cache keys changed are rewritten, and each
//! is journaled for the running game.

use crate::{Options, Report, bake};
use notify::{RecursiveMode, Watcher};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

/// How long the source folder must be quiet before a rebake: an editor's
/// save is often several writes.
const SETTLE: Duration = Duration::from_millis(150);

/// Bakes, then watches `src` and rebakes on every change until the
/// process ends. `report` is called after each bake.
///
/// # Errors
/// If the watcher can't start, or a bake stops with a fatal error.
pub fn watch(
    src: &Path,
    out: &Path,
    opts: &Options,
    mut report: impl FnMut(&Report),
) -> Result<(), String> {
    report(&bake(src, out, opts)?);
    let (tx, rx) = mpsc::channel();
    let out_abs = out.canonicalize().unwrap_or_else(|_| out.to_path_buf());
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            let relevant = ev
                .paths
                .iter()
                .any(|p| !p.starts_with(&out_abs) && !p.extension().is_some_and(|e| e == "tmp"));
            if relevant && !ev.kind.is_access() {
                let _ = tx.send(());
            }
        }
    })
    .map_err(|e| format!("watch: {e}"))?;
    watcher
        .watch(src, RecursiveMode::Recursive)
        .map_err(|e| format!("watch {}: {e}", src.display()))?;
    while rx.recv().is_ok() {
        while rx.recv_timeout(SETTLE).is_ok() {}
        match bake(src, out, opts) {
            Ok(r) => report(&r),
            // A collision while editing (a file renamed into another's
            // name): say so and keep watching.
            Err(e) => eprintln!("kiln-bake: {e}"),
        }
    }
    Ok(())
}
