//! mac: looks for given values in the title's shared memory
//! (`VICTORY_CRASH_TRAIL_FIND=<hex>[,<hex>...]`, with
//! `VICTORY_CRASH_TRAIL=1`; off by default, for lab runs).
//!
//! Why: a crash leaves the wrong value it followed, eight bytes of whatever
//! was written over a pointer. The same bytes in a healthy run show what
//! holds them: the address says which of the title's areas, the last storage
//! read into the page says which file. Every few seconds the whole shared
//! memory is gone through for the values, at addresses a pointer may have (a
//! multiple of eight). Each place is told once, and the crash trail goes to
//! `trail-found-<n>.bin` the first few times.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::page_check::{Key, Target};

const PAGE: usize = 64 * 1024;
/// Seconds between looks.
const EVERY: u64 = 10;
/// Trails written, and places told, at most.
const FILES: usize = 4;
const TOLD: usize = 400;

/// A section of the title's memory: what keeps it mapped, its number as in
/// a [`Key`], our address of it and its size.
pub(crate) struct Part {
    pub keep: Arc<dyn Any + Send + Sync>,
    pub section: usize,
    pub at: usize,
    pub size: usize,
}

/// What the finder asks of the page table.
pub(crate) struct Pages {
    pub sections: fn() -> Vec<Part>,
    /// The title's addresses showing a page.
    pub shown: fn(Key) -> Vec<usize>,
}

fn wanted() -> &'static [u64] {
    static WANTED: OnceLock<Vec<u64>> = OnceLock::new();
    WANTED.get_or_init(|| {
        let set = std::env::var("VICTORY_CRASH_TRAIL_FIND").unwrap_or_default();
        if set.trim().is_empty() || !victory_gpu::crash_trail::on() {
            return Vec::new();
        }
        values(&set).unwrap_or_else(|| {
            tracing::warn!(set, "VICTORY_CRASH_TRAIL_FIND: not a list of hexadecimal values; nothing is looked for");
            Vec::new()
        })
    })
}

/// The list's values, or `None` if a part is no hexadecimal number. 0 and
/// all ones are everywhere, and refused too.
fn values(set: &str) -> Option<Vec<u64>> {
    let one = |v: &str| u64::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok().filter(|&v| v != 0 && v != u64::MAX);
    set.split(',').map(one).collect()
}

/// Whether anything is looked for.
pub(crate) fn on() -> bool {
    !wanted().is_empty()
}

/// The last storage read into each page: its file and offset, the title's
/// address it went to, and when it ended.
static READS: Mutex<Option<HashMap<Key, (u64, usize, Instant)>>> = Mutex::new(None);

fn reads() -> MutexGuard<'static, Option<HashMap<Key, (u64, usize, Instant)>>> {
    READS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A storage read into `targets` ended. What it brought is looked through at
/// once: it may be gone again before the next look.
pub(crate) fn read(targets: &[Target], source: u64) {
    let now = Instant::now();
    {
        let mut reads = reads();
        let reads = reads.get_or_insert_default();
        for t in targets {
            reads.insert(t.key, (source, t.at, now));
        }
    }
    let mut found = Vec::new();
    for t in targets {
        // SAFETY: our view of a page `t.keep` holds.
        unsafe { places(t.page, wanted(), &mut found) };
    }
    static TOLD_READS: AtomicUsize = AtomicUsize::new(0);
    if !found.is_empty() && TOLD_READS.fetch_add(1, Relaxed) < 40 {
        let first = targets.first().map_or(0, |t| t.at);
        tracing::warn!("VICTORY_CRASH_TRAIL_FIND: in a read from {source:#x} to {first:#x}, {} pages: {found:x?}", targets.len());
    }
}

/// The offsets in the page at `at` that hold one of `wanted`, and which.
///
/// # Safety
/// `[at, at + PAGE)` must be readable; other threads may write it meanwhile.
unsafe fn places(at: usize, wanted: &[u64], out: &mut Vec<(usize, u64)>) {
    for n in 0..PAGE / 64 {
        // SAFETY: the caller's; aligned to a page.
        let words = unsafe { ((at + n * 64) as *const [u64; 8]).read_volatile() };
        let mut hit = false;
        for v in wanted {
            hit |= words.iter().fold(false, |hit, w| hit | (w == v));
        }
        if hit {
            out.extend(words.iter().enumerate().filter(|(_, w)| wanted.contains(w)).map(|(k, &w)| (n * 64 + k * 8, w)));
        }
    }
}

