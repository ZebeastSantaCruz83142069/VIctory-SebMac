//! mac: what the frame line's `upload_ms` and `heap_sync` are made of
//! (`VICTORY_GPU=metal`). Both run on the thread that calls
//! `ExecuteCommandLists` (`super::queue::execute`), before a submission, so
//! their time is the GPU's idle time whenever the CPU side is the slower
//! one. Two info lines beside "metal frame summary", per frame:
//!
//! - "metal upload split": the look through the viewed textures, the first
//!   phase (trackers, dirty pages, and inside it the checksums of untracked
//!   memory, whole copies), the second (hashing and detiling, the wall time
//!   of the parallel part), the later looks of a frame for textures bound
//!   since (`refresh_untried`); the textures looked at, those with work, a
//!   first upload or an upload again, and the upload commands. With
//!   `VICTORY_METAL_DELIVERY_LOG=1` it also reports how many frames elapsed
//!   between making a texture view and binding it in a heap. With
//!   `VICTORY_METAL_BG_REFRESH=1` it reports the background look's own time
//!   and what the first submission of a frame waited for it.
//! - "metal heap sync split": the takings of told slots, the slots told,
//!   those whose record had changed (made again: to no view, to a view), and
//!   the time taking the marks, finding the mapped ranges, comparing and
//!   writing the changed ones (the wall time of the parallel part).
//!
//! Only the optional view-to-bind counts need a shared table.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// The counters, in this order.
#[derive(Clone, Copy)]
pub(crate) enum C {
    /// `refresh_viewed`: its look through `VIEWED` (ns).
    ScanNs,
    /// Its first phase, `take_dirty` of each (ns), the checksums included.
    Phase1Ns,
    /// `sampled_sum` of untracked memory (ns), their number and bytes.
    SumNs,
    Sums,
    SumBytes,
    /// Its second phase, the parallel hashing and detiling (wall ns).
    DetileNs,
    /// `refresh_untried` whole (ns) and the textures it had work for.
    UntriedNs,
    UntriedTextures,
    /// Textures `refresh_viewed` looked at, those with work, of them never
    /// uploaded before and uploaded again.
    Looked,
    Work,
    First,
    Again,
    /// Upload commands recorded (a subresource or a band of rows each).
    Commands,
    /// `VICTORY_METAL_BG_REFRESH=1`: the background look's time (ns), the
    /// looks, and what a frame's first submission waited for one (ns).
    BgNs,
    BgLooks,
    BgWaitNs,
    /// Frames from a texture's view being made to its first slot in a heap:
    /// the same frame, the next, 2-3, 4-15, 16 or more later, and no view
    /// call seen for its memory (a placed view, or made before the table).
    Lead0,
    Lead1,
    Lead2,
    Lead4,
    Lead16,
    LeadUnknown,
    /// Heap syncs: takings of told slots, slots told (in mapped ranges),
    /// slots whose record changed, of them made no view and made a view.
    Takings,
    Told,
    Changed,
    Cleared,
    Written,
    /// Heap syncs: taking the marks, the mapped ranges, the comparing and
    /// the writing of the changed (wall ns of the parallel part).
    TakeNs,
    RangesNs,
    SyncNs,
    /// Of `SyncNs`, summed over the workers: the changed slots' writing.
    ChangedNs,
    /// `VICTORY_HEAP_SYNC_REPORT=1`: of the slots made a view, those whose
    /// view record was made into a slot before ([`seen_before`]).
    SeenBefore,
    /// Of `UntriedTextures`: those never uploaded before (the others wait
    /// for a finer mip).
    UntriedFirst,
    /// The longest single wait for a background look, and the longest
    /// single later look, of the window (ns; kept by [`longest`]).
    WorstBgWaitNs,
    WorstUntriedNs,
    /// `VICTORY_METAL_BG_NO_WAIT=1`: submissions that left a running
    /// background look to a later one, and those that waited for it all the
    /// same: it held a texture never uploaded (or one that waits for a finer
    /// mip), or one the submission's own later look was to upload.
    BgLeft,
    BgWaitedFirst,
    BgWaitedShared,
    /// The slots a heap sync made, by what they were made ([`kind`]; in
    /// its order, [`C::KindEmpty`] first).
    KindEmpty,
    KindTexture,
    KindBuffer,
    KindConstants,
    KindSampler,
    /// A texture's memory key asked for a slot ([`timed_memory_key`]): the
    /// calls (counted by [`MEMORY_KEY_EVERY`]), those timed and their time.
    MemoryKeyCalls,
    MemoryKeyTimed,
    MemoryKeyTimedNs,
    /// Of the slots made a view, those of the view records sampled
    /// ([`recent_sampled`]), and of those the ones made into a slot within
    /// the last [`RECENT_FRAMES`] frames ([`seen_recently`]).
    RecentSampled,
    RecentSeen,
    /// `VICTORY_HEAP_SYNC_CACHE=1` (`crate::descriptor::metal`, `made`): the
    /// slots whose view record was asked of what is kept, those written
    /// from it, and those found kept but no longer good (their wrap
    /// released).
    MadeAsked,
    MadeFound,
    MadeStale,
    /// A view slot's making (its entry made and written), timed every
    /// [`TIMED_EVERY`]th time a thread makes one ([`kind_timer`]), by what
    /// it was made ([`kind`]; in its order): the time of the timed ones.
    KindNsEmpty,
    KindNsTexture,
    KindNsBuffer,
    KindNsConstants,
    KindNsSampler,
    /// `VICTORY_HEAP_SYNC_CACHE=1`: the time of the timed askings that were
    /// answered (the asking and the slot's writing from what was kept), and
    /// the buffer and constant buffer views made and not kept, by why
    /// (`crate::descriptor::metal`, `unkept`; in its order from 1).
    KeptNs,
    UnkeptTyped,
    UnkeptPart,
    UnkeptNoWrap,
    /// The timed makings' parts, all kinds together ([`parts_timed`]): the
    /// entry made from the view, its address words and stride, and the
    /// slot's writing (its bookkeeping and the tables).
    PartEntryNs,
    PartWordsNs,
    PartWriteNs,
}

