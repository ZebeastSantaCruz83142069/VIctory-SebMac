//! mac: what a move of slot mirroring off the recording path would meet
//! (`VICTORY_MIRROR_COVER=1`, off by default; the counts asked before P1
//! and P1a in the 12 December review of the Close path). It changes no
//! behaviour: it counts.
//!
//! Two counts:
//!
//! - **Cover (P1).** A recording thread mirrors the heap slots a draw reads
//!   that differ from their mirrored key (`MetalHeap::sync_indices`, called
//!   only from recording). Each such slot is noted here; the next heap sync
//!   before a submission (`descriptor::sync`) says which slots it visits
//!   (`MetalHeap::sync_ranges`: the told slots, the written pages, the
//!   forgotten slots; a whole scan). A noted slot outside them is one the
//!   submission's sync would not have mirrored had the recording thread not
//!   done it: P1 would have to pass it on itself. Slots noted after that
//!   sync began wait for the next one.
//! - **Waits (P1a).** Every shared take of `BUILDING` in `sync_changed`
//!   tries first (`try_read`); when that fails, the take that follows (as
//!   now, blocking) is timed, by the taking thread's kind: a recording
//!   thread, a rayon worker of the heap sync, or another (the submitting
//!   thread). On a recording thread the failed try is a batch P1a would put
//!   off to the submission's sync, with its slots.
//!
//! A line every 5 s (from the submitting thread) gives both, per frame:
//! slots mirrored on recording threads (what P1 moves), put off (what P1a
//! moves) and the waits, as mean, median and the worst frame.

#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock, RwLockReadGuard, TryLockError};
use std::time::{Duration, Instant};

/// Whether `VICTORY_MIRROR_COVER=1` (read once; said once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_MIRROR_COVER");
        if on {
            tracing::info!(
                "VICTORY_MIRROR_COVER=1: slots mirrored while recording, whether the next heap sync covers them, \
                 and the waits for BUILDING by thread, a line every 5 s (counts only)"
            );
        }
        on
    })
}

thread_local! {
    /// Set while a recording thread mirrors (`MetalHeap::sync_indices`).
    static RECORDING: Cell<bool> = const { Cell::new(false) };
}

/// Marks the thread as recording until dropped.
pub(crate) struct Recording(bool);

impl Recording {
    pub(crate) fn enter() -> Self {
        Recording(on() && !RECORDING.with(|r| r.replace(true)))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.0 {
            RECORDING.with(|r| r.set(false));
        }
    }
}

/// The kind of thread that takes `BUILDING`.
#[derive(Clone, Copy)]
enum Kind {
    Recording = 0,
    Rayon = 1,
    Other = 2,
}

fn kind() -> Kind {
    if RECORDING.with(|r| r.get()) {
        Kind::Recording
    } else if rayon::current_thread_index().is_some() {
        Kind::Rayon
    } else {
        Kind::Other
    }
}

// This frame's counts (folded into the window when the frame changes).
static FRAME_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static F_FOUND: AtomicU64 = AtomicU64::new(0);
static F_PUT_OFF_SLOTS: AtomicU64 = AtomicU64::new(0);
static F_PUT_OFF_BATCHES: AtomicU64 = AtomicU64::new(0);
static F_WAIT_NS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
// The window's counts that need no frame.
static W_TAKES: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static W_FAILS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static W_LONGEST_NS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// A shared take of `lock` (`BUILDING`) for `slots` slots: tried first, and
/// when that fails, the blocking take timed by thread kind. Without the
/// switch, the plain blocking take.
pub(crate) fn read<'a>(lock: &'a RwLock<()>, slots: usize) -> RwLockReadGuard<'a, ()> {
    if !on() {
        return lock.read().unwrap_or_else(|e| e.into_inner());
    }
    let k = kind() as usize;
    W_TAKES[k].fetch_add(1, Relaxed);
    match lock.try_read() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            // mac: what the try met (an exclusive holder, or one waiting): the wait is put down to it.
            let met = met();
            let waiting = Instant::now();
            let guard = lock.read().unwrap_or_else(|e| e.into_inner());
            let ns = waiting.elapsed().as_nanos() as u64;
            blame(met, ns);
            W_FAILS[k].fetch_add(1, Relaxed);
            W_LONGEST_NS[k].fetch_max(ns, Relaxed);
            F_WAIT_NS[k].fetch_add(ns, Relaxed);
            if k == Kind::Recording as usize {
                F_PUT_OFF_BATCHES.fetch_add(1, Relaxed);
                F_PUT_OFF_SLOTS.fetch_add(slots as u64, Relaxed);
            }
            guard
        }
    }
}

/// A recording thread's own try of `BUILDING` for `slots` slots under
/// `VICTORY_MIRROR_PUT_OFF=1` (`crate::put_off`): a take when it got the
/// lock, else a failed try whose slots were `put_off` (no wait follows) or
/// taken the blocking way after all (that take is then timed by [`read`]).
pub(crate) fn tried(got: bool, slots: usize, put_off: bool) {
    if !on() {
        return;
    }
    let k = Kind::Recording as usize;
    W_TAKES[k].fetch_add(1, Relaxed);
    if got {
        return;
    }
    W_FAILS[k].fetch_add(1, Relaxed);
    if put_off {
        F_PUT_OFF_BATCHES.fetch_add(1, Relaxed);
        F_PUT_OFF_SLOTS.fetch_add(slots as u64, Relaxed);
    }
}

/// Noted slots by heap (its address): (slot, order noted).
static NOTED: Mutex<Option<HashMap<usize, Vec<(u32, u64)>>>> = Mutex::new(None);
static ORDER: AtomicU64 = AtomicU64::new(0);
/// What the running heap sync visits, by heap: slot ranges.
static VISITED: Mutex<Option<HashMap<usize, Vec<(u32, u32)>>>> = Mutex::new(None);

