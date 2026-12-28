//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// mac: tests: held by [`tests`]' tick-timing test and by every D3D12 host
/// test in `shadow::copy_back_bench` (two keep a title thread writing flat
/// out), so none of them makes a wait miss its tick.
#[cfg(test)]
pub(crate) fn timing_tests() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(any(feature = "diagnostics", test))]
fn test_interval(requested: Duration, hz: Option<&str>) -> Duration {
    hz.and_then(|hz| hz.parse::<u32>().ok())
        .and_then(|hz| Duration::from_secs(1).checked_div(hz))
        .filter(|interval| !interval.is_zero())
        .unwrap_or(requested)
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let requested = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    #[cfg(feature = "diagnostics")]
    let interval = test_interval(requested, std::env::var("VICTORY_FRAME_HZ").ok().as_deref());
    #[cfg(not(feature = "diagnostics"))]
    let interval = requested;
    if interval != requested {
        tracing::info!(?interval, ?requested, "frame interval override");
    } else {
        tracing::info!(?interval, "frame interval");
    }
    // A new interval starts from now, after the last tick handed out.
    // next_tick reserves a tick under this lock. An interval change
    // must include every reservation made before the change.
    let mut clock = clock();
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub(crate) fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The tick a wait for `kind` ends on, and how long until it: the first
/// one after the last a wait for `kind` took (an event happens once per
/// tick: a wait woken a little early must not let the next one end on the
/// same tick), the latest one passed if that is later. A wait begun after
/// its tick passed (a frame slower than the interval) so ends at once, as
/// an event signalled at the tick and left signalled until a wait takes it
/// would (assumed: nothing we have says what a late wait does); waiting for
/// the next tick instead cost the cutscene's frames 0-33 ms each (4 % of
/// the frame thread, run perf3). A wait that
/// comes within `limit` takes the tick here, under the clock's lock, so two
/// threads waiting for one kind never take the same tick.
/// Return the clock reading behind the delay too. A thread may lose
/// its core between reserving a tick and starting its sleep.
fn next_tick(kind: u32, limit: Duration) -> (u64, Duration, Instant) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: SIXTIETH,
        first: 0,
    });
    let sampled = Instant::now();
    let elapsed = sampled.saturating_duration_since(c.start).as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick = (c.first + (elapsed / interval) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    let wait = Duration::from_nanos(at.saturating_sub(elapsed) as u64);
    if wait <= limit {
        last(kind).fetch_max(tick, Ordering::Relaxed);
    }
    (tick, wait, sampled)
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // The tick is only logged (diagnostics); taking it is what counts.
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let (tick, wait, sampled) = next_tick(kind, limit);
    let (hr, sleep) = if wait > limit { (TIMEOUT, limit) } else { (S_OK, wait) };
    let timed = sleeps::on();
    rest_from(sampled, sleep, direct());
    if timed {
        sleeps::note(kind, sleep, sampled.elapsed());
    }
    #[cfg(feature = "diagnostics")]
    {
        WAITS[0].fetch_add(1, Ordering::Relaxed);
        if hr == S_OK && wait.is_zero() {
            WAITS[1].fetch_add(1, Ordering::Relaxed);
        }
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // mac: held first where the GPU is behind (`VICTORY_FRAME_LATE`).
        crate::late::begin(frame);
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::debug!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait"
    );
    hr
}

/// mac: `VICTORY_FRAME_WAIT_DIRECT=1` (off by default): whether the waits of
/// the frame now sleep without Wine's server and keep their core ([`rest`]).
/// With `VICTORY_METAL_AB=frame_wait` those of every other 64 frames, which
/// the "ab frames" line compares ([`crate::ab_frames`]).
fn direct() -> bool {
    static HOW: std::sync::LazyLock<(bool, bool)> = std::sync::LazyLock::new(|| {
        let on = crate::switch::on("VICTORY_FRAME_WAIT_DIRECT");
        let halves = std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "frame_wait");
        if on {
            tracing::info!(halves, "VICTORY_FRAME_WAIT_DIRECT=1: a frame's waits sleep without Wine's server, and one that is late keeps its core");
        }
        (on, halves)
    });
    HOW.0 && (!HOW.1 || half_b(current()))
}

/// Sleeps for a frame wait.
///
/// std's sleep makes a timer object, sets it, waits for it and closes it:
/// four calls to Wine's server, whose one thread runs below the title's
/// raised ones. With every core busy the frame woke some 30 ms late. And a
/// sleep of zero, for a tick that has passed, is `Sleep(0)`, which Wine turns
/// into `sched_yield`: a frame that was late already gave its core away,
/// twice, and could wait 10 ms for the next one. `direct` does neither.
pub(crate) fn rest(sleep: Duration, direct: bool) {
    rest_from(Instant::now(), sleep, direct);
}

