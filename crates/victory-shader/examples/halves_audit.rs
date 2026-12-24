//! Which of the title's 64-lane compute programs run on a host of 32-lane
//! waves only as an approximation (`Options::halves_local`: each half answers
//! as if it were the whole wave; `Options::halves_shared_lds`: the halves race
//! on group memory), and which switch that is there already would make each
//! exact. `RACES` is a program that has an exact form and is not given it: the
//! approximations are accepted before the exact forms are tried.
//!
//! ```text
//! cargo run --release -p victory-shader --example halves_audit -- <containers> [<log>...]
//! ```
//!
//! `<containers>` is a folder of the title's containers by hash, as
//! `VICTORY_SPILL_SHADERS=1` keeps them; with logs, only the programs one of
//! them names are read. It prints hashes and reasons, no title code. After
//! `HALVES_AUDIT_SECONDS` (60) it names the programs it is still at and ends.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use victory_shader::emit::{Options, translate_with};
use victory_shader::native::StageIo;
use victory_shader::{Container, FourCC, native_programs};

/// The programs `VICTORY_HALVES_WHOLE_WAVE_LDS` names in the R7 profile.
const WHOLE_WAVE_LDS: [&str; 7] = [
    "03e3e26783a5799b", "fd8393c7f4e0e3da", "7168dd781ca7efb9", "d2b169b82f67ec5b",
    "edb8e66237fc38e6", "049459e0c78e0d50", "11276d0c8bbe180a",
];

