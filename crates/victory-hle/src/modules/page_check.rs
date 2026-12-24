//! mac: whether anything overwrites streamed pages that nothing should write
//! (`VICTORY_CRASH_TRAIL_CHECK=<seconds>`, with `VICTORY_CRASH_TRAIL=1`; off
//! by default, for lab runs).
//!
//! Why: the crash of 22 December 2026 read pointers out of streamed
//! resources that held something else. One page in many holds a pointer that
//! is followed soon enough to crash, so waiting for a crash finds it late
//! and rarely. A streamed texture's page is written once, by the storage
//! read that fills it, and then only read until the title gives the page
//! away: its sums must stay as they were. Here they are taken when the last
//! read into the page ends, and compared every few seconds and when the
//! page is given to another owner. A page found changed is told with the
//! place and time, and the crash trail goes to `trail-changed-<n>.bin`.
//!
//! At the same time each title view is compared with the memory it is said
//! to show, by a few bytes per host page: a view that shows other memory
//! than our tables say is told too.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const PAGE: usize = 64 * 1024;
/// The parts of a page summed apart: 4 KiB each.
const PARTS: usize = 16;
/// The host's pages, the smallest part of a view mapped by itself.
const HOST: usize = 16 * 1024;
/// Trails written for changed pages, at most.
const FILES: u64 = 6;

/// A physical page: its section and its index there.
pub(crate) type Key = (usize, usize);
type Sums = [u64; PARTS];

/// Seconds between looks (`None`: off).
pub(crate) fn every() -> Option<u64> {
    static EVERY: OnceLock<Option<u64>> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let set = std::env::var("VICTORY_CRASH_TRAIL_CHECK").ok()?;
        let seconds = set.trim().parse::<u64>().ok().filter(|&s| s > 0)?;
        victory_gpu::crash_trail::on().then_some(seconds)
    })
}

/// A sum of each 4 KiB of the page at `at`: any changed word changes it.
///
/// # Safety
/// `[at, at + PAGE)` must be readable; other threads may write it meanwhile.
unsafe fn sums(at: usize) -> Sums {
    const K: [u64; 4] = [0x9E37_79B9_7F4A_7C15, 0xC2B2_AE3D_27D4_EB4F, 0x1656_67B1_9E37_79F9, 0xD6E8_FEB8_6659_FD93];
    std::array::from_fn(|part| {
        let words = (at + part * (PAGE / PARTS)) as *const [u64; 4];
        let mut lanes = K;
        for n in 0..PAGE / PARTS / 32 {
            // SAFETY: the caller's; aligned to a page.
            let four = unsafe { words.add(n).read_volatile() };
            for ((lane, word), k) in lanes.iter_mut().zip(four).zip(K) {
                *lane = (lane.rotate_left(23) ^ word).wrapping_mul(k);
            }
        }
        lanes.iter().fold(0, |a: u64, l| (a.rotate_left(17) ^ l).wrapping_mul(K[0]))
    })
}

/// What is known of a page.
struct Known {
    /// Reads into it under way.
    reading: u32,
    /// Counted up whenever the page's state changes: what was worked out
    /// without the lock is of use only if this stayed.
    turn: u64,
    /// Its sums, once the last read ended (a page of a texture).
    sums: Option<Sums>,
    /// Our own address of it, and what keeps that mapped.
    page: usize,
    keep: Option<Arc<dyn Any + Send + Sync>>,
    /// The title's address the read went to, its file and offset, and when.
    at: usize,
    source: u64,
    since: Instant,
}

#[derive(Default)]
struct Table(HashMap<Key, Known>);

/// A page whose contents changed.
#[derive(Debug, PartialEq, Eq)]
struct Changed {
    key: Key,
    /// The 4 KiB parts that did, by bit.
    parts: u16,
    page: usize,
    at: usize,
    source: u64,
    /// How long after its read ended this was seen.
    after: Duration,
}

impl Table {
    fn begins(&mut self, key: Key) {
        let known = self.0.entry(key).or_insert_with(|| Known {
            reading: 0,
            turn: 0,
            sums: None,
            page: 0,
            keep: None,
            at: 0,
            source: 0,
            since: Instant::now(),
        });
        known.reading += 1;
        known.turn += 1;
        known.sums = None;
    }