/// A recording thread mirrors `slots` of heap `heap`.
pub(crate) fn found(heap: usize, slots: &[(u32, u64)]) {
    if !on() || slots.is_empty() {
        return;
    }
    F_FOUND.fetch_add(slots.len() as u64, Relaxed);
    let order = ORDER.fetch_add(1, Relaxed) + 1;
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let list = noted.get_or_insert_with(HashMap::new).entry(heap).or_default();
    // A heap no sync looks at would grow without end: past a bound its noted slots are dropped (and counted).
    if list.len() > 1 << 22 {
        W_DROPPED.fetch_add(list.len() as u64, Relaxed);
        list.clear();
    }
    list.extend(slots.iter().map(|&(i, _)| (i, order)));
}

/// The heap sync visits `ranges` (`[first, end)` slots) of heap `heap`.
pub(crate) fn visited(heap: usize, ranges: &[(u32, u32)]) {
    if !on() || ranges.is_empty() {
        return;
    }
    let mut v = VISITED.lock().unwrap_or_else(|e| e.into_inner());
    v.get_or_insert_with(HashMap::new).entry(heap).or_default().extend_from_slice(ranges);
}

/// Where a heap sync begins: slots noted up to here are its to cover.
pub(crate) fn sync_begins() -> u64 {
    if on() { ORDER.load(Relaxed) } else { 0 }
}

static W_NOTED: AtomicU64 = AtomicU64::new(0);
static W_COVERED: AtomicU64 = AtomicU64::new(0);
static W_UNCOVERED: AtomicU64 = AtomicU64::new(0);
static W_UNCOVERED_NOTHING: AtomicU64 = AtomicU64::new(0);
static W_DROPPED: AtomicU64 = AtomicU64::new(0);

/// The heap sync of heap `heap` (begun at `begun`) is done: its noted slots
/// against what it visited.
pub(crate) fn sync_done(heap: usize, begun: u64) {
    if !on() {
        return;
    }
    let ranges = VISITED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|v| v.remove(&heap))
        .unwrap_or_default();
    let mine: Vec<(u32, u64)> = {
        let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let Some(list) = noted.as_mut().and_then(|n| n.get_mut(&heap)) else { return };
        let (mine, later): (Vec<_>, Vec<_>) = list.drain(..).partition(|&(_, order)| order <= begun);
        *list = later;
        mine
    };
    if mine.is_empty() {
        return;
    }
    let ranges = merged(ranges);
    let covered = mine.iter().filter(|&&(i, _)| inside(&ranges, i)).count() as u64;
    let n = mine.len() as u64;
    W_NOTED.fetch_add(n, Relaxed);
    W_COVERED.fetch_add(covered, Relaxed);
    W_UNCOVERED.fetch_add(n - covered, Relaxed);
    if ranges.is_empty() {
        W_UNCOVERED_NOTHING.fetch_add(n, Relaxed);
    }
}

/// `ranges` as sorted ranges that neither overlap nor touch.
fn merged(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (first, end) in ranges {
        match out.last_mut() {
            Some(last) if first <= last.1 => last.1 = last.1.max(end),
            _ => out.push((first, end)),
        }
    }
    out
}

/// Whether slot `i` lies in one of the `merged` ranges.
fn inside(merged: &[(u32, u32)], i: u32) -> bool {
    let at = merged.partition_point(|&(first, _)| first <= i);
    at > 0 && i < merged[at - 1].1
}

/// mac: who takes `BUILDING` alone, and what the shared takes wait behind
/// (always counted: a few clock reads for each wrap made or released; log
/// only). The waits above say that a recording thread waited; these say for
/// what:
///
/// - **Each exclusive take by its reason** ([`Why`]): how long it waited for
///   the lock (for the shared holders to let go: a heap sync holds it for a
///   whole batch of slots) and how long it held it (a wrap is made under it,
///   and a release makes null the slots of the wrap released).
/// - **Long shared holds**: a heap sync's batches of [`LONG_BATCH`] slots or
///   more, which an exclusive take waits behind, and every shared take that
///   comes after it with it.
/// - **What a failed shared try met** (with `VICTORY_MIRROR_COVER=1`, where
///   the tries are): the reason of the exclusive holder, or, with none
///   holding, of an exclusive take still waiting (the lock lets no new shared
///   take pass a waiting exclusive one). The wait that follows is put down to
///   it ([`blame`]).
///
/// A line every 5 s, and a line for each frame longer than [`SLOW_FRAME`]
/// between the first submissions of two frames (at most [`SLOW_LINES`] a
/// window): that frame's own waits and takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// `metal::memory::wrap_slice`: a mapped view of physical pages enters.
    WrapSlice = 0,
    /// `metal::memory::wrap`: committed memory is wrapped (its Metal buffer made under the lock).
    Wrap = 1,
    /// `metal::memory::unwrap`: memory released or unmapped.
    Unwrap = 2,
    /// `metal::memory::unwrap_deferred`: a mapped view of physical pages goes.
    UnwrapDeferred = 3,
}

const WHYS: usize = 4;
const WHY_NAMES: [&str; WHYS] = ["wrap of a mapped view", "wrap", "unwrap", "unwrap of a mapped view"];
/// A heap sync's batch of this many slots or more is a long shared hold.
pub(crate) const LONG_BATCH: usize = 64;
const SLOW_FRAME: Duration = Duration::from_millis(100);
const SLOW_LINES: u64 = 6;

type Four = [AtomicU64; WHYS];
const fn four() -> Four {
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)]
}

/// The exclusive holder's reason + 1 (0: none holds).
static HOLDER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Exclusive takes now waiting, by reason.
static WAITING: Four = four();
// This frame's (folded when the frame changes) and the window's.
static F_X_TAKES: Four = four();
static F_X_WAIT_NS: Four = four();
static F_X_HOLD_NS: Four = four();
static W_X_WAIT_LONGEST: Four = four();
static W_X_HOLD_LONGEST: Four = four();
/// Shared waits by what the failed try met: held by a reason, behind a waiting one.
static F_BLAME_HELD_NS: Four = four();
static F_BLAME_WAITING_NS: Four = four();
static F_BLAME_NONE_NS: AtomicU64 = AtomicU64::new(0);
/// Long shared holds by holder ([`Shared`]): how many, their time, the longest.
static F_LONG: [[AtomicU64; 2]; 2] = [[AtomicU64::new(0), AtomicU64::new(0)], [AtomicU64::new(0), AtomicU64::new(0)]];
static W_LONG_LONGEST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Who holds `BUILDING` shared for long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shared {
    /// A heap sync's batch of [`LONG_BATCH`] slots or more (`MetalHeap::sync_changed`).
    HeapSync = 0,
    /// A submission's piece while its addresses are resolved and it is queued (`metal::queue`).
    Submission = 1,
}