const COUNTERS: usize = C::PartWriteNs as usize + 1;

/// A timed making took `entry` to make its entry, `words` for its address
/// words and stride, and `write` to write the slot.
pub(crate) fn parts_timed(entry: std::time::Duration, words: std::time::Duration, write: std::time::Duration) {
    add(C::PartEntryNs, entry.as_nanos() as u64);
    add(C::PartWordsNs, words.as_nanos() as u64);
    add(C::PartWriteNs, write.as_nanos() as u64);
}

/// The asking timed from `started` was answered and its slot written.
pub(crate) fn kept_timed(started: std::time::Instant) {
    since(C::KeptNs, started);
}

/// A buffer or constant buffer view was made and not kept, for `why` (1 a
/// typed view, 2 a wrap holds part of it, 3 no wrap holds it).
pub(crate) fn add_unkept(why: u8) {
    if (1..=3).contains(&why) {
        add_at(C::UnkeptTyped as usize + usize::from(why) - 1, 1);
    }
}

fn add_at(at: usize, n: u64) {
    N[at].fetch_add(n, Ordering::Relaxed);
}

thread_local! {
    static MAKINGS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Before a view slot is made: the clock's reading every [`TIMED_EVERY`]th
/// time on this thread, none otherwise (a reading costs about what a buffer
/// slot's making does), and none at all without [`detail`].
pub(crate) fn kind_timer() -> Option<std::time::Instant> {
    if !detail() {
        return None;
    }
    let n = MAKINGS.with(|c| {
        let n = c.get().wrapping_add(1);
        c.set(n);
        n
    });
    n.is_multiple_of(TIMED_EVERY).then(std::time::Instant::now)
}

/// The slot timed from `started` was made a `kind`.
pub(crate) fn kind_timed(started: std::time::Instant, kind: u8) {
    N[C::KindNsEmpty as usize + usize::from(kind).min(kind::COUNT - 1)].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// A making in this many is timed ([`kind_timer`]).
const TIMED_EVERY: u32 = 64;

/// Adds a heap sync's slots asked of what is kept, found there and found
/// no longer good, once for the sync.
pub(crate) fn add_made(asked: u64, found: u64, stale: u64) {
    if asked != 0 {
        add(C::MadeAsked, asked);
        add(C::MadeFound, found);
        add(C::MadeStale, stale);
    }
}

/// What a heap sync made a slot, for its counts ([`add_kinds`]).
pub(crate) mod kind {
    /// Unwritten, cleared, a null view, or a view nothing was made for.
    pub(crate) const EMPTY: u8 = 0;
    pub(crate) const TEXTURE: u8 = 1;
    pub(crate) const BUFFER: u8 = 2;
    pub(crate) const CONSTANTS: u8 = 3;
    pub(crate) const SAMPLER: u8 = 4;
    pub(crate) const COUNT: usize = 5;
}

/// Adds a heap sync's slots by kind (`tally[kind]`), once for the sync:
/// its threads do not write one counter slot by slot.
pub(crate) fn add_kinds(tally: &[u64; kind::COUNT]) {
    for (k, &n) in tally.iter().enumerate() {
        if n != 0 {
            N[C::KindEmpty as usize + k].fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// A call in this many is timed by [`timed_memory_key`].
const MEMORY_KEY_EVERY: u32 = 64;

/// `f` (a texture's memory key asked for a slot), every
/// [`MEMORY_KEY_EVERY`]th call of a thread timed: a clock read costs about
/// what the key does, so timing each would double what it measures. The
/// counts are added with the timed call, so up to that many calls a thread
/// are not counted yet.
pub(crate) fn timed_memory_key<T>(f: impl FnOnce() -> T) -> T {
    thread_local! {
        static CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    let n = CALLS.with(|c| {
        let n = c.get().wrapping_add(1);
        c.set(n);
        n
    });
    if !n.is_multiple_of(MEMORY_KEY_EVERY) {
        return f();
    }
    let started = std::time::Instant::now();
    let out = f();
    since(C::MemoryKeyTimedNs, started);
    add(C::MemoryKeyTimed, 1);
    add(C::MemoryKeyCalls, u64::from(MEMORY_KEY_EVERY));
    out
}

/// The frames a view record counts as made lately for ([`seen_recently`]).
pub(crate) const RECENT_FRAMES: u32 = 8;
/// View records by their index, every 8th one ([`recent_sampled`]): the
/// record last made into a slot from that place and the frame it was. Two
/// sampled records share a place only 524,288 indices apart.
const RECENT_SLOTS: usize = 1 << 16;
static RECENT_KEY: [AtomicU64; RECENT_SLOTS] = [const { AtomicU64::new(0) }; RECENT_SLOTS];
static RECENT_FRAME: [std::sync::atomic::AtomicU32; RECENT_SLOTS] = [const { std::sync::atomic::AtomicU32::new(0) }; RECENT_SLOTS];

/// `VICTORY_HEAP_SYNC_STATS=1` (log only, off by default): the heap sync's
/// counts and timings that cost it something for every slot, or every 64th:
/// which view records were made into a slot lately ([`seen_recently`]: two
/// exchanges in tables of 768 KiB a sampled slot), and what a slot's making
/// takes by kind ([`kind_timer`]: four readings of the clock). Without it
/// their parts of the "metal heap sync split" line are left out. The slots
/// made are the same.
pub(crate) fn detail() -> bool {
    #[cfg(test)]
    if let Some(on) = DETAIL_TEST.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_HEAP_SYNC_STATS");
        if on {
            tracing::info!("VICTORY_HEAP_SYNC_STATS=1: the heap sync counts the view records made lately and times every 64th slot's making (log only)");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// The switch for this thread's heap syncs.
    pub(crate) static DETAIL_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether the view record `key` (generation << 32 | index) is one the
/// heap sync asks [`seen_recently`] about: every 8th index, all of whose
/// makings are then asked, so the share among them is the share among all.
pub(crate) fn recent_sampled(key: u64) -> bool {
    key & 7 == 0
}

/// Whether the sampled view record `key` was made into a slot within the
/// last [`RECENT_FRAMES`] frames before `frame` (or earlier in it); it is
/// remembered as made in `frame`. What a table of made entries by view
/// record, emptied of what was not used for that long, would have answered.
pub(crate) fn seen_recently(key: u64, frame: u64) -> bool {
    let at = (key as u32 >> 3) as usize & (RECENT_SLOTS - 1);
    let was = RECENT_KEY[at].swap(key, Ordering::Relaxed);
    let then = RECENT_FRAME[at].swap(frame as u32, Ordering::Relaxed);
    was == key && (frame as u32).wrapping_sub(then) <= RECENT_FRAMES
}

/// Keeps `ns` in `c` if it is the window's longest.
pub(crate) fn longest(c: C, ns: u64) {
    N[c as usize].fetch_max(ns, Ordering::Relaxed);
}

/// `VICTORY_HEAP_SYNC_REPORT=1` (log only, off by default): the heap sync
/// counts, among the slots it makes a view, those whose view record (its
/// index and generation) it made into some slot before. Most of a heap
/// sync's time is making changed slots, and the title builds its tables anew
/// each frame from the same views: the count says how much of that a table
/// of made entries by view record could answer, before one is written.
pub(crate) fn report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_HEAP_SYNC_REPORT");
        if on {
            tracing::info!(
                "VICTORY_HEAP_SYNC_REPORT=1: the heap sync counts the slots made a view whose view record was made before (the frame line's \"metal heap sync split\"; counts only)"
            );
        }
        on
    })
}

/// View records made into a slot, by a hash of their key: a direct-mapped
/// table, so a record pushed out by another counts as not seen.
const SEEN_SLOTS: usize = 1 << 16;
static SEEN: [AtomicU64; SEEN_SLOTS] = [const { AtomicU64::new(0) }; SEEN_SLOTS];

/// Where `key` lies in a table of `slots` (a power of two) entries.
fn seen_slot(key: u64, slots: usize) -> usize {
    (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & (slots - 1)
}

/// Whether the view record `key` (never 0) was made into a slot before,
/// as far as the table remembers; it is remembered now.
pub(crate) fn seen_before(key: u64) -> bool {
    SEEN[seen_slot(key, SEEN_SLOTS)].swap(key, Ordering::Relaxed) == key
}
static N: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

pub(crate) fn add(c: C, n: u64) {
    N[c as usize].fetch_add(n, Ordering::Relaxed);
}

/// Adds the time since `since` to `c`.
pub(crate) fn since(c: C, since: std::time::Instant) {
    add(c, since.elapsed().as_nanos() as u64);
}

/// Texture memory whose shader resource view a call made, and the frame of
/// the latest call, taken at the texture's first slot in a heap. Both
/// callers check `delivery_log::on()` before collecting this information.
static VIEWS_MADE: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);
/// Entries the table keeps: views made and never bound are forgotten past it.
const VIEWS_KEPT: usize = 1 << 16;

/// A shader resource view of the texture at `memory` was made by a call.
pub(crate) fn view_made(memory: usize) {
    let mut made = VIEWS_MADE.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(HashMap::new);
    if made.len() >= VIEWS_KEPT {
        made.clear();
    }
    made.insert(memory, crate::frame::current());
}

/// The texture at `memory`, never uploaded, takes its first slot in a heap.
pub(crate) fn first_bound(memory: usize) {
    let at = VIEWS_MADE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&memory));
    add(lead_bucket(at.map(|at| crate::frame::current().saturating_sub(at))), 1);
}

fn lead_bucket(frames: Option<u64>) -> C {
    match frames {
        None => C::LeadUnknown,
        Some(0) => C::Lead0,
        Some(1) => C::Lead1,
        Some(2..=3) => C::Lead2,
        Some(4..=15) => C::Lead4,
        Some(_) => C::Lead16,
    }
}

/// The counters since the last call.
fn take() -> [u64; COUNTERS] {
    std::array::from_fn(|i| N[i].swap(0, Ordering::Relaxed))
}

/// The two lines' texts for `frames` frames of `taken`.
fn lines(t: &[u64; COUNTERS], frames: f64, detail: bool, delivery: bool) -> (String, String) {
    let frames = frames.max(1.0);
    let ms = |c: C| t[c as usize] as f64 / 1e6 / frames;
    let n = |c: C| t[c as usize] as f64 / frames;
    let lead = if delivery {
        format!(
            "first bound frames after the view: same {:.2}, next {:.2}, 2-3 {:.2}, 4-15 {:.2}, 16+ {:.2}, no view call {:.2}; ",
            n(C::Lead0),
            n(C::Lead1),
            n(C::Lead2),
            n(C::Lead4),
            n(C::Lead16),
            n(C::LeadUnknown),
        )
    } else {
        String::new()
    };
    let upload = format!(
        "scan {:.2} ms, phase 1 {:.2} ms (of it checksums {:.2} ms: {:.1} textures, {:.2} MB), detile {:.2} ms, later looks {:.2} ms \
         ({:.1} textures); looked at {:.1}, with work {:.1} (first {:.1}, again {:.1}), commands {:.1}; \
         {lead}background look {:.2} ms/{:.2}, \
         waited for {:.2} ms; longest single wait {:.2} ms, longest single later look {:.2} ms; later looks' textures never \
         uploaded {:.1}; running background looks left to a later submission {:.2}, waited for a first upload {:.2}, for a \
         texture of the later look {:.2}",
        ms(C::ScanNs),
        ms(C::Phase1Ns),
        ms(C::SumNs),
        n(C::Sums),
        n(C::SumBytes) / 1048576.0,
        ms(C::DetileNs),
        ms(C::UntriedNs),
        n(C::UntriedTextures),
        n(C::Looked),
        n(C::Work),
        n(C::First),
        n(C::Again),
        n(C::Commands),
        ms(C::BgNs),
        n(C::BgLooks),
        ms(C::BgWaitNs),
        // The two longest are of the window, not per frame.
        t[C::WorstBgWaitNs as usize] as f64 / 1e6,
        t[C::WorstUntriedNs as usize] as f64 / 1e6,
        n(C::UntriedFirst),
        n(C::BgLeft),
        n(C::BgWaitedFirst),
        n(C::BgWaitedShared),
    );
    // (Counted and timed with `VICTORY_HEAP_SYNC_STATS=1` alone: [`detail`].)
    let sampled = if detail {
        format!(
            "of the view records sampled (every 8th index) {:.0}% were made into a slot in the last 8 frames ({:.0} of {:.0}); ",
            100.0 * t[C::RecentSeen as usize] as f64 / t[C::RecentSampled as usize].max(1) as f64,
            n(C::RecentSeen),
            n(C::RecentSampled),
        )
    } else {
        String::new()
    };
    let by_kind = if detail {
        format!(
            "a view slot's making by kind, about ms (every 64th timed, the clock's own time in it): texture {:.2}, buffer {:.2}, \
             constants {:.2}, sampler {:.2}, empty or null {:.2}; asked and written from what was kept, about {:.2} ms (timed the same way); ",
            // The timed makings' time for all the makings.
            ms(C::KindNsTexture) * f64::from(TIMED_EVERY),
            ms(C::KindNsBuffer) * f64::from(TIMED_EVERY),
            ms(C::KindNsConstants) * f64::from(TIMED_EVERY),
            ms(C::KindNsSampler) * f64::from(TIMED_EVERY),
            ms(C::KindNsEmpty) * f64::from(TIMED_EVERY),
            ms(C::KeptNs) * f64::from(TIMED_EVERY),
        )
    } else {
        String::new()
    };
    let parts = if detail {
        format!(
            "; of the makings' time, about ms: the entry {:.2}, its address words and stride {:.2}, the slot's writing {:.2}",
            ms(C::PartEntryNs) * f64::from(TIMED_EVERY),
            ms(C::PartWordsNs) * f64::from(TIMED_EVERY),
            ms(C::PartWriteNs) * f64::from(TIMED_EVERY),
        )
    } else {
        String::new()
    };
    let heap = format!(
        "takings {:.1}, told {:.0}, changed {:.0} (to no view {:.0}, to a view {:.0}); take {:.2} ms, ranges {:.2} ms, compare and \
         write {:.2} ms (the changed ones {:.2} ms over the workers); to a view whose record was made before {:.0} (counted with \
         VICTORY_HEAP_SYNC_REPORT=1); slots made, by kind: texture {:.0}, buffer {:.0}, constants {:.0}, sampler {:.0}, empty or \
         null {:.0}; memory key {:.0} calls, about {:.3} ms (every 64th timed, the clock's own time in it); {sampled}written from what was kept \
         (VICTORY_HEAP_SYNC_CACHE=1) {:.0} of {:.0} asked, {:.1} kept ones dropped for a wrap released; {by_kind}buffer and constant \
         views made and not kept: typed {:.0}, in part of a wrap {:.0}, in no wrap {:.0}{parts}",
        n(C::Takings),
        n(C::Told),
        n(C::Changed),
        n(C::Cleared),
        n(C::Written),
        ms(C::TakeNs),
        ms(C::RangesNs),
        ms(C::SyncNs),
        ms(C::ChangedNs),
        n(C::SeenBefore),
        n(C::KindTexture),
        n(C::KindBuffer),
        n(C::KindConstants),
        n(C::KindSampler),
        n(C::KindEmpty),
        n(C::MemoryKeyCalls),
        // The timed calls' mean over all the calls.
        ms(C::MemoryKeyTimedNs) * t[C::MemoryKeyCalls as usize] as f64 / t[C::MemoryKeyTimed as usize].max(1) as f64,
        n(C::MadeFound),
        n(C::MadeAsked),
        n(C::MadeStale),
        n(C::UnkeptTyped),
        n(C::UnkeptPart),
        n(C::UnkeptNoWrap),
    );
    (upload, heap)
}

/// Logs both lines for the `frames` frames since the last call.
pub(crate) fn log(frames: f64) {
    let (upload, heap) = lines(&take(), frames, detail(), crate::delivery_log::on());
    tracing::info!("metal upload split (per frame): {upload}");
    tracing::info!("metal heap sync split (per frame): {heap}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lead_goes_to_its_bucket() {
        let bucket = |f| lead_bucket(f) as usize;
        assert_eq!(bucket(None), C::LeadUnknown as usize);
        assert_eq!(bucket(Some(0)), C::Lead0 as usize);
        assert_eq!(bucket(Some(1)), C::Lead1 as usize);
        assert_eq!(bucket(Some(3)), C::Lead2 as usize);
        assert_eq!(bucket(Some(15)), C::Lead4 as usize);
        assert_eq!(bucket(Some(16)), C::Lead16 as usize);
    }

    #[test]
    fn first_binding_counts_are_only_reported_with_delivery_logging() {
        let mut t = [0; COUNTERS];
        t[C::Lead0 as usize] = 3;
        t[C::LeadUnknown as usize] = 1;
        for detail in [false, true] {
            let (plain, heap) = lines(&t, 2.0, detail, false);
            let (logged, same_heap) = lines(&t, 2.0, detail, true);
            assert!(plain.contains("commands 0.0; background look "), "{plain}");
            let lead = "first bound frames after the view: same 1.50, next 0.00, 2-3 0.00, 4-15 0.00, 16+ 0.00, no view call 0.50; ";
            assert!(logged.contains(lead), "{logged}");
            assert_eq!(logged.replace(lead, ""), plain);
            assert_eq!(same_heap, heap);
        }
    }

    #[test]
    fn the_lines_give_each_part_per_frame() {
        let mut t = [0u64; COUNTERS];
        t[C::ScanNs as usize] = 4_000_000;
        t[C::Looked as usize] = 10;
        t[C::Told as usize] = 200;
        t[C::Changed as usize] = 50;
        t[C::SyncNs as usize] = 3_000_000;
        let (upload, heap) = lines(&t, 2.0, true, false);
        assert!(upload.starts_with("scan 2.00 ms, phase 1 0.00 ms"), "{upload}");
        assert!(upload.contains("looked at 5.0, with work 0.0"), "{upload}");
        // The longest wait and later look are the window's own, not divided by its frames.
        t[C::WorstBgWaitNs as usize] = 31_000_000;
        t[C::WorstUntriedNs as usize] = 7_500_000;
        t[C::UntriedFirst as usize] = 3;
        t[C::BgLeft as usize] = 1;
        let upload = lines(&t, 2.0, true, false).0;
        assert!(upload.contains("longest single wait 31.00 ms, longest single later look 7.50 ms; later looks' textures never uploaded 1.5; "), "{upload}");
        assert!(upload.ends_with("left to a later submission 0.50, waited for a first upload 0.00, for a texture of the later look 0.00"), "{upload}");
        assert!(heap.starts_with("takings 0.0, told 100, changed 25 "), "{heap}");
        assert!(heap.contains("compare and write 1.50 ms"), "{heap}");
        assert!(heap.contains("whose record was made before 0 (counted with"), "{heap}");
        t[C::SeenBefore as usize] = 40;
        assert!(lines(&t, 2.0, true, false).1.contains("whose record was made before 20 "));
        // By kind per frame; the key's time is the timed calls' mean over all calls; the share is of the sampled.
        let mut tally = [0u64; kind::COUNT];
        tally[usize::from(kind::TEXTURE)] = 30;
        tally[usize::from(kind::EMPTY)] = 4;
        for (k, n) in tally.iter().enumerate() {
            t[C::KindEmpty as usize + k] = *n;
        }
        t[C::KindSampler as usize] = 2;
        t[C::MemoryKeyCalls as usize] = 640;
        t[C::MemoryKeyTimed as usize] = 10;
        t[C::MemoryKeyTimedNs as usize] = 5_000;
        t[C::RecentSampled as usize] = 8;
        t[C::RecentSeen as usize] = 6;
        let heap = lines(&t, 2.0, true, false).1;
        assert!(heap.contains("by kind: texture 15, buffer 0, constants 0, sampler 1, empty or null 2; memory key 320 calls, about 0.160 ms "), "{heap}");
        assert!(heap.contains("75% were made into a slot in the last 8 frames (3 of 4); "), "{heap}");
        assert!(heap.contains("written from what was kept (VICTORY_HEAP_SYNC_CACHE=1) 0 of 0 asked, 0.0 kept ones dropped for a wrap released; "), "{heap}");
        t[C::MadeAsked as usize] = 100;
        t[C::MadeFound as usize] = 80;
        t[C::MadeStale as usize] = 3;
        // A kind's time is its timed makings' time for all its makings: 64 times it.
        t[C::KindNsTexture as usize] = 50_000;
        t[C::KindNsBuffer as usize] = 12_500;
        let heap = lines(&t, 2.0, true, false).1;
        assert!(heap.contains("(VICTORY_HEAP_SYNC_CACHE=1) 40 of 50 asked, 1.5 kept ones dropped for a wrap released; "), "{heap}");
        assert!(heap.contains("the clock's own time in it): texture 1.60, buffer 0.40, constants 0.00, sampler 0.00, empty or null 0.00; "), "{heap}");
        t[C::KeptNs as usize] = 25_000;
        add_unkept(0);
        add_unkept(9);
        t[C::UnkeptTyped as usize] = 6;
        t[C::UnkeptNoWrap as usize] = 2;
        let heap = lines(&t, 2.0, true, false).1;
        assert!(
            heap.contains("from what was kept, about 0.80 ms (timed the same way); buffer and constant views made and not kept: typed 3, in part of a wrap 0, in no wrap 1; "),
            "{heap}"
        );
        t[C::PartEntryNs as usize] = 25_000;
        t[C::PartWriteNs as usize] = 50_000;
        assert!(lines(&t, 2.0, true, false).1.ends_with("of the makings' time, about ms: the entry 0.80, its address words and stride 0.00, the slot's writing 1.60"));
        // Without `VICTORY_HEAP_SYNC_STATS=1` what is neither counted nor timed is not said.
        let plain = lines(&t, 2.0, false, false).1;
        assert!(!plain.contains("sampled") && !plain.contains("by kind, about ms") && !plain.contains("the makings' time"), "{plain}");
        assert!(plain.contains("the clock's own time in it); written from what was kept (VICTORY_HEAP_SYNC_CACHE=1) 40 of 50 asked"), "{plain}");
        assert!(plain.ends_with("released; buffer and constant views made and not kept: typed 3, in part of a wrap 0, in no wrap 1"), "{plain}");
    }

    /// A thread's every 64th making is timed, and its time goes to its kind.
    #[test]
    fn a_making_in_sixty_four_is_timed_by_its_kind() {
        std::thread::spawn(|| {
            // Without the switch none is, and the thread's count stands still.
            DETAIL_TEST.set(Some(false));
            assert!((0..200).all(|_| kind_timer().is_none()));
            assert_eq!(MAKINGS.get(), 0);
            DETAIL_TEST.set(Some(true));
            let before = N[C::KindNsBuffer as usize].load(Ordering::Relaxed);
            let timed: Vec<bool> = (0..128).map(|_| kind_timer().is_some()).collect();
            assert_eq!(timed.iter().filter(|&&t| t).count(), 2);
            assert!(timed[63] && timed[127]);
            kind_timed(std::time::Instant::now() - std::time::Duration::from_micros(5), kind::BUFFER);
            assert!(N[C::KindNsBuffer as usize].load(Ordering::Relaxed) >= before + 5_000);
        })
        .join()
        .unwrap();
    }

    /// A sampled view record counts as made lately from its second making
    /// on, for eight frames after the last one, and not once another record
    /// took its place or it was left for longer.
    #[test]
    fn a_view_record_is_made_lately_for_eight_frames_after_its_last_making() {
        // Indices of this test's own (the table's last places, which other tests' few views do not reach): every 8th
        // is sampled.
        let key = |generation: u64, index: u64| generation << 32 | index;
        let a = key(3, 0x7_fff8);
        assert!(recent_sampled(a) && !recent_sampled(a + 1) && recent_sampled(key(9, 0)));
        assert!(!seen_recently(a, 100), "never made");
        assert!(seen_recently(a, 100), "again in the frame");
        assert!(seen_recently(a, 108), "eight frames later");
        assert!(!seen_recently(a, 117), "nine frames later");
        assert!(seen_recently(a, 118));
        // The record at that index made anew (another generation) is another record.
        assert!(!seen_recently(key(4, 0x7_fff8), 118));
        assert!(!seen_recently(a, 119), "its place was taken");
        // Its neighbour among the sampled has a place of its own.
        assert!(!seen_recently(key(3, 0x7_fff0), 119));
        assert!(seen_recently(a, 120));
    }

    /// Every 64th call of a thread is timed, and the calls are counted with it.
    #[test]
    fn a_memory_key_call_in_sixty_four_is_timed() {
        std::thread::spawn(|| {
            let before = (N[C::MemoryKeyCalls as usize].load(Ordering::Relaxed), N[C::MemoryKeyTimed as usize].load(Ordering::Relaxed));
            let sum: u32 = (0..200).map(|i| timed_memory_key(|| i)).sum();
            assert_eq!(sum, 199 * 200 / 2, "each call's own result");
            let after = (N[C::MemoryKeyCalls as usize].load(Ordering::Relaxed), N[C::MemoryKeyTimed as usize].load(Ordering::Relaxed));
            // (Other tests' threads may add theirs meanwhile.)
            assert!(after.0 >= before.0 + 192 && after.1 >= before.1 + 3, "{before:?} {after:?}");
        })
        .join()
        .unwrap();
    }

    /// A record is seen from its second making on, until another record of
    /// the same place in the table pushes it out.
    #[test]
    fn a_view_record_is_seen_from_its_second_making() {
        // Keys of this test's own: other tests' syncs do not use them.
        let key = 0x7fff_fff1_0000_0001u64;
        assert!(!seen_before(key));
        assert!(seen_before(key));
        assert!(seen_before(key));
        let other = (2..u64::MAX).map(|g| g << 32 | 1).find(|&k| k != key && seen_slot(k, SEEN_SLOTS) == seen_slot(key, SEEN_SLOTS)).unwrap();
        assert!(!seen_before(other));
        assert!(!seen_before(key), "pushed out");
        assert!(seen_slot(key, 16) < 16);
    }
}