    /// A read into the page ended: its state's turn if that was the last
    /// one under way and the page is a texture's (`texture`), whose sums
    /// are to be taken; else none.
    fn ends(&mut self, key: Key, texture: bool) -> Option<u64> {
        let known = self.0.get_mut(&key)?;
        known.reading = known.reading.saturating_sub(1);
        known.turn += 1;
        if known.reading > 0 {
            return None;
        }
        if !texture {
            self.0.remove(&key);
            return None;
        }
        Some(known.turn)
    }

    /// The sums taken at turn `turn`.
    fn summed(&mut self, key: Key, turn: u64, sums: Sums, page: usize, keep: Arc<dyn Any + Send + Sync>, at: usize, source: u64) {
        if let Some(known) = self.0.get_mut(&key).filter(|k| k.turn == turn && k.reading == 0) {
            known.sums = Some(sums);
            (known.page, known.keep, known.at, known.source) = (page, Some(keep), at, source);
            known.since = Instant::now();
        }
    }

    /// Compares the page's sums `now`, taken at turn `turn`, with those kept.
    /// A changed page is told once: it is known by its new sums then.
    fn compare(&mut self, key: Key, turn: u64, now: Sums) -> Option<Changed> {
        let known = self.0.get_mut(&key).filter(|k| k.turn == turn)?;
        let was = known.sums.replace(now)?;
        let parts = (0..PARTS).filter(|&p| was[p] != now[p]).fold(0u16, |bits, p| bits | 1 << p);
        (parts != 0).then(|| Changed { key, parts, page: known.page, at: known.at, source: known.source, after: known.since.elapsed() })
    }