const SHARED_NAMES: [&str; 2] = ["heap sync batches", "submission pieces"];

/// A long shared hold of `BUILDING`, timed until dropped (made after the
/// lock is taken, so dropped before it is let go).
pub(crate) struct SharedHold(Shared, Instant);

impl SharedHold {
    pub(crate) fn begin(who: Shared) -> Self {
        SharedHold(who, Instant::now())
    }
}

impl Drop for SharedHold {
    fn drop(&mut self) {
        let ns = self.1.elapsed().as_nanos() as u64;
        let who = self.0 as usize;
        F_LONG[who][0].fetch_add(1, Relaxed);
        F_LONG[who][1].fetch_add(ns, Relaxed);
        W_LONG_LONGEST[who].fetch_max(ns, Relaxed);
    }
}

/// An exclusive take that waited this long gets a line, so many a window.
const LONG_WAIT_NS: u64 = 10_000_000;
const LONG_WAIT_LINES: u64 = 4;
static LONG_WAITS_SAID: AtomicU64 = AtomicU64::new(0);

/// The calling thread's number, and its priority within the process.
fn this_thread() -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadPriority};
        // SAFETY: plain calls on our own thread.
        let (id, priority) = unsafe { (GetCurrentThreadId(), GetThreadPriority(GetCurrentThread())) };
        format!("{id} (priority {priority})")
    }
    #[cfg(not(windows))]
    String::new()
}

/// An exclusive hold of `BUILDING`, timed until dropped.
pub(crate) struct Writing<'a> {
    why: usize,
    held: Instant,
    _guard: std::sync::RwLockWriteGuard<'a, ()>,
    /// The thread's place among the frame's threads. Fields go in their
    /// order: it is given up once the lock is let go.
    _first: Option<crate::metal::Raised>,
}

/// An exclusive take of `lock` (`BUILDING`) for `why`: its wait and its hold
/// are counted.
pub(crate) fn write<'a>(lock: &'a RwLock<()>, why: Why) -> Writing<'a> {
    let why = why as usize;
    // Before the wait: shared takes queue behind a waiting one, and it goes on only when its thread gets a core.
    let first = if crate::metal::memory::holder_first() { crate::metal::raised() } else { None };
    let waiting = Instant::now();
    WAITING[why].fetch_add(1, Relaxed);
    let guard = lock.write().unwrap_or_else(|e| e.into_inner());
    WAITING[why].fetch_sub(1, Relaxed);
    HOLDER.store(why as u8 + 1, Relaxed);
    let held = Instant::now();
    let ns = (held - waiting).as_nanos() as u64;
    F_X_TAKES[why].fetch_add(1, Relaxed);
    F_X_WAIT_NS[why].fetch_add(ns, Relaxed);
    W_X_WAIT_LONGEST[why].fetch_max(ns, Relaxed);
    if ns >= LONG_WAIT_NS && LONG_WAITS_SAID.fetch_add(1, Relaxed) < LONG_WAIT_LINES {
        // Which thread it is and how it is ranked: a waiting take keeps the shared ones out.
        tracing::info!(
            waited_ms = format_args!("{:.1}", ns as f64 / 1e6),
            by = WHY_NAMES[why],
            frame = crate::frame::current(),
            thread = %this_thread(),
            "building long wait"
        );
    }
    Writing { why, held, _guard: guard, _first: first }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let ns = self.held.elapsed().as_nanos() as u64;
        F_X_HOLD_NS[self.why].fetch_add(ns, Relaxed);
        W_X_HOLD_LONGEST[self.why].fetch_max(ns, Relaxed);
        // Before the lock is let go (the guard goes after this).
        HOLDER.store(0, Relaxed);
    }
}

/// What a shared try that failed just now met.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Met {
    Held(usize),
    Waiting(usize),
    /// Neither seen: the holder let go meanwhile.
    Nothing,
}

fn met() -> Met {
    match HOLDER.load(Relaxed) {
        0 => (0..WHYS).find(|&w| WAITING[w].load(Relaxed) != 0).map_or(Met::Nothing, Met::Waiting),
        h => Met::Held(usize::from(h) - 1),
    }
}

fn blame(met: Met, ns: u64) {
    match met {
        Met::Held(w) => F_BLAME_HELD_NS[w].fetch_add(ns, Relaxed),
        Met::Waiting(w) => F_BLAME_WAITING_NS[w].fetch_add(ns, Relaxed),
        Met::Nothing => F_BLAME_NONE_NS.fetch_add(ns, Relaxed),
    };
}

/// A frame's exclusive takes and what the shared ones met.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Excl {
    takes: [u64; WHYS],
    wait_ns: [u64; WHYS],
    hold_ns: [u64; WHYS],
    blame_held_ns: [u64; WHYS],
    blame_waiting_ns: [u64; WHYS],
    blame_none_ns: u64,
    /// By [`Shared`].
    long: [u64; 2],
    long_ns: [u64; 2],
}

impl Excl {
    fn taken() -> Self {
        let four = |a: &Four| [a[0].swap(0, Relaxed), a[1].swap(0, Relaxed), a[2].swap(0, Relaxed), a[3].swap(0, Relaxed)];
        Excl {
            takes: four(&F_X_TAKES),
            wait_ns: four(&F_X_WAIT_NS),
            hold_ns: four(&F_X_HOLD_NS),
            blame_held_ns: four(&F_BLAME_HELD_NS),
            blame_waiting_ns: four(&F_BLAME_WAITING_NS),
            blame_none_ns: F_BLAME_NONE_NS.swap(0, Relaxed),
            long: [F_LONG[0][0].swap(0, Relaxed), F_LONG[1][0].swap(0, Relaxed)],
            long_ns: [F_LONG[0][1].swap(0, Relaxed), F_LONG[1][1].swap(0, Relaxed)],
        }
    }

