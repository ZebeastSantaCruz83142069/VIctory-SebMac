//! The inflate microtest: how fast each inflater of `zlib` (and zlib-rs
//! with `--features zlib-rs`) turns zlib streams into bytes on one core,
//! in MB of output per second, and whether it gives miniz's bytes.
//!
//! The streams are the title's own, as `VICTORY_DSTORAGE_DUMP` wrote them
//! (`<number>_<inflated size>_<z|zb>.zlib`), from the folder in
//! `VICTORY_INFLATE_STREAMS`; they stay outside the repository. Without
//! it the run uses synthetic streams, a smoke test only. What decides is
//! the title's data in the game's build (x86-64 under Rosetta, through
//! Wine): `cargo bench -p victory-formats --bench inflate --features
//! zlib-rs --target x86_64-pc-windows-gnullvm` with
//! `CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUNNER` set to a Wine wrapper
//! as `tools/macos/test-wine.sh` sets it. A macOS folder path is taken as
//! Wine's `Z:`.
//!
//! `VICTORY_INFLATE_ROUNDS` (default 7) rounds, each inflater once per
//! round in an order that turns by one every round; the best round counts.
//! The output buffer is reused, as a worker writes into memory the title
//! already touched.

use std::hash::{DefaultHasher, Hasher};
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use victory_formats::zlib::{self, Inflater, Options};

/// A stream and what it inflates to.
struct Stream {
    source: Vec<u8>,
    inflated: usize,
    /// BCPack follows (`zb`): the intermediate of a texture.
    bcpack: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Method {
    Zlib(Options),
    #[cfg(feature = "zlib-rs")]
    ZlibRs,
}

impl Method {
    fn name(self) -> String {
        match self {
            Method::Zlib(o) => format!(
                "{}{}",
                o.inflater.name(),
                if o.check_adler { "" } else { " no-adler" }
            ),
            #[cfg(feature = "zlib-rs")]
            Method::ZlibRs => "zlib-rs".into(),
        }
    }

