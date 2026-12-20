//! mac: why deferred clears were flushed (`VICTORY_METAL_GPU_TIMES` set, log
//! only): every 5 s an info line "metal clear flushes" with, per reason, the
//! deferred full-target clears flushed and the render passes they took
//! (`crate::list::metal`: clears of one size go into one pass), the clears
//! a draw's pass took as its load action instead (no pass of their own).
//! For telling what keeps clears from reaching their pass. (Leaving clears
//! deferred across compute dispatches, tried on 9 December, saved next to
//! nothing: a barrier with no resource flushes most of them.)
//! With `VICTORY_METAL_CLEAR_PAST_BARRIER=1` such a barrier keeps them
//! (`crate::list::metal`, `Recording::barrier_recorded`): "kept past a
//! barrier" counts them, `past_barrier` those the next work other than
//! their pass then flushed, before the barrier.
//! And of the clears a pass to other targets met: those with a barrier since
//! and those without, which `VICTORY_METAL_CLEAR_PAST_PASS=1` keeps for their
//! own pass: how many, and what became of them. With `VICTORY_METAL_AB=clearpass`
//! a line for each half of the run (A without, B with), and the frames of it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Why a list flushed deferred clears.
#[derive(Clone, Copy)]
pub(crate) enum Why {
    /// The list closed (clears do not cross lists).
    Close,
    /// A compute dispatch.
    Dispatch,
    /// An indirect compute dispatch (the same).
    IndirectDispatch,
    /// A barrier with no resource.
    GlobalBarrier,
    /// A barrier on the cleared resource.
    ResourceBarrier,
    /// A clear of part of the same resource.
    PartialClear,
    /// A copy or resolve from or to the resource.
    Copy,
    /// A clear of the resource through an unordered view.
    UavClear,
    /// The console's pipeline sync.
    Sync,
    /// A pass began that does not draw to the cleared target.
    OtherPass,
    /// Kept past a barrier with no resource
    /// (`VICTORY_METAL_CLEAR_PAST_BARRIER=1`), then flushed, before that
    /// barrier, by the next work other than their pass.
    PastBarrier,
}
const WHYS: usize = 11;
const NAMES: [&str; WHYS] = [
    "close",
    "dispatch",
    "indirect_dispatch",
    "global_barrier",
    "resource_barrier",
    "partial_clear",
    "copy",
    "uav_clear",
    "sync",
    "other_pass",
    "past_barrier",
];

/// What is counted besides the flushes, by half.
#[derive(Clone, Copy)]
enum Count {
    /// Taken by a draw's pass.
    Taken,
    /// Met by a pass to other targets: with a barrier since, without.
    AfterBarrier,
    NoBarrier,
    /// Kept past one, each counted once; of them taken by their own pass,
    /// and flushed after all.
    KeptPast,
    PastTaken,
    PastFlushed,
    /// Open passes ended to flush one kept past them.
    Split,
}
const COUNTS: usize = 7;

/// By half: 0 without `VICTORY_METAL_CLEAR_PAST_PASS`, 1 with.
static CLEARS: [[AtomicU64; WHYS]; 2] = [const { [const { AtomicU64::new(0) }; WHYS] }; 2];
static PASSES: [[AtomicU64; WHYS]; 2] = [const { [const { AtomicU64::new(0) }; WHYS] }; 2];
static OTHER: [[AtomicU64; COUNTS]; 2] = [const { [const { AtomicU64::new(0) }; COUNTS] }; 2];
static KEPT: AtomicU64 = AtomicU64::new(0);

fn add(half: usize, what: Count, n: u64) {
    if n != 0 {
        OTHER[half][what as usize].fetch_add(n, Ordering::Relaxed);
    }
}

/// Whether the counts are kept and logged.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_METAL_GPU_TIMES").is_some())
}