    fn add(&mut self, o: &Excl) {
        for w in 0..WHYS {
            self.takes[w] += o.takes[w];
            self.wait_ns[w] += o.wait_ns[w];
            self.hold_ns[w] += o.hold_ns[w];
            self.blame_held_ns[w] += o.blame_held_ns[w];
            self.blame_waiting_ns[w] += o.blame_waiting_ns[w];
        }
        self.blame_none_ns += o.blame_none_ns;
        for who in 0..2 {
            self.long[who] += o.long[who];
            self.long_ns[who] += o.long_ns[who];
        }
    }

    /// Its parts, each divided by `frames`: by reason "takes, waited ms, held
    /// ms", the long shared holds, and what the shared waits were put down to.
    fn parts(&self, frames: f64) -> String {
        let per = |n: u64| n as f64 / frames;
        let ms = |ns: u64| ns as f64 / 1e6 / frames;
        let takes: Vec<String> = (0..WHYS)
            .map(|w| format!("{} {:.1} takes, waited {:.2} ms, held {:.2} ms", WHY_NAMES[w], per(self.takes[w]), ms(self.wait_ns[w]), ms(self.hold_ns[w])))
            .collect();
        let named = |ns: &[u64; WHYS]| -> String {
            let some: Vec<String> = (0..WHYS).filter(|&w| ns[w] != 0).map(|w| format!("{} {:.2}", WHY_NAMES[w], ms(ns[w]))).collect();
            if some.is_empty() { "none".into() } else { some.join(", ") }
        };
        format!(
            "exclusive takes: {}; long shared holds: {} of {LONG_BATCH} slots or more {:.1}, {:.2} ms, {} {:.1}, {:.2} ms; shared \
             waits ms put down to a holder: {}; to a waiting exclusive take: {}; to neither {:.2}",
            takes.join("; "),
            SHARED_NAMES[0],
            per(self.long[0]),
            ms(self.long_ns[0]),
            SHARED_NAMES[1],
            per(self.long[1]),
            ms(self.long_ns[1]),
            named(&self.blame_held_ns),
            named(&self.blame_waiting_ns),
            ms(self.blame_none_ns),
        )
    }
}

/// The window's exclusive takes and the frames in it; when the frame began
/// (at its first submission); slow-frame lines said in the window.
static EXCL: Mutex<(Excl, u64)> = Mutex::new((
    Excl {
        takes: [0; WHYS],
        wait_ns: [0; WHYS],
        hold_ns: [0; WHYS],
        blame_held_ns: [0; WHYS],
        blame_waiting_ns: [0; WHYS],
        blame_none_ns: 0,
        long: [0; 2],
        long_ns: [0; 2],
    },
    0,
));
static FRAME_BEGAN: Mutex<Option<Instant>> = Mutex::new(None);
static SLOW_SAID: AtomicU64 = AtomicU64::new(0);
static SLOW_UNSAID: AtomicU64 = AtomicU64::new(0);
static X_FRAME_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// The frame changed: its exclusive takes join the window's, and a slow
/// frame gets its line (`shared_ns`: its shared waits by thread kind, with
/// `VICTORY_MIRROR_COVER=1`).
fn fold_exclusive(was: u64, shared_ns: Option<[u64; 3]>) {
    let frame = Excl::taken();
    let lasted = FRAME_BEGAN.lock().unwrap_or_else(|e| e.into_inner()).replace(Instant::now()).map(|began| began.elapsed());
    {
        let mut window = EXCL.lock().unwrap_or_else(|e| e.into_inner());
        window.0.add(&frame);
        window.1 += 1;
    }
    let heap_sync_ns = F_HEAP_SYNC_NS.swap(0, Relaxed);
    if crate::metal::memory::mapping_halves().is_some()
        && let Some(lasted) = lasted
    {
        let side = usize::from(crate::metal::memory::half_b(was));
        HALVES.lock().unwrap_or_else(|e| e.into_inner())[side].add(lasted.as_nanos() as u64, heap_sync_ns, &frame);
    }
    let Some(lasted) = lasted.filter(|&d| d >= SLOW_FRAME) else { return };
    if SLOW_SAID.fetch_add(1, Relaxed) >= SLOW_LINES {
        SLOW_UNSAID.fetch_add(1, Relaxed);
        return;
    }
    tracing::info!("{}", slow_line(was, lasted, shared_ns, &frame));
}

fn slow_line(frame: u64, lasted: Duration, shared_ns: Option<[u64; 3]>, excl: &Excl) -> String {
    let shared = match shared_ns {
        Some([recording, rayon, other]) => format!(
            "shared waits for BUILDING ms: recording {:.2}, rayon {:.2}, other {:.2}",
            recording as f64 / 1e6,
            rayon as f64 / 1e6,
            other as f64 / 1e6
        ),
        None => "shared waits for BUILDING not timed (VICTORY_MIRROR_COVER=1 times them)".into(),
    };
    format!(
        "building slow frame {frame}: {:.1} ms between the first submissions of two frames; {shared}; {}",
        lasted.as_secs_f64() * 1e3,
        excl.parts(1.0)
    )
}

/// Mapped views that entered with no exclusive take in the window
/// (`VICTORY_MIRROR_VIEW_NOLOCK=1`, `metal::memory::wrap_slice`).
static W_ENTERED_SHARED: AtomicU64 = AtomicU64::new(0);

/// A mapped view entered the wraps with no exclusive take of `BUILDING`.
pub(crate) fn entered_shared() {
    W_ENTERED_SHARED.fetch_add(1, Relaxed);
}

/// The submitting thread's heap syncs of the frame.
static F_HEAP_SYNC_NS: AtomicU64 = AtomicU64::new(0);

/// A heap sync before a submission took `spent` (`metal::queue::execute`).
pub(crate) fn heap_synced(spent: Duration) {
    F_HEAP_SYNC_NS.fetch_add(spent.as_nanos() as u64, Relaxed);
}

