//! The baker's speed (D104): `cargo bench -p kiln-bake` (Linux: the
//! baker runs in WSL).
//!
//! - one 1024² texture per usage, mips included (`encode_texture`), on
//!   one thread: ms and megapixels per second;
//! - the sandbox's demo assets baked whole, cold (empty output) and
//!   cached (nothing changed);
//! - `KILN_BENCH_SOURCES=<folder>` bakes that folder too (Sponza for
//!   D104's numbers), on every core and on one.

#[cfg(unix)]
fn main() {
    use kiln_bake::encode::encode_texture;
    use kiln_bake::image::{Rgba8, Usage};
    use kiln_bake::{Options, bake};
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
    let now = Instant::now;

    // A busy 1024² image: smooth gradients plus noise, like a photo.
    let side = 1024u32;
    let mut px = Vec::with_capacity((side * side) as usize);
    let mut seed = 1u32;
    for y in 0..side {
        for x in 0..side {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = (seed >> 24) as u8 / 8;
            #[allow(clippy::cast_possible_truncation, reason = "bytes")]
            let p = [
                (x / 4) as u8 ^ n,
                (y / 4) as u8,
                ((x + y) / 8) as u8 ^ n,
                255,
            ];
            px.push(p);
        }
    }
    let img = Rgba8 {
        w: side,
        h: side,
        px,
    };
    for (label, usage) in [
        ("colour (BC7 perceptual)", Usage::Color { cutoff: None }),
        ("alpha-tested colour", Usage::Color { cutoff: Some(0.5) }),
        ("data (BC7)", Usage::Data),
        ("normal map (BC5)", Usage::Normal),
        ("one channel (BC4)", Usage::Single),
    ] {
        let mut times = Vec::new();
        for _ in 0..3 {
            let t = now();
            std::hint::black_box(encode_texture(&img, usage).unwrap());
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        // 4/3 of the pixels with the mips.
        let mp = f64::from(side * side) * 4.0 / 3.0 / 1e6;
        println!(
            "encode 1024² {label:<24} {:7.1} ms  {:6.1} MP/s (one thread, mips included)",
            times[1],
            mp / (times[1] / 1e3)
        );
    }

    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bench-bake");
    let whole = |label: &str, src: &Path, threads: usize| {
        let out = scratch.join(label.replace(' ', "-"));
        let _ = std::fs::remove_dir_all(&out);
        let opts = Options {
            threads,
            verbose: false,
        };
        let t = now();
        let cold = bake(src, &out, &opts).unwrap();
        let cold_s = t.elapsed().as_secs_f64();
        let t = now();
        let cached = bake(src, &out, &opts).unwrap();
        let cached_s = t.elapsed().as_secs_f64();
        assert!(cold.errors.is_empty(), "{:?}", cold.errors);
        assert!(cached.written.is_empty());
        #[allow(clippy::cast_precision_loss, reason = "megabytes")]
        let mb = cold.bytes_written as f64 / 1e6;
        println!(
            "bake {label:<28} cold {:8.1} ms ({} assets, {mb:.1} MB)  cached {:6.1} ms",
            cold_s * 1e3,
            cold.assets,
            cached_s * 1e3
        );
    };
    let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../games/sandbox/assets");
    let cores = Options::default().threads;
    whole("sandbox demo", &sandbox, cores);
    if let Some(src) = std::env::var_os("KILN_BENCH_SOURCES").map(PathBuf::from) {
        whole(&format!("given, {cores} threads"), &src, cores);
        whole("given, 1 thread", &src, 1);
    }
}

#[cfg(not(unix))]
fn main() {
    println!("kiln-bake runs on Linux (D104)");
}