/// Starts the looks.
pub(crate) fn start(folder: PathBuf, pages: Pages) {
    if !on() {
        return;
    }
    tracing::info!(
        values = ?wanted().iter().map(|v| format!("{v:#x}")).collect::<Vec<_>>(),
        "VICTORY_CRASH_TRAIL_FIND: the title's shared memory is gone through for these every {EVERY} s"
    );
    let look = move || {
        let mut known: HashSet<(Key, usize, u64)> = HashSet::new();
        let mut files = 0;
        for n in 0u64.. {
            std::thread::sleep(Duration::from_secs(EVERY));
            let started = Instant::now();
            let (mut bytes, mut text, mut new) = (0, String::new(), 0);
            for part in (pages.sections)() {
                let mut found = Vec::new();
                for index in 0..part.size / PAGE {
                    found.clear();
                    // SAFETY: our view of the section, which `part.keep` holds.
                    unsafe { places(part.at + index * PAGE, wanted(), &mut found) };
                    for &(offset, value) in &found {
                        let key = (part.section, index);
                        if known.len() >= TOLD || !known.insert((key, offset, value)) {
                            continue;
                        }
                        let from = (offset & !63).saturating_sub(64);
                        // SAFETY: as above, inside the page.
                        let around: Vec<u16> = (from..(from + 192).min(PAGE))
                            .step_by(2)
                            .map(|o| unsafe { ((part.at + index * PAGE + o) as *const u16).read_volatile() })
                            .collect();
                        let last = reads().as_ref().and_then(|r| r.get(&key).copied());
                        let line = format!(
                            "{value:#x} at {offset:#x} of page {:#x}, shown at {:x?}; last read {}; from {from:#x}: {around:04x?}",
                            victory_gpu::crash_trail::place(part.section, index),
                            (pages.shown)(key),
                            last.map_or("none".to_owned(), |(source, at, when)| format!(
                                "{source:#x} to {at:#x} {:.1} s ago",
                                when.elapsed().as_secs_f64()
                            )),
                        );
                        tracing::warn!("VICTORY_CRASH_TRAIL_FIND: {line}");
                        text.push_str(&line);
                        text.push('\n');
                        new += 1;
                    }
                }
                bytes += part.size;
                drop(part.keep);
            }
            if new > 0 && files < FILES {
                let file = folder.join(format!("trail-found-{files}.bin"));
                files += 1;
                if let Err(error) = victory_gpu::crash_trail::write_now(&file, &text) {
                    tracing::warn!(%error, "the trail of a found value could not be written");
                }
            }
            if n < 3 || n.is_multiple_of(6) || new > 0 {
                tracing::info!(new, known = known.len(), mib = bytes >> 20, ms = started.elapsed().as_millis() as u64, "VICTORY_CRASH_TRAIL_FIND: looked");
            }
        }
    };
    if let Err(error) = std::thread::Builder::new().name("victory page find".into()).spawn(look) {
        tracing::warn!(%error, "no thread for the memory search");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_read() {
        assert_eq!(values("0xbb3ab9a4b808b682, 7edb7eed7eff7f11"), Some(vec![0xbb3a_b9a4_b808_b682, 0x7edb_7eed_7eff_7f11]));
        assert_eq!(values("12,xyz"), None);
        assert_eq!(values("0"), None, "zero is everywhere");
        assert_eq!(values("ffffffffffffffff"), None);
    }

    #[test]
    fn a_value_is_found_where_a_pointer_may_be() {
        let mut memory = vec![0u64; 2 * PAGE / 8];
        let at = (memory.as_mut_ptr() as usize).next_multiple_of(PAGE);
        let put = |offset: usize, v: u64| unsafe { ((at + offset) as *mut u64).write_unaligned(v) };
        put(0x9018, 0xbb3a_b9a4_b808_b682);
        put(PAGE - 8, 7);
        // Off the grid of eight: no pointer is there.
        put(0x104, 0xbb3a_b9a4_b808_b682);
        let mut found = Vec::new();
        unsafe { places(at, &[7, 0xbb3a_b9a4_b808_b682], &mut found) };
        assert_eq!(found, [(0x9018, 0xbb3a_b9a4_b808_b682), (PAGE - 8, 7)]);
        drop(memory);
    }
}