/// The frames of one half of a run with `VICTORY_METAL_AB=mapping` or `=holder` in the window.
#[derive(Clone, Copy)]
struct Half {
    frames: u64,
    ns: u64,
    heap_sync_ns: u64,
    takes: u64,
    wait_ns: u64,
    hold_ns: u64,
    hist: crate::metal::frame_hist::Hist,
}

impl Half {
    const NEW: Half =
        Half { frames: 0, ns: 0, heap_sync_ns: 0, takes: 0, wait_ns: 0, hold_ns: 0, hist: crate::metal::frame_hist::Hist::NEW };

    fn add(&mut self, ns: u64, heap_sync_ns: u64, excl: &Excl) {
        self.frames += 1;
        self.ns += ns;
        self.heap_sync_ns += heap_sync_ns;
        self.takes += excl.takes.iter().sum::<u64>();
        self.wait_ns += excl.wait_ns.iter().sum::<u64>();
        self.hold_ns += excl.hold_ns.iter().sum::<u64>();
        self.hist.add(ns);
    }

    fn text(&self) -> String {
        let per = |ns: u64| ns as f64 / 1e6 / self.frames.max(1) as f64;
        format!(
            "{} frames of {:.2} ms, heap sync {:.2} ms, exclusive takes {:.1}, waited {:.2} ms, held {:.2} ms, by time {}",
            self.frames,
            per(self.ns),
            per(self.heap_sync_ns),
            self.takes as f64 / self.frames.max(1) as f64,
            per(self.wait_ns),
            per(self.hold_ns),
            self.hist.text()
        )
    }
}

static HALVES: Mutex<[Half; 2]> = Mutex::new([Half::NEW; 2]);

/// Releases in the window that came while the GPU had yet to run work that
/// may name the memory, and the address ids they took (`VICTORY_PAIR_LATE_NULL`).
static W_IN_FLIGHT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn released_in_flight(ids: usize) {
    W_IN_FLIGHT[0].fetch_add(1, Relaxed);
    W_IN_FLIGHT[1].fetch_add(ids as u64, Relaxed);
}

/// How the title maps its physical pages: calls and their pages in the
/// window, by kind. Whether releases can be grouped by call at all shows here.
#[derive(Clone, Copy)]
pub(crate) enum Call {
    Map = 0,
    Unmap = 1,
    Scatter = 2,
    GpuCopy = 3,
}

static W_CALLS: [[AtomicU64; 3]; 4] = [const { [const { AtomicU64::new(0) }; 3] }; 4];

/// The time those calls took in the window: all of them, and the longest (ns).
static W_CALL_NS: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];

/// A title call of `kind` over `pages` pages: counted, and timed until what
/// this returns is dropped (its waits for our locks with it).
pub(crate) fn title_call(kind: Call, pages: usize) -> TitleCall {
    let [calls, all, most] = &W_CALLS[kind as usize];
    calls.fetch_add(1, Relaxed);
    all.fetch_add(pages as u64, Relaxed);
    most.fetch_max(pages as u64, Relaxed);
    TitleCall(kind, Instant::now())
}

/// A title call of [`title_call`] on its way.
pub struct TitleCall(Call, Instant);

impl Drop for TitleCall {
    fn drop(&mut self) {
        let ns = self.1.elapsed().as_nanos() as u64;
        let [all, longest] = &W_CALL_NS[self.0 as usize];
        all.fetch_add(ns, Relaxed);
        longest.fetch_max(ns, Relaxed);
    }
}

/// The window's lines of the mapping path: views released together, the
/// spans a release looks through, and the halves of an A/B run.
fn say_mapping() {
    LONG_WAITS_SAID.store(0, Relaxed);
    let (views, takes) = (W_TOGETHER[0].swap(0, Relaxed), W_TOGETHER[1].swap(0, Relaxed));
    let (spans, longest) = crate::metal::memory::spans();
    let calls: Vec<String> = ["map", "unmap", "scatter", "gpu copy"]
        .iter()
        .zip(W_CALLS.iter().zip(&W_CALL_NS))
        .map(|(name, (c, ns))| {
            let ms = |at: usize| ns[at].swap(0, Relaxed) as f64 / 1e6;
            let [calls, pages, most] = [0, 1, 2].map(|at: usize| c[at].swap(0, Relaxed));
            format!("{name} {calls}/{pages}/{most} in {:.1} ms, the longest {:.2}", ms(0), ms(1))
        })
        .collect();
    tracing::info!(
        "building releases (5 s): {views} views released together in {takes} takes (VICTORY_RELEASE_TOGETHER=1); spans {spans}, \
         the longest ever {} KiB; released with GPU work on its way {}, with address ids {}; \
         texture pages kept past their release {} (VICTORY_METAL_PARTIAL_UNMAP=1); \
         the title's calls/pages/most in one, and their time: {}",
        longest >> 10,
        W_IN_FLIGHT[0].swap(0, Relaxed),
        W_IN_FLIGHT[1].swap(0, Relaxed),
        crate::metal::texture::pages_kept(),
        calls.join(", ")
    );
    if let Some(ab) = crate::metal::memory::mapping_halves() {
        let [off, on] = std::mem::replace(&mut *HALVES.lock().unwrap_or_else(|e| e.into_inner()), [Half::NEW; 2]);
        tracing::info!("mapping halves (VICTORY_METAL_AB={ab}; per frame): off: {}; on: {}", off.text(), on.text());
    }
}

/// Views released many in one exclusive take in the window, and those takes
/// (`metal::memory::unwrap_deferred_all`).
static W_TOGETHER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `views` views were released in one exclusive take of `BUILDING`.
pub(crate) fn released_together(views: usize) {
    W_TOGETHER[0].fetch_add(views as u64, Relaxed);
    W_TOGETHER[1].fetch_add(1, Relaxed);
}

/// Times a heap sync let `BUILDING` go between two pieces of a batch in the
/// window (`VICTORY_BUILDING_SHORT=1`, `MetalHeap::sync_changed`).
static W_LET_GO: AtomicU64 = AtomicU64::new(0);