/// `clears` deferred clears of a list of `half` flushed for `why` in
/// `passes` render passes; `past` of them had been kept past another pass.
pub(crate) fn flushed(why: Why, clears: u64, passes: u64, half: usize, past: u64) {
    if !on() {
        return;
    }
    CLEARS[half][why as usize].fetch_add(clears, Ordering::Relaxed);
    PASSES[half][why as usize].fetch_add(passes, Ordering::Relaxed);
    add(half, Count::PastFlushed, past);
    maybe_log();
}

/// A deferred clear became the load action of a pass that draws to its
/// target; `past`: it had been kept past another pass.
pub(crate) fn taken(half: usize, past: bool) {
    if on() {
        add(half, Count::Taken, 1);
        add(half, Count::PastTaken, u64::from(past));
    }
}

/// A pass met deferred clears of other targets: `after` with a barrier
/// since, `without` with none, of which `kept` were kept for the first time.
pub(crate) fn met_other_pass(half: usize, after: u64, without: u64, kept: u64) {
    if on() {
        add(half, Count::AfterBarrier, after);
        add(half, Count::NoBarrier, without);
        add(half, Count::KeptPast, kept);
    }
}

/// An open pass was ended to flush a clear kept past it.
pub(crate) fn split(half: usize) {
    if on() {
        add(half, Count::Split, 1);
    }
}

/// `clears` deferred clears kept past a barrier with no resource
/// (`VICTORY_METAL_CLEAR_PAST_BARRIER=1`).
pub(crate) fn kept(clears: u64) {
    if on() {
        KEPT.fetch_add(clears, Ordering::Relaxed);
    }
}

fn maybe_log() {
    // The last line's time, and the frame it was in.
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let (now, frame) = (Instant::now(), crate::frame::current());
    let from = match *last {
        None => {
            *last = Some((now, frame));
            return;
        }
        Some((t, _)) if now.duration_since(t) < Duration::from_secs(5) => return,
        Some((_, from)) => from,
    };
    *last = Some((now, frame));
    let kept = KEPT.swap(0, Ordering::Relaxed);
    let halves = crate::list::metal::clear_halves();
    let frames = if halves { crate::list::metal::frames_by_half(from, frame) } else { [frame.saturating_sub(from); 2] };
    for half in 0..2 {
        let flushes: [(u64, u64); WHYS] =
            std::array::from_fn(|i| (CLEARS[half][i].swap(0, Ordering::Relaxed), PASSES[half][i].swap(0, Ordering::Relaxed)));
        let other: [u64; COUNTS] = std::array::from_fn(|i| OTHER[half][i].swap(0, Ordering::Relaxed));
        if flushes.iter().all(|f| f.0 == 0) && other.iter().all(|&n| n == 0) {
            continue;
        }
        let name = if halves { [" ab A", " ab B"][half] } else { "" };
        tracing::info!(
            "metal clear flushes{name} (5 s; clears/passes by reason):{}; kept past a barrier{} {kept}",
            text(&flushes, &other, frames[half]),
            if halves { " in both halves" } else { "" },
        );
    }
}

/// The flushes by reason and the counts of one half over `frames` frames.
fn text(flushes: &[(u64, u64); WHYS], other: &[u64; COUNTS], frames: u64) -> String {
    let mut line = String::new();
    for (name, (c, p)) in NAMES.iter().zip(flushes) {
        if *c != 0 {
            line.push_str(&format!(" {name} {c}/{p}"));
        }
    }
    if line.is_empty() {
        line.push_str(" none");
    }
    let n = |what: Count| other[what as usize];
    let passes: u64 = flushes.iter().map(|f| f.1).sum();
    line.push_str(&format!(
        "; taken by a draw's pass {}; frames {frames}, passes of clears alone {passes} ({:.1} a frame); met by a pass to other targets: \
         with a barrier since {}, without {}; kept past another pass {}, of them taken by their own {}, flushed after all {}, \
         open passes ended for one {}",
        n(Count::Taken),
        passes as f64 / frames.max(1) as f64,
        n(Count::AfterBarrier),
        n(Count::NoBarrier),
        n(Count::KeptPast),
        n(Count::PastTaken),
        n(Count::PastFlushed),
        n(Count::Split),
    ));
    line
}