fn rest_from(start: Instant, sleep: Duration, direct: bool) {
    if sleep.is_zero() && direct {
        return;
    }
    if !direct {
        return std::thread::sleep(sleep.saturating_sub(start.elapsed()));
    }
    park_until(start, sleep, Instant::now, std::thread::park_timeout);
}

fn park_until(start: Instant, sleep: Duration, mut now: impl FnMut() -> Instant, mut park: impl FnMut(Duration)) {
    // A token left over or a spurious wake can end a park early. Keep
    // the same deadline on every retry. The host rounds milliseconds up.
    loop {
        let left = sleep.saturating_sub(now().saturating_duration_since(start));
        if left.is_zero() {
            return;
        }
        park(Duration::from_millis((left.as_millis() as u64).max(1)));
    }
}

/// mac: `VICTORY_FRAME_SLEEP_TIMES=1` (off by default): the wall time of the
/// sleeps in [`wait`], by event kind. A sleep of zero (the tick has passed,
/// or the origin poll's zero time-out) is still `Sleep(0)`, which Wine turns
/// into `sched_yield`: the title's thread gives up its core before each
/// present, and on a busy machine may wait for one. A line every 5 s: zero
/// sleeps' count, sum and longest, and the other sleeps' count, sum and
/// overshoot (wall time past what was asked). Counts only.
mod sleeps {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    /// Per kind (origin, vblank, flip and later): zero sleeps' count, ns and
    /// longest ns; other sleeps' count, asked ns and ns past what was asked.
    static BY_KIND: [[AtomicU64; 6]; 3] = [const { [const { AtomicU64::new(0) }; 6] }; 3];
    static FRAME_AT: AtomicU64 = AtomicU64::new(u64::MAX);
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = crate::switch::on("VICTORY_FRAME_SLEEP_TIMES");
            if on {
                tracing::info!(
                    "VICTORY_FRAME_SLEEP_TIMES=1: the frame waits' sleeps timed by event kind (a sleep of zero is Sleep(0), a yield under Wine), a line every 5 s"
                );
            }
            on
        })
    }

    fn ns(d: Duration) -> u64 {
        u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
    }

    pub(super) fn note(kind: u32, asked: Duration, took: Duration) {
        let k = &BY_KIND[(kind as usize).min(2)];
        if asked.is_zero() {
            k[0].fetch_add(1, Relaxed);
            k[1].fetch_add(ns(took), Relaxed);
            k[2].fetch_max(ns(took), Relaxed);
        } else {
            k[3].fetch_add(1, Relaxed);
            k[4].fetch_add(ns(asked), Relaxed);
            k[5].fetch_add(ns(took.saturating_sub(asked)), Relaxed);
        }
        let Ok(mut last) = LAST.try_lock() else { return };
        let since = *last.get_or_insert_with(Instant::now);
        if since.elapsed() < Duration::from_secs(5) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        let frame = super::current();
        let was = FRAME_AT.swap(frame, Relaxed);
        let frames = if was == u64::MAX { 0 } else { frame.saturating_sub(was) };
        let ms = |v: u64| v as f64 / 1e6;
        let mut parts = Vec::new();
        for (name, k) in ["origin", "vblank", "flip"].iter().zip(&BY_KIND) {
            let v: Vec<u64> = k.iter().map(|a| a.swap(0, Relaxed)).collect();
            parts.push(format!(
                "{name}: zero {} sum {:.2} ms longest {:.2} ms, other {} asked {:.1} ms over {:.2} ms",
                v[0],
                ms(v[1]),
                ms(v[2]),
                v[3],
                ms(v[4]),
                ms(v[5])
            ));
        }
        tracing::info!("frame sleeps (5 s, {frames} frames): {}", parts.join("; "));
    }
}

/// Diagnostics: frame waits, and those that ended at once (their tick had
/// passed); presents whose flip tick was the previous present's.
#[cfg(feature = "diagnostics")]
static WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
static PRESENT_TICK: AtomicU64 = AtomicU64::new(0);

/// Diagnostics: a frame was presented (counts presents sharing a flip tick).
#[cfg(feature = "diagnostics")]
pub(crate) fn presented() {
    let flip = LAST[2].load(Ordering::Relaxed);
    if flip != 0 && PRESENT_TICK.swap(flip, Ordering::Relaxed) == flip {
        WAITS[2].fetch_add(1, Ordering::Relaxed);
    }
}

/// Diagnostics: logs [`WAITS`] since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn log() {
    let [waits, at_once, shared] = [0, 1, 2].map(|i| WAITS[i].swap(0, Ordering::Relaxed));
    tracing::info!("frame waits: {waits}, {at_once} of them ended at once; presents sharing a flip tick: {shared}");
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