/// A heap sync let `BUILDING` go between two pieces of a batch.
pub(crate) fn let_go() {
    W_LET_GO.fetch_add(1, Relaxed);
}

/// The times counted since the window's line (tests read it).
#[cfg(test)]
pub(crate) fn let_go_count() -> u64 {
    W_LET_GO.load(Relaxed)
}

fn window_line(excl: &Excl, frames: u64, longest: ([u64; WHYS], [u64; WHYS], [u64; 2]), unsaid: u64, entered: u64, let_go: u64) -> String {
    let ms = |ns: u64| ns as f64 / 1e6;
    let longest_by = |ns: &[u64; WHYS]| (0..WHYS).map(|w| format!("{} {:.2}", WHY_NAMES[w], ms(ns[w]))).collect::<Vec<_>>().join(", ");
    format!(
        "building holds (5 s, {frames} frames; per frame): {}; longest in the window ms: waited {}; held {}; shared hold of {} \
         {:.2}, of {} {:.2}; slow frames with no line of their own {unsaid}; mapped views entered with no exclusive take \
         (VICTORY_MIRROR_VIEW_NOLOCK=1) {:.1}; a heap sync let go between pieces (VICTORY_BUILDING_SHORT=1) {:.1}",
        excl.parts(frames.max(1) as f64),
        longest_by(&longest.0),
        longest_by(&longest.1),
        SHARED_NAMES[0],
        ms(longest.2[0]),
        SHARED_NAMES[1],
        ms(longest.2[1]),
        entered as f64 / frames.max(1) as f64,
        let_go as f64 / frames.max(1) as f64,
    )
}

/// The window's line of the exclusive takes (every 5 s, by [`report`]).
fn say_exclusive() {
    let (excl, frames) = std::mem::take(&mut *EXCL.lock().unwrap_or_else(|e| e.into_inner()));
    let four = |a: &Four| [a[0].swap(0, Relaxed), a[1].swap(0, Relaxed), a[2].swap(0, Relaxed), a[3].swap(0, Relaxed)];
    let longest = (four(&W_X_WAIT_LONGEST), four(&W_X_HOLD_LONGEST), [W_LONG_LONGEST[0].swap(0, Relaxed), W_LONG_LONGEST[1].swap(0, Relaxed)]);
    SLOW_SAID.store(0, Relaxed);
    let unsaid = SLOW_UNSAID.swap(0, Relaxed);
    tracing::info!("{}", window_line(&excl, frames, longest, unsaid, W_ENTERED_SHARED.swap(0, Relaxed), W_LET_GO.swap(0, Relaxed)));
    say_mapping();
}

/// Per frame: (found, put-off slots, put-off batches, waits by kind in ns).
type Frame = (u64, u64, u64, [u64; 3]);
static FRAMES: Mutex<Vec<Frame>> = Mutex::new(Vec::new());

