//! `kiln-bake`: see the library's docs (`cargo doc -p kiln-bake`).
//!
//! ```text
//! kiln-bake <source folder> <baked folder>            bake once
//! kiln-bake --watch <source folder> <baked folder>    bake, then rebake on every change
//! kiln-bake --pack <baked folder> <pack file>         one pack of every baked file, to ship
//! ```
//! Add `-v` to list every asset written.

#[cfg(unix)]
fn main() {
    use kiln_bake::{Options, Report};
    use std::path::PathBuf;

    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = Options::default();
    if let Some(i) = args.iter().position(|a| a == "-v") {
        args.remove(i);
        opts.verbose = true;
    }
    let usage = "usage: kiln-bake [--watch] <source folder> <baked folder>\n       kiln-bake --pack <baked folder> <pack file>";
    let print = |r: &Report| {
        println!(
            "kiln-bake: {} assets, {} written ({:.1} MB), {} pruned, {:.2} s",
            r.assets,
            r.written.len(),
            r.bytes_written as f64 / 1e6,
            r.pruned,
            r.seconds
        );
        for w in &r.warnings {
            println!("  warning: {w}");
        }
        for (label, e) in &r.errors {
            println!("  error: {label}: {e}");
        }
    };
    let result = match args.as_slice() {
        [flag, src, out] if flag == "--watch" => {
            println!("kiln-bake: watching {src} (Ctrl+C to stop)");
            kiln_bake::watch::watch(&PathBuf::from(src), &PathBuf::from(out), &opts, print)
        }
        [flag, baked, file] if flag == "--pack" => {
            kiln_bake::pack(&PathBuf::from(baked), &PathBuf::from(file))
                .map(|n| println!("kiln-bake: packed {n} assets into {file}"))
        }
        [src, out] if !src.starts_with("--") => {
            kiln_bake::bake(&PathBuf::from(src), &PathBuf::from(out), &opts).map(|r| {
                print(&r);
                if !r.errors.is_empty() {
                    std::process::exit(2);
                }
            })
        }
        _ => Err(usage.to_string()),
    };
    if let Err(e) = result {
        eprintln!("kiln-bake: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!(
        "kiln-bake runs on Linux (in WSL on Windows): its texture compressor isn't built for this system (D104)."
    );
    std::process::exit(1);
}