    fn inflate(self, source: &[u8], out: &mut [u8]) -> Result<usize, String> {
        match self {
            Method::Zlib(options) => zlib::inflate(source, out, options).map_err(|e| e.to_string()),
            #[cfg(feature = "zlib-rs")]
            Method::ZlibRs => {
                let (done, code) =
                    zlib_rs::decompress_slice(out, source, zlib_rs::InflateConfig::default());
                match code {
                    zlib_rs::ReturnCode::Ok => Ok(done.len()),
                    code => Err(format!("zlib-rs: {code:?}")),
                }
            }
        }
    }
}

fn methods() -> Vec<Method> {
    let mut all = Vec::new();
    for inflater in [Inflater::Miniz, Inflater::Libdeflate] {
        for check_adler in [true, false] {
            all.push(Method::Zlib(Options {
                inflater,
                check_adler,
            }));
        }
    }
    #[cfg(feature = "zlib-rs")]
    all.push(Method::ZlibRs);
    all
}

fn main() {
    let rounds = std::env::var("VICTORY_INFLATE_ROUNDS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(7);
    let (streams, from) = match std::env::var_os("VICTORY_INFLATE_STREAMS") {
        Some(folder) => {
            let folder = folder_path(folder);
            (read_streams(&folder), folder.display().to_string())
        }
        None => (
            synthetic(),
            "synthetic streams (a smoke test, not the title's)".into(),
        ),
    };
    let source: usize = streams.iter().map(|s| s.source.len()).sum();
    let inflated: usize = streams.iter().map(|s| s.inflated).sum();
    let bcpack = streams.iter().filter(|s| s.bcpack).count();
    println!(
        "{from}: {} streams ({bcpack} before BCPack), {:.1} MB in, {:.1} MB out, {rounds} rounds",
        streams.len(),
        source as f64 / 1e6,
        inflated as f64 / 1e6
    );
    let largest = streams.iter().map(|s| s.inflated).max().unwrap_or(0);
    let mut out = vec![0u8; largest];
    let methods = methods();

    // A first pass per inflater: the bytes, compared with miniz's by hash,
    // and streams that end short or fail.
    let mut reference = Vec::new();
    for (i, &method) in methods.iter().enumerate() {
        let (mut differ, mut short, mut failed) = (0, 0, 0);
        for (n, stream) in streams.iter().enumerate() {
            let out = &mut out[..stream.inflated];
            out.fill(0xa5);
            let hash = match method.inflate(&stream.source, out) {
                Ok(len) => {
                    short += usize::from(len < stream.inflated);
                    let mut h = DefaultHasher::new();
                    h.write(&out[..len]);
                    Some((len, h.finish()))
                }
                Err(why) => {
                    if failed == 0 {
                        println!("  {}: stream {n} failed: {why}", method.name());
                    }
                    failed += 1;
                    None
                }
            };
            if i == 0 {
                reference.push(hash);
            } else {
                differ += usize::from(reference[n] != hash);
            }
        }
        println!(
            "  {:<22} differs from miniz: {differ}, short: {short}, failed: {failed}",
            method.name()
        );
    }

    let mut best = vec![Duration::MAX; methods.len()];
    for round in 0..rounds {
        for k in 0..methods.len() {
            let m = (k + round) % methods.len();
            let started = Instant::now();
            for stream in &streams {
                let _ = black_box(methods[m].inflate(&stream.source, &mut out[..stream.inflated]));
            }
            best[m] = best[m].min(started.elapsed());
        }
    }
    let base = best[0].as_secs_f64();
    println!(
        "{:<24} {:>10} {:>10} {:>8}",
        "inflater", "best s", "MB/s out", "x miniz"
    );
    for (method, time) in methods.iter().zip(&best) {
        let s = time.as_secs_f64();
        println!(
            "{:<24} {:>10.3} {:>10.1} {:>8.2}",
            method.name(),
            s,
            inflated as f64 / 1e6 / s,
            base / s
        );
    }
}

/// A macOS path is Wine's drive Z:.
fn folder_path(folder: std::ffi::OsString) -> PathBuf {
    match folder.to_str() {
        Some(unix) if cfg!(windows) && unix.starts_with('/') => PathBuf::from(format!("Z:{unix}")),
        _ => PathBuf::from(folder),
    }
}

fn read_streams(folder: &std::path::Path) -> Vec<Stream> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap_or_else(|e| panic!("{}: {e}", folder.display()))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "zlib"))
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?;
            let mut parts = stem.split('_');
            let _number = parts.next()?;
            let inflated = parts.next()?.parse().ok()?;
            let bcpack = parts.next()? == "zb";
            let source = std::fs::read(path).ok()?;
            Some(Stream {
                source,
                inflated,
                bcpack,
            })
        })
        .collect()
}

/// Synthetic streams: texture-like blocks and text-like runs, 64 KiB to
/// 1 MiB, from miniz at level 6. Never the title's data.
fn synthetic() -> Vec<Stream> {
    let mut seed = 0x1234_5678_u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u32
    };
    (0..64)
        .map(|i| {
            let len = (64 << 10) << (i % 5);
            let palette: Vec<[u8; 16]> = (0..32)
                .map(|_| std::array::from_fn(|_| next() as u8))
                .collect();
            let mut plain = Vec::with_capacity(len);
            while plain.len() < len {
                if i % 2 == 0 {
                    plain.extend_from_slice(&palette[(next() % 32) as usize]);
                } else {
                    plain.extend_from_slice(
                        &palette[(next() % 32) as usize][..(next() % 12) as usize],
                    );
                    plain.push(b' ');
                }
            }
            plain.truncate(len);
            Stream {
                source: miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6),
                inflated: len,
                bcpack: false,
            }
        })
        .collect()
}