/// Folds the last frame's counts when the frame has changed; the line every
/// 5 s. From the submitting thread (`metal::queue::execute`).
pub(crate) fn report() {
    if !on() {
        // mac: the exclusive takes are counted without the switch.
        let frame = crate::frame::current();
        let was = X_FRAME_AT.swap(frame, Relaxed);
        if was != frame && was != u64::MAX {
            fold_exclusive(was, None);
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(5) {
            *last = Some(Instant::now());
            drop(last);
            say_exclusive();
        }
        return;
    }
    let frame = crate::frame::current();
    let was = FRAME_AT.swap(frame, Relaxed);
    if was != frame && was != u64::MAX {
        let f = (
            F_FOUND.swap(0, Relaxed),
            F_PUT_OFF_SLOTS.swap(0, Relaxed),
            F_PUT_OFF_BATCHES.swap(0, Relaxed),
            [F_WAIT_NS[0].swap(0, Relaxed), F_WAIT_NS[1].swap(0, Relaxed), F_WAIT_NS[2].swap(0, Relaxed)],
        );
        FRAMES.lock().unwrap_or_else(|e| e.into_inner()).push(f);
        // mac: the frame's exclusive takes, and its line if it was slow.
        fold_exclusive(was, Some(f.3));
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let since = *last.get_or_insert_with(Instant::now);
        if since.elapsed() < Duration::from_secs(5) {
            return;
        }
        *last = Some(Instant::now());
    }
    let frames = std::mem::take(&mut *FRAMES.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::info!("{}", line(&frames, window()));
    say_exclusive();
}

/// The window's counts (taken).
struct Window {
    takes: [u64; 3],
    fails: [u64; 3],
    longest_ns: [u64; 3],
    noted: u64,
    covered: u64,
    uncovered: u64,
    uncovered_nothing: u64,
    left: u64,
    dropped: u64,
}

fn window() -> Window {
    let three = |a: &[AtomicU64; 3]| [a[0].swap(0, Relaxed), a[1].swap(0, Relaxed), a[2].swap(0, Relaxed)];
    let left = NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, |n| n.values().map(|v| v.len() as u64).sum());
    Window {
        takes: three(&W_TAKES),
        fails: three(&W_FAILS),
        longest_ns: three(&W_LONGEST_NS),
        noted: W_NOTED.swap(0, Relaxed),
        covered: W_COVERED.swap(0, Relaxed),
        uncovered: W_UNCOVERED.swap(0, Relaxed),
        uncovered_nothing: W_UNCOVERED_NOTHING.swap(0, Relaxed),
        left,
        dropped: W_DROPPED.swap(0, Relaxed),
    }
}

/// "mean / median / worst" of `values` per frame.
fn spread(mut values: Vec<f64>) -> String {
    if values.is_empty() {
        return "-".into();
    }
    values.sort_by(f64::total_cmp);
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    format!("{mean:.1}/{:.1}/{:.1}", values[values.len() / 2], values[values.len() - 1])
}

fn line(frames: &[Frame], w: Window) -> String {
    let col = |f: fn(&Frame) -> f64| spread(frames.iter().map(f).collect());
    fn ms(ns: u64) -> f64 {
        ns as f64 / 1e6
    }
    format!(
        "mirror cover (5 s, {} frames; per frame mean/median/worst): mirrored while recording {} slots (P1 moves); \
         put off {} slots in {} batches (P1a moves); waits for BUILDING ms: recording {}, rayon {}, other {}; \
         takes/failed tries: recording {}/{}, rayon {}/{}, other {}/{}; longest wait ms: {:.2}, {:.2}, {:.2} | \
         cover: noted {}, covered by the next heap sync {}, not covered {} (of them, heap visited nothing {}), \
         waiting for a sync {}, dropped {}",
        frames.len(),
        col(|f| f.0 as f64),
        col(|f| f.1 as f64),
        col(|f| f.2 as f64),
        col(|f| ms(f.3[0])),
        col(|f| ms(f.3[1])),
        col(|f| ms(f.3[2])),
        w.takes[0],
        w.fails[0],
        w.takes[1],
        w.fails[1],
        w.takes[2],
        w.fails[2],
        ms(w.longest_ns[0]),
        ms(w.longest_ns[1]),
        ms(w.longest_ns[2]),
        w.noted,
        w.covered,
        w.uncovered,
        w.uncovered_nothing,
        w.left,
        w.dropped,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_inside_a_range_that_holds_it() {
        let ranges = merged(vec![(40, 41), (11, 30), (0, 4), (10, 12)]);
        assert_eq!(ranges, [(0, 4), (10, 30), (40, 41)]);
        for i in [0, 3, 10, 11, 29, 40] {
            assert!(inside(&ranges, i), "{i}");
        }
        for i in [4, 9, 30, 39, 41, 1000] {
            assert!(!inside(&ranges, i), "{i}");
        }
        assert!(!inside(&[], 0));
    }

    /// An exclusive take is counted under its reason, with its wait and its
    /// hold; a shared try that fails while it holds meets it, one that fails
    /// while it still waits behind a shared holder meets a waiting take; and
    /// the lines give the parts by reason.
    #[test]
    fn an_exclusive_take_is_counted_by_its_reason_and_a_failed_shared_try_meets_it() {
        // A lock of this test's own; the counts are the process's (no other test takes these reasons' counts down).
        static LOCK: RwLock<()> = RwLock::new(());
        let before = (F_X_TAKES[Why::Unwrap as usize].load(Relaxed), F_X_HOLD_NS[Why::Unwrap as usize].load(Relaxed));
        let writing = write(&LOCK, Why::Unwrap);
        assert_eq!(met(), Met::Held(Why::Unwrap as usize));
        assert!(LOCK.try_read().is_err());
        std::thread::sleep(Duration::from_millis(2));
        drop(writing);
        assert!(LOCK.try_read().is_ok(), "let go");
        assert!(F_X_TAKES[Why::Unwrap as usize].load(Relaxed) > before.0);
        assert!(F_X_HOLD_NS[Why::Unwrap as usize].load(Relaxed) >= before.1 + 2_000_000, "its hold is timed");

        // A shared holder, then an exclusive take that waits behind it.
        // (The counts are the process's: another test's submission folds them
        // away when its frame has changed, and another's wrap may wait just
        // then. So this is looked at again if the count went down meanwhile.)
        let mut timed = false;
        for _ in 0..20 {
            let shared = LOCK.read().unwrap();
            let waited = F_X_WAIT_NS[Why::Wrap as usize].load(Relaxed);
            let begun = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                s.spawn(|| {
                    begun.wait();
                    drop(write(&LOCK, Why::Wrap))
                });
                begun.wait();
                while WAITING[Why::Wrap as usize].load(Relaxed) == 0 {
                    std::thread::yield_now();
                }
                assert!(matches!(met(), Met::Waiting(_)), "none holds, one waits");
                std::thread::sleep(Duration::from_millis(4));
                drop(shared);
            });
            timed = F_X_WAIT_NS[Why::Wrap as usize].load(Relaxed) >= waited + 2_000_000;
            if timed {
                break;
            }
        }
        assert!(timed, "its wait is timed");

        let mut excl = Excl::default();
        excl.takes[Why::Wrap as usize] = 8;
        excl.wait_ns[Why::Wrap as usize] = 6_000_000;
        excl.hold_ns[Why::Wrap as usize] = 2_000_000;
        excl.blame_held_ns[Why::Unwrap as usize] = 3_000_000;
        excl.blame_waiting_ns[Why::Wrap as usize] = 10_000_000;
        (excl.long, excl.long_ns) = ([4, 2], [12_000_000, 1_000_000]);
        let mut twice = excl;
        twice.add(&excl);
        assert_eq!(twice.takes[Why::Wrap as usize], 16);
        let parts = excl.parts(2.0);
        assert!(parts.contains("; wrap 4.0 takes, waited 3.00 ms, held 1.00 ms; unwrap 0.0 takes"), "{parts}");
        assert!(parts.contains("long shared holds: heap sync batches of 64 slots or more 2.0, 6.00 ms, submission pieces 1.0, 0.50 ms; "), "{parts}");
        assert!(parts.ends_with("put down to a holder: unwrap 1.50; to a waiting exclusive take: wrap 5.00; to neither 0.00"), "{parts}");
        let slow = slow_line(77, Duration::from_millis(130), Some([9_000_000, 0, 500_000]), &excl);
        assert!(slow.starts_with("building slow frame 77: 130.0 ms between the first submissions of two frames; shared waits for BUILDING ms: recording 9.00, rayon 0.00, other 0.50; exclusive takes: "), "{slow}");
        assert!(slow.contains("wrap 8.0 takes, waited 6.00 ms, held 2.00 ms"), "{slow}");
        assert!(slow_line(1, Duration::from_millis(101), None, &excl).contains("not timed (VICTORY_MIRROR_COVER=1 times them)"));
        let window = window_line(&excl, 2, ([0, 5_000_000, 0, 0], [0, 0, 700_000, 0], [9_000_000, 4_000_000]), 3, 150, 31);
        assert!(window.starts_with("building holds (5 s, 2 frames; per frame): exclusive takes: wrap of a mapped view 0.0 takes"), "{window}");
        assert!(window.ends_with("longest in the window ms: waited wrap of a mapped view 0.00, wrap 5.00, unwrap 0.00, unwrap of a mapped view 0.00; held wrap of a mapped view 0.00, wrap 0.00, unwrap 0.70, unwrap of a mapped view 0.00; shared hold of heap sync batches 9.00, of submission pieces 4.00; slow frames with no line of their own 3; mapped views entered with no exclusive take (VICTORY_MIRROR_VIEW_NOLOCK=1) 75.0; a heap sync let go between pieces (VICTORY_BUILDING_SHORT=1) 15.5"), "{window}");
    }

    /// The measurement behind `VICTORY_BUILDING_HOLDER_FIRST`, without the
    /// title: a thread below normal takes a lock alone for 150 us of work,
    /// two at highest take it shared, and more threads than there are cores
    /// work above normal for 40 of every 60 ms, all at once, as in a frame.
    #[test]
    #[cfg(windows)]
    #[ignore = "loads every core for seconds: tools/macos/tests/lock-holder.sh runs it"]
    fn a_frame_waits_for_a_holder_kept_off_its_core() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        static LOCK: RwLock<()> = RwLock::new(());
        const LASTS: Duration = Duration::from_secs(6);
        fn rank(priority: i32) {
            // SAFETY: the calling thread's own priority.
            assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), priority) }, 0);
        }
        // Work, not time: a thread off its core takes longer.
        fn work(rounds: u64) {
            let mut x = 0x9e37_79b9_7f4a_7c15_u64;
            for _ in 0..rounds {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
            }
            std::hint::black_box(x);
        }
        assert!(crate::metal::metal().is_some(), "needs the Metal bridge");
        let first = std::env::var("SEBMAC_HOLDER").is_ok_and(|v| v == "first");
        crate::metal::memory::HOLDER_FIRST_TEST.store(first, Relaxed);
        rank(2);
        let timed = Instant::now();
        work(2_000_000);
        let a_us = 2_000_000.0 / (timed.elapsed().as_secs_f64() * 1e6);
        let us = |us: f64| work((us * a_us) as u64);
        let (began, done) = (Instant::now(), std::sync::atomic::AtomicBool::new(false));
        let (holds, waits) = std::thread::scope(|s| {
            for _ in 0..std::thread::available_parallelism().map_or(10, |n| n.get()) + 4 {
                s.spawn(|| {
                    rank(1);
                    while !done.load(Relaxed) {
                        match began.elapsed().as_millis() as u64 % 60 {
                            0..40 => us(50.0),
                            at => std::thread::sleep(Duration::from_millis(60 - at)),
                        }
                    }
                });
            }
            let frame = [(); 2].map(|()| {
                s.spawn(|| {
                    rank(2);
                    let mut waits = Vec::new();
                    while !done.load(Relaxed) {
                        let waiting = Instant::now();
                        let held = LOCK.read().unwrap();
                        waits.push([waiting, Instant::now()]);
                        us(60.0);
                        drop(held);
                        us(250.0);
                    }
                    waits
                })
            });
            let holder = s.spawn(|| {
                rank(-1);
                let mut holds = Vec::new();
                while began.elapsed() < LASTS {
                    us(700.0);
                    let asked = Instant::now();
                    let writing = write(&LOCK, Why::UnwrapDeferred);
                    let held = Instant::now();
                    us(150.0);
                    holds.push([asked, held, Instant::now()]);
                    drop(writing);
                }
                holds
            });
            let holds = holder.join().unwrap();
            done.store(true, Relaxed);
            (holds, frame.map(|t| t.join().unwrap()).concat())
        });
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let long = |w: &[Instant; 2]| w[1] - w[0];
        // How much of a wait the holder had the lock for, or (from 0) stood
        // before it. The rest is the waiter's own way back to a core.
        let part = |w: &[Instant; 2], from: usize| -> Duration {
            let of = |h: &[Instant; 3]| w[1].min(h[from + 1]).saturating_duration_since(w[0].max(h[from]));
            holds.iter().map(of).sum()
        };
        let worst = waits.iter().max_by_key(|w| long(w)).unwrap();
        println!(
            "\nlock-holder: first={first} longest wait {:.1} ms (held {:.1}, the holder before it {:.1}), {} of 10 ms or more in {}; \
             longest wait for a holder {:.1} ms; longest hold {:.1} ms of {}",
            ms(long(worst)),
            ms(part(worst, 1)),
            ms(part(worst, 0)),
            waits.iter().filter(|w| long(w).as_millis() >= 10).count(),
            waits.len(),
            ms(waits.iter().filter(|w| long(w).as_millis() >= 1).map(|w| part(w, 1)).max().unwrap_or_default()),
            ms(holds.iter().map(|h| h[2] - h[1]).max().unwrap()),
            holds.len()
        );
    }

    #[test]
    fn a_half_gives_its_frames_alone() {
        let mut excl = Excl::default();
        excl.takes[Why::UnwrapDeferred as usize] = 6;
        excl.wait_ns[Why::UnwrapDeferred as usize] = 8_000_000;
        excl.hold_ns[Why::UnwrapDeferred as usize] = 2_000_000;
        let mut half = Half::NEW;
        half.add(60_000_000, 12_000_000, &excl);
        half.add(100_000_000, 28_000_000, &Excl::default());
        let text = half.text();
        assert!(
            text.starts_with("2 frames of 80.00 ms, heap sync 20.00 ms, exclusive takes 3.0, waited 4.00 ms, held 1.00 ms, by time 20:0,"),
            "{text}"
        );
        assert!(text.contains(",65:1,") && text.contains(",110:1,"), "{text}");
        assert!(Half::NEW.text().starts_with("0 frames of 0.00 ms"));
    }

    #[test]
    fn spread_gives_mean_median_and_worst() {
        assert_eq!(spread(vec![]), "-");
        assert_eq!(spread(vec![3.0, 1.0, 2.0]), "2.0/2.0/3.0");
    }
}