/// mac: the halves of `VICTORY_METAL_AB`: a switch with halves is on in
/// every other this many frames.
pub(crate) const HALF_FRAMES: u64 = 64;

/// mac: whether frame `frame` is of half B, the one with the switch.
pub(crate) fn half_b(frame: u64) -> bool {
    frame / HALF_FRAMES % 2 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_frame_rate_changes_the_interval_only_when_valid() {
        let requested = Duration::from_micros(33_333);
        assert_eq!(
            test_interval(requested, Some("60")),
            Duration::from_nanos(16_666_666)
        );
        for value in [None, Some("0"), Some("invalid"), Some("1000000001")] {
            assert_eq!(test_interval(requested, value), requested);
        }
    }

    #[test]
    fn waits_end_on_ticks_and_count_frames() {
        let _timing = timing_tests();
        let null = std::ptr::null();
        // 50 ms ticks: with 2 ms ticks a thread woken a few ms late finds the
        // next tick ready, and a wait with no time-out does not time out.
        assert_eq!(set_interval(null, null, 50_000, 1, 0), S_OK);
        let mut first = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut first), S_OK);
        let before = Instant::now();
        let mut second = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut second), S_OK);
        assert!(second > first);
        // A wait that ended on its tick, not on its 1 s time-out. The
        // bound is wide because a busy CI host can wake a thread late.
        assert!(before.elapsed() < Duration::from_millis(500), "{:?}", before.elapsed());
        assert_eq!(wait(null, 0, 0, std::ptr::null(), 0, &mut second), TIMEOUT);
        // Tokens count frames, a frame started early on a time-out too.
        let mut early = 0;
        let flags = TOKEN_ON_TIMEOUT;
        assert_eq!(
            wait(null, 0, 0, std::ptr::null(), flags, &mut early),
            TIMEOUT
        );
        let mut next = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut next), S_OK);
        assert!(early == second + 1 && next == early + 1);
        assert!(LAST[0].load(Ordering::Relaxed) >= 2);

        // The title's loop (the clock is global, so in the same test): an
        // origin poll that times out (and starts the frame), then a
        // blocking flip wait. Each flip takes its own tick.
        const FLIP: u32 = 2;
        // 50 ms ticks: a thread woken 15-30 ms late on a busy host (seen with
        // 5 ms ticks) still makes its tick.
        assert_eq!(set_interval(null, null, 50_000, 3, 0), S_OK);
        let mut token = 0;
        let flips: Vec<u64> = (0..4)
            .map(|_| {
                let _ = wait(null, 0, 0, std::ptr::null(), TOKEN_ON_TIMEOUT, &mut token);
                assert_eq!(
                    wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token),
                    S_OK
                );
                LAST[2].load(Ordering::Relaxed)
            })
            .collect();
        assert!(flips.windows(2).all(|w| w[1] == w[0] + 1), "{flips:?}");
        // Even when a flip wait begins on the tick another just ended on.
        let (tick, ..) = next_tick(FLIP, Duration::ZERO);
        assert!(tick > flips[3]);
        // A flip wait begun after its tick passed (two ticks missed) ends at
        // once, on the latest tick passed; the next one waits for the next.
        std::thread::sleep(Duration::from_millis(110));
        let before = Instant::now();
        assert_eq!(wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token), S_OK);
        // The next tick is about 40 ms away, so 30 ms still tells "at once" from "waited".
        assert!(before.elapsed() < Duration::from_millis(30), "{:?}", before.elapsed());
        let late = LAST[2].load(Ordering::Relaxed);
        assert!(late >= flips[3] + 2, "{late} after {}", flips[3]);
        assert_eq!(wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token), S_OK);
        assert_eq!(LAST[2].load(Ordering::Relaxed), late + 1);
    }

    #[test]
    fn preemption_and_early_wakes_share_the_reserved_tick() {
        let sampled = Instant::now();
        let ms = Duration::from_millis(1);
        // Descheduled for 12 ms after reserving a tick 16 ms away.
        // A spurious wake follows at 15 ms. Replaying the original delay
        // would hold the first park for 16 ms instead of the remaining 4.
        let mut times = [12_u32, 15, 16].into_iter();
        let mut parks = Vec::new();
        park_until(
            sampled,
            16 * ms,
            || sampled + times.next().unwrap() * ms,
            |left| parks.push(left),
        );
        assert_eq!(parks, [4 * ms, ms]);
        // Already late, including a short timeout before the tick.
        for delay in [16 * ms, 3 * ms, Duration::ZERO] {
            park_until(sampled, delay, || sampled + 18 * ms, |_| panic!("slept past the deadline"));
        }
    }

    /// A sleep without Wine's server lasts as long as it should, whatever
    /// was left over from before, and one of zero is none.
    #[test]
    fn a_direct_rest_is_no_shorter_than_asked() {
        let _timing = timing_tests();
        for ms in [0, 1, 7] {
            std::thread::current().unpark();
            let (asked, from) = (Duration::from_millis(ms), Instant::now());
            rest(asked, true);
            assert!(from.elapsed() >= asked, "{:?} of {asked:?}", from.elapsed());
        }
    }

    /// How long until the tick a wait for `kind` begun now ends on.
    #[cfg(windows)]
    fn due(kind: u32) -> Duration {
        let c = clock();
        let c = c.as_ref().expect("an interval was set");
        let (elapsed, interval) = (c.start.elapsed().as_nanos(), c.interval.as_nanos());
        let tick = (c.first + (elapsed / interval) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
        Duration::from_nanos((u128::from(tick - c.first) * interval).saturating_sub(elapsed) as u64)
    }

    /// The title's loop (an origin poll, its work, a blocking flip wait) on a
    /// thread as high as its frame thread runs, while more threads than this
    /// Mac has cores work at the priorities of its others: how long its two
    /// waits hold up a frame that is late already, and one that is on time.
    /// tools/macos/tests/frame-wait.sh runs it without and with
    /// `VICTORY_FRAME_WAIT_DIRECT=1`.
    #[test]
    #[cfg(windows)]
    #[ignore = "keeps every core busy for 8 s; tools/macos/tests/frame-wait.sh runs it"]
    fn frame_waits_while_every_core_is_busy() {
        use std::sync::atomic::AtomicBool;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST};
        let _timing = timing_tests();
        const FLIP: u32 = 2;
        static BUSY: AtomicBool = AtomicBool::new(false);
        static OVER: AtomicBool = AtomicBool::new(false);
        // SAFETY: the pseudo-handle refers to the calling thread.
        let own = |p: i32| assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), p) }, 0);
        let spin = |d: Duration| {
            let from = Instant::now();
            while from.elapsed() < d {
                std::hint::spin_loop();
            }
        };
        let load: Vec<_> = (0..14)
            .map(|n| {
                std::thread::spawn(move || {
                    own(if n % 2 == 0 { THREAD_PRIORITY_HIGHEST } else { THREAD_PRIORITY_ABOVE_NORMAL });
                    while !OVER.load(Ordering::Relaxed) {
                        if BUSY.load(Ordering::Relaxed) {
                            spin(Duration::from_millis(40));
                        }
                        rest(Duration::from_millis(20), true);
                    }
                })
            })
            .collect();
        own(THREAD_PRIORITY_HIGHEST);
        let null = std::ptr::null();
        for busy in [false, true] {
            BUSY.store(busy, Ordering::Relaxed);
            for (what, work) in [("late", 20), ("on time", 5)] {
                assert_eq!(set_interval(null, null, 16_667, 1, 0), S_OK);
                let (from, mut token, mut over) = (Instant::now(), 0, Vec::new());
                while from.elapsed() < Duration::from_secs(if busy { 3 } else { 1 }) {
                    let at = Instant::now();
                    let _ = wait(null, 0, 0, std::ptr::null(), TOKEN_ON_TIMEOUT, &mut token);
                    let polled = at.elapsed();
                    spin(Duration::from_millis(work));
                    let (due, at) = (due(FLIP), Instant::now());
                    assert_eq!(wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token), S_OK);
                    over.push((polled + at.elapsed().saturating_sub(due)).as_secs_f64() * 1000.0);
                }
                over.sort_by(f64::total_cmp);
                let q = |p: f64| over[((over.len() - 1) as f64 * p) as usize];
                println!(
                    "frame-wait: {}, frames {what}: {} frames, held up by their waits: median {:.2}, one in 20 {:.2}, longest {:.2} ms",
                    if busy { "every core busy" } else { "quiet" }, over.len(), q(0.5), q(0.95), q(1.0)
                );
            }
        }
        OVER.store(true, Ordering::Relaxed);
        for thread in load {
            thread.join().unwrap();
        }
    }

    /// Two waits for one kind that begin together (two threads) take two
    /// ticks: the first takes its tick before it sleeps. A time-out takes
    /// none. The old code marked the tick after the sleep, so both got it.
    #[test]
    fn waits_begun_together_take_different_ticks() {
        const VBLANK: u32 = 1;
        let long = Duration::from_secs(1);
        let (first, ..) = next_tick(VBLANK, long);
        let (second, ..) = next_tick(VBLANK, long);
        assert!(second > first, "{second} after {first}");
        next_tick(VBLANK, Duration::ZERO);
        assert_eq!(last(VBLANK).load(Ordering::Relaxed), second);
    }
}