    /// What is to be looked at: each page with sums.
    fn all(&self) -> Vec<(Key, u64, usize, Arc<dyn Any + Send + Sync>)> {
        let of = |(&key, k): (&Key, &Known)| Some((key, k.sums.map(|_| k.turn)?, k.page, k.keep.clone()?));
        self.0.iter().filter_map(of).collect()
    }
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

fn table() -> MutexGuard<'static, Option<Table>> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Pages the GPU's mappings show since their last owner took them: a
/// texture's. A page the title gives from a texture to a file it unpacks
/// itself is still shown where the texture was; such a page is written after
/// its read, and rightly (22 December 2026: hundreds of them every look).
static SHOWN: Mutex<Option<HashSet<Key>>> = Mutex::new(None);

fn shown() -> MutexGuard<'static, Option<HashSet<Key>>> {
    SHOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The GPU's page mappings show the page now.
pub(crate) fn gpu_shows(key: Key) {
    shown().get_or_insert_default().insert(key);
}

/// Whether they have since its last owner took it.
pub(crate) fn is_texture(key: Key) -> bool {
    shown().as_ref().is_some_and(|s| s.contains(&key))
}

/// A page a storage read goes to.
pub(crate) struct Target {
    pub key: Key,
    /// The title's address of it, and ours.
    pub at: usize,
    pub page: usize,
    pub keep: Arc<dyn Any + Send + Sync>,
    /// Shown to the GPU as well: a texture's.
    pub texture: bool,
}

/// A storage read into `targets` begins.
pub(crate) fn begins(targets: &[Target]) {
    let mut table = table();
    let table = table.get_or_insert_default();
    targets.iter().for_each(|t| table.begins(t.key));
}

/// ... and ended.
pub(crate) fn ends(targets: Vec<Target>, source: u64) {
    for t in targets {
        // The bytes must have come to the page our tables name.
        if let Some(part) = differs(t.at, t.page) {
            static TOLD: AtomicU64 = AtomicU64::new(0);
            if TOLD.fetch_add(1, Relaxed) < 20 {
                tracing::warn!(
                    at = format_args!("{:#x}", t.at + part),
                    page = format_args!("{:#x}/{:#x}", t.key.0, t.key.1),
                    "VICTORY_CRASH_TRAIL_CHECK: a read's address shows other memory than our tables say"
                );
            }
        }
        let turn = table().as_mut().and_then(|table| table.ends(t.key, t.texture));
        if let Some(turn) = turn {
            // SAFETY: our view of a page `keep` holds.
            let sums = unsafe { sums(t.page) };
            if let Some(table) = table().as_mut() {
                table.summed(t.key, turn, sums, t.page, t.keep, t.at, source);
            }
        }
    }
}

/// The page is mapped for another owner: what it held is checked a last time.
pub(crate) fn given(key: Key) {
    if let Some(shown) = shown().as_mut() {
        shown.remove(&key);
    }
    let Some((turn, page, _keep)) = table().as_ref().and_then(|t| {
        let known = t.0.get(&key)?;
        known.sums?;
        Some((known.turn, known.page, known.keep.clone()?))
    }) else {
        return;
    };
    // SAFETY: our view of a page `_keep` holds.
    let now = unsafe { sums(page) };
    let changed = {
        let mut table = table();
        let Some(table) = table.as_mut() else { return };
        let changed = table.compare(key, turn, now);
        table.0.remove(&key);
        changed
    };
    if let Some(changed) = changed {
        tell(&[changed], "given to another owner");
    }
}

/// The first host page (its offset) where the title's page at `at` and ours at
/// `page` hold different bytes, looked at again before it is believed: other
/// threads may be writing.
fn differs(at: usize, page: usize) -> Option<usize> {
    (0..PAGE).step_by(HOST).find(|&part| {
        (0..4).all(|_| {
            // A few words from the middle of a host page.
            (0..4).any(|w| {
                let k = part + 0x1040 + w * 8;
                // SAFETY: a mapped page of the title's and our view of it.
                unsafe { ((at + k) as *const u64).read_volatile() != ((page + k) as *const u64).read_volatile() }
            }) && {
                std::thread::yield_now();
                true
            }
        })
    })
}

static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Says which pages changed, and writes the trail for the first few times.
fn tell(changed: &[Changed], when: &str) {
    static FOUND: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let found = FOUND.fetch_add(changed.len() as u64, Relaxed);
    let mut text = format!("pages={}\nseen={when}\n", changed.len());
    for (n, c) in changed.iter().enumerate() {
        let part = c.parts.trailing_zeros() as usize * (PAGE / PARTS);
        // SAFETY: our view of a page of a section that lives (the caller holds it).
        let bytes: [u8; 32] = unsafe { ((c.page + part) as *const [u8; 32]).read_volatile() };
        let line = format!(
            "page {:#x}/{:#x} title {:#x} parts {:016b} read {:.3} s before, source {:#x}, now {:02x?}",
            c.key.0, c.key.1, c.at, c.parts, c.after.as_secs_f64(), c.source, bytes
        );
        if n < 200 {
            text.push_str(&line);
            text.push('\n');
        }
        if found + (n as u64) < 60 {
            tracing::warn!("VICTORY_CRASH_TRAIL_CHECK: changed after its read ({when}): {line}");
        }
    }
    if let Some(folder) = FOLDER.get() {
        let n = WRITTEN.fetch_add(1, Relaxed);
        if n < FILES {
            let file = folder.join(format!("trail-changed-{n}.bin"));
            if let Err(error) = victory_gpu::crash_trail::write_now(&file, &text) {
                tracing::warn!(%error, "the trail of a changed page could not be written");
            }
        }
    }
}

/// Starts the looks: `views` calls its argument with each title view of a
/// page (the title's address, ours) while the page table is held, and
/// returns how many there were.
pub(crate) fn start(folder: PathBuf, views: fn(&mut dyn FnMut(usize, usize)) -> usize) {
    let Some(every) = every() else { return };
    let _ = FOLDER.set(folder);
    tracing::info!(
        every,
        "VICTORY_CRASH_TRAIL_CHECK: streamed texture pages are summed when read, and looked at again every so many seconds and when given away"
    );
    let look = move || {
        for n in 0u64.. {
            std::thread::sleep(Duration::from_secs(every));
            let started = Instant::now();
            let pages = table().as_ref().map(Table::all).unwrap_or_default();
            let mut changed = Vec::new();
            for (key, turn, page, _keep) in &pages {
                // SAFETY: our view of a page `_keep` holds.
                let now = unsafe { sums(*page) };
                changed.extend(table().as_mut().and_then(|t| t.compare(*key, *turn, now)));
            }
            let summed = started.elapsed();
            if !changed.is_empty() {
                changed.sort_by_key(|c| c.key);
                tell(&changed, "still in use");
            }
            let mut wrong = Vec::new();
            let looked = views(&mut |at, page| wrong.extend(differs(at, page).map(|part| (at + part, page + part))));
            if !wrong.is_empty() {
                let some: Vec<String> = wrong.iter().take(8).map(|(at, page)| format!("{at:#x} not {page:#x}")).collect();
                tracing::warn!(views = wrong.len(), "VICTORY_CRASH_TRAIL_CHECK: title addresses show other memory than our tables say: {}", some.join(", "));
            }
            if n < 3 || n.is_multiple_of(6) || !changed.is_empty() || !wrong.is_empty() {
                tracing::info!(
                    pages = pages.len(),
                    changed = changed.len(),
                    views = looked,
                    wrong = wrong.len(),
                    ms = format_args!("{:.0}+{:.0}", summed.as_secs_f64() * 1e3, (started.elapsed() - summed).as_secs_f64() * 1e3),
                    "VICTORY_CRASH_TRAIL_CHECK: looked"
                );
            }
        }
    };
    if let Err(error) = std::thread::Builder::new().name("victory page check".into()).spawn(look) {
        tracing::warn!(%error, "no thread for the page check");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page aligned as the title's are, as our view of it.
    fn page(fill: u8) -> (Vec<u8>, usize) {
        let mut memory = vec![fill; 2 * PAGE];
        let at = (memory.as_mut_ptr() as usize).next_multiple_of(PAGE);
        (memory, at)
    }

    #[test]
    fn a_changed_part_is_found_and_told_once() {
        let (memory, at) = page(7);
        let keep: Arc<dyn Any + Send + Sync> = Arc::new(());
        let mut table = Table::default();
        table.begins((1, 2));
        let turn = table.ends((1, 2), true).expect("the only read ended");
        // SAFETY: the test's memory.
        table.summed((1, 2), turn, unsafe { sums(at) }, at, keep, 0x2d6c_e0000, 9);
        let [(key, turn, _, _)] = table.all()[..] else { panic!("one page") };
        assert_eq!(table.compare(key, turn, unsafe { sums(at) }), None);
        // One bit in the sixth 4 KiB.
        unsafe { *((at + 5 * 4096 + 77) as *mut u8) ^= 1 };
        let changed = table.compare(key, turn, unsafe { sums(at) }).expect("found");
        assert_eq!((changed.parts, changed.at, changed.source), (1 << 5, 0x2d6c_e0000, 9));
        assert_eq!(table.compare(key, turn, unsafe { sums(at) }), None, "known by its new sums");
        drop(memory);
    }

    #[test]
    fn a_page_is_not_judged_while_it_is_read() {
        let (_memory, at) = page(1);
        let keep: Arc<dyn Any + Send + Sync> = Arc::new(());
        let mut table = Table::default();
        table.begins((1, 1));
        table.begins((1, 1));
        assert_eq!(table.ends((1, 1), true), None, "another read is under way");
        assert!(table.all().is_empty());
        let turn = table.ends((1, 1), true).expect("the last one ended");
        let before = unsafe { sums(at) };
        // A read that began before the sums came makes them useless.
        table.begins((1, 1));
        table.summed((1, 1), turn, before, at, keep.clone(), 0, 0);
        assert!(table.all().is_empty());
        let turn = table.ends((1, 1), true).unwrap();
        table.summed((1, 1), turn, before, at, keep, 0, 0);
        assert_eq!(table.all().len(), 1);
        // Sums worked out at an earlier turn say nothing.
        unsafe { *(at as *mut u8) = 2 };
        let now = unsafe { sums(at) };
        assert_eq!(table.compare((1, 1), turn - 1, now), None);
        assert!(table.compare((1, 1), turn, now).is_some());
    }

    #[test]
    fn a_page_of_another_kind_is_forgotten() {
        let mut table = Table::default();
        table.begins((3, 3));
        assert_eq!(table.ends((3, 3), false), None);
        assert!(table.0.is_empty());
    }

    #[test]
    fn a_page_is_a_texture_until_another_owner_takes_it() {
        let key = (0x7e57, 1);
        assert!(!is_texture(key));
        gpu_shows(key);
        assert!(is_texture(key));
        given(key);
        assert!(!is_texture(key), "still shown where the texture was, but another's");
    }

    #[test]
    fn a_view_of_other_memory_is_seen() {
        let ((_a, at), (_b, page_at)) = (page(5), page(5));
        assert_eq!(differs(at, page_at), None);
        unsafe { *((page_at + 2 * HOST + 0x1048) as *mut u8) = 6 };
        assert_eq!(differs(at, page_at), Some(2 * HOST));
    }
}