fn main() {
    let mut args = std::env::args_os().skip(1);
    let dir = args.next().expect("usage: halves_audit <containers> [<log>...]");
    let logs: Vec<String> = args.map(|p| String::from_utf8_lossy(&std::fs::read(p).expect("a log")).into_owned()).collect();
    let mut files = Vec::new();
    for sub in std::fs::read_dir(&dir).expect("the containers").flatten() {
        if let Ok(list) = std::fs::read_dir(sub.path()) {
            files.extend(list.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "bin")));
        }
    }
    files.retain(|p| {
        let name = p.file_name().unwrap().to_string_lossy();
        logs.is_empty() || logs.iter().any(|l| l.contains(&name[..16]))
    });
    // The largest first, so that no thread is left with one at the end.
    files.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).map_or(0, |m| m.len())));
    let (next, busy) = (AtomicUsize::new(0), Mutex::new(std::collections::BTreeMap::new()));
    let began = std::time::Instant::now();
    let limit = std::env::var("HALVES_AUDIT_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(60u64);
    let counts: [AtomicUsize; 5] = Default::default(); // programs, 64-lane, refused exact, unreadable, racing
    std::panic::set_hook(Box::new(|_| {}));
    let totals = || {
        let n = |i: usize| counts[i].load(Ordering::Relaxed);
        println!(
            "{} programs, {} of 64 lanes and more than 32 threads, {} race with an exact form there, {} approximated, {} refused",
            n(0), n(1), n(4), n(2), n(3),
        );
    };
    std::thread::scope(|s| {
        s.spawn(|| {
            // (A program can keep the translator busy for minutes.)
            while began.elapsed().as_secs() < limit {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if next.load(Ordering::Relaxed) >= files.len() + 8 {
                    return;
                }
            }
            for (hash, since) in busy.lock().unwrap().iter() {
                let since: &std::time::Instant = since;
                println!("UNFINISHED {hash} after {:.0} s", since.elapsed().as_secs_f64());
            }
            println!("{} programs not begun", files.len().saturating_sub(next.load(Ordering::Relaxed)));
            totals();
            std::process::exit(1);
        });
        for _ in 0..8 {
            s.spawn(|| loop {
                let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { return };
                let hash = path.file_name().unwrap().to_string_lossy()[..16].to_owned();
                busy.lock().unwrap().insert(hash.clone(), std::time::Instant::now());
                let _done = Done(&busy, hash.clone());
                counts[0].fetch_add(1, Ordering::Relaxed);
                let bytes = std::fs::read(path).unwrap();
                let Some((threads, code)) = one_wave(&bytes) else { continue };
                counts[1].fetch_add(1, Ordering::Relaxed);
                let r7 = Options {
                    host_wave32: true, narrow_waves: true, halves_local: true, halves_shared_lds: true,
                    halves_exchange: true, halves_walk: true, halves_group_skip: true, halves_fast_first: true,
                    halves_whole_wave: true, lds_rounds: true, descriptor_as_data: true, wide_loads: true,
                    quad_swap: true, f16_host: true, plain_legacy_mul: true, plain_float: 1, host_daz: true,
                    fast_minmax: true, rcp_fast: true, atomic_locks: true,
                    halves_whole_wave_no_lds: !WHOLE_WAVE_LDS.contains(&hash.as_str()),
                    ..Options::default()
                };
                let exact = Options { halves_local: false, halves_shared_lds: false, ..r7 };
                let run = |o: Options| {
                    let began = std::time::Instant::now();
                    let made = std::panic::catch_unwind(|| translate_with(&bytes, o).map(|h| h.dxil).map_err(|e| e.to_string()))
                        .unwrap_or_else(|_| Err("the translator panicked".into()));
                    let took = began.elapsed().as_secs_f64();
                    if took > 2.0 {
                        println!(
                            "SLOW {hash} {code} bytes: {took:.1} s, half-local {}, racing {}, across {}, lds order {}: {}",
                            o.halves_local, o.halves_shared_lds, o.halves_across, o.lds_order,
                            made.as_ref().map_or_else(|e| e.clone(), |d| format!("{} bytes", d.len())),
                        );
                    }
                    made
                };
                let why = match run(exact) {
                    Err(why) => why,
                    Ok(exact) => {
                        let first = run(Options { halves_exact_first: true, ..r7 });
                        assert!(first.as_ref() == Ok(&exact), "{hash}: not the exact form with halves_exact_first");
                        let r7 = run(r7);
                        if r7.as_ref() != Ok(&exact) {
                            counts[4].fetch_add(1, Ordering::Relaxed);
                            println!(
                                "RACES {hash} {threads:?} {code} bytes; DXIL {} bytes, the exact form's {}",
                                r7.map_or_else(|e| e, |d| d.len().to_string()),
                                exact.len(),
                            );
                        }
                        continue;
                    }
                };
                if let Err(e) = run(r7) {
                    counts[3].fetch_add(1, Ordering::Relaxed);
                    println!("REFUSED {hash} {threads:?} {code} bytes: {e}");
                    continue;
                }
                counts[2].fetch_add(1, Ordering::Relaxed);
                let only_lds = run(Options { halves_local: false, ..r7 }).is_ok();
                let fixed: Vec<&str> = [
                    ("whole_wave_lds", Options { halves_whole_wave_no_lds: false, ..exact }),
                    ("lds_order", Options { lds_order: true, ..exact }),
                    ("across", Options { halves_across: true, ..exact }),
                    ("all", Options { lds_order: true, halves_across: true, halves_whole_wave_no_lds: false, ..exact }),
                ].into_iter().filter(|&(_, o)| run(o).is_ok()).map(|(n, _)| n).collect();
                println!(
                    "APPROXIMATE {hash} {threads:?} {code} bytes; {}; exact with {fixed:?}; {why}",
                    if only_lds { "LDS race only" } else { "half-local answers" },
                );
            });
        }
    });
    totals();
}

/// Takes a program off the list of those being translated.
struct Done<'a>(&'a Mutex<std::collections::BTreeMap<String, std::time::Instant>>, String);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

/// A 64-lane compute program's group size and code length, if it has more
/// than 32 threads.
fn one_wave(bytes: &[u8]) -> Option<([u32; 3], usize)> {
    let c = Container::parse(bytes).ok()?;
    let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
    native_programs(part.data).ok()?.iter().find_map(|p| match &p.io {
        StageIo::Cs(cs) if p.wave64 && cs.threads.iter().product::<u32>() > 32 => Some((cs.threads, p.code.len())),
        _ => None,
    })
}
