//! mac (`VICTORY_HEAP_SYNC_CALLER=1`, off by default): the heap sync's
//! shares done by the thread that asks for them, with helpers that take
//! what is left when they get a core.
//!
//! Why (the run w7 of 22 December, the "heap sync shares" line): a taking
//! shared out by `par_iter` from a thread outside rayon's pool puts that
//! thread to sleep until every share has found a worker and ended. With
//! the cores busy the shares waited 30 ms a frame in sum for their threads
//! (the longest 10 to 22 ms), the taking took 17 to 21 ms a frame by the
//! clock for 11 to 16 ms of work, and the caller did none of it.
//!
//! Here the shares are small and numbered. The caller takes them from the
//! first moment; helpers (rayon's workers, asked with `spawn`) take them
//! too once they run. When none is left the caller closes the taking and
//! waits only for the shares that were taken and are not yet done. A
//! helper that has not begun is not waited for: it finds the taking closed
//! and leaves, touching nothing of the caller's.
//!
//! How that holds: one word holds the next share's number, the count of
//! shares being worked on, and the closed bit. To take a share is one
//! compare-and-exchange on it (not closed, a share left: the number and
//! the count step together); to close is one `fetch_or`. The caller's
//! closure is reached only after a share was taken, and the caller does
//! not return before the count is zero with the bit set: so nothing of its
//! frame is touched after it returned. A panic in a helper's share is
//! caught there and raised on the caller after the wait; a panic in the
//! caller's own share closes and waits as it unwinds.

#![cfg_attr(not(windows), allow(dead_code))]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed}};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The slots of a share, about.
pub(crate) const SHARE_SLOTS: u64 = 1024;

/// Whether the switch is set.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_HEAP_SYNC_CALLER").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "VICTORY_HEAP_SYNC_CALLER=1: the heap sync's shares (about {SHARE_SLOTS} slots each) are done by the thread that asks, with \
                 rayon's workers taking what is left; a helper that has not begun is not waited for"
            );
        }
        on
    })
}

const CLOSED: u64 = 1 << 63;
const WORKING_ONE: u64 = 1 << 32;
const NEXT: u64 = WORKING_ONE - 1;

fn working(state: u64) -> u64 {
    (state & !CLOSED) >> 32
}

/// A taking's shares, between the caller and its helpers.
struct Shared {
    /// The next share's number (the low 32 bits), the shares being worked on, the closed bit.
    state: AtomicU64,
    count: u64,
    /// The caller's closure. Reached only with a share taken (see the module's note).
    job: *const (dyn Fn(usize) + Sync),
    /// A helper's share panicked.
    panicked: AtomicBool,
    /// Shares the helpers did.
    helped: AtomicU64,
    lock: Mutex<()>,
    idle: Condvar,
}

// SAFETY: `job` is a shared reference to a `Sync` closure, used from several threads only while the
// caller keeps it alive (a share taken, the taking not yet left: the module's note).
unsafe impl Send for Shared {}
// SAFETY: as above; the rest is atomics and a lock.
unsafe impl Sync for Shared {}

/// A share taken: given back when dropped (a panic in the share too).
struct Taken<'a>(&'a Shared);

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let state = self.0.state.fetch_sub(WORKING_ONE, AcqRel) - WORKING_ONE;
        if state & CLOSED != 0 && working(state) == 0 {
            // (Under the lock: the caller is either before its look at the count, or waiting.)
            let _held = self.0.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.0.idle.notify_all();
        }
    }
}

impl Shared {
    /// The next share, if the taking is not closed and one is left: one exchange.
    fn take(&self) -> Option<(usize, Taken<'_>)> {
        let mut state = self.state.load(Acquire);
        loop {
            if state & CLOSED != 0 || (state & NEXT) >= self.count {
                return None;
            }
            match self.state.compare_exchange_weak(state, state + 1 + WORKING_ONE, AcqRel, Acquire) {
                Ok(_) => return Some(((state & NEXT) as usize, Taken(self))),
                Err(now) => state = now,
            }
        }
    }

    /// A helper: shares while there are any. A panic in one is kept for the caller.
    fn help(&self) {
        while let Some((share, _taken)) = self.take() {
            // SAFETY: a share is taken, so the caller has not left the taking: its closure lives.
            let job = unsafe { &*self.job };
            if catch_unwind(AssertUnwindSafe(|| job(share))).is_err() {
                self.panicked.store(true, Relaxed);
            }
            self.helped.fetch_add(1, Relaxed);
        }
    }

    /// Closes the taking and waits for the shares taken and not done. How long it waited.
    fn close(&self) -> Duration {
        let state = self.state.fetch_or(CLOSED, AcqRel);
        if working(state) == 0 {
            return Duration::ZERO;
        }
        let began = Instant::now();
        // A share's end is near more often than not: a short spin first.
        for _ in 0..200 {
            if working(self.state.load(Acquire)) == 0 {
                return began.elapsed();
            }
            std::hint::spin_loop();
        }
        let mut held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        while working(self.state.load(Acquire)) != 0 {
            // (The wake is told under the lock; the limit is a second line of defence, not the way out.)
            held = self.idle.wait_timeout(held, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner()).0;
        }
        began.elapsed()
    }
}

/// Closes as the caller leaves, however it leaves.
struct Closing<'a>(&'a Shared);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        let _ = self.0.close();
    }
}

/// What a taking came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Done {
    /// Shares the caller did, and the helpers.
    pub(crate) own: u64,
    pub(crate) helped: u64,
    /// How long the caller waited at the end for shares taken by helpers.
    pub(crate) waited: Duration,
}

/// `job(i)` for every `i` below `count`, each once: on this thread, and on
/// up to `helpers` others that `spawn` starts whenever it will. Returns
/// when every share is done; a helper that has not begun by then does
/// nothing. Panics (after the wait) if a share panicked.
pub(crate) fn run_with<F: Fn(usize) + Sync>(count: usize, helpers: usize, spawn: impl Fn(Box<dyn FnOnce() + Send>), job: F) -> Done {
    let job: &(dyn Fn(usize) + Sync) = &job;
    // SAFETY: the lifetime alone is put out of the type; the pointer is used as the module's note says.
    let job: *const (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(job) };
    let shared = Arc::new(Shared {
        state: AtomicU64::new(0),
        count: (count as u64).min(NEXT),
        job,
        panicked: AtomicBool::new(false),
        helped: AtomicU64::new(0),
        lock: Mutex::new(()),
        idle: Condvar::new(),
    });
    let closing = Closing(&shared);
    for _ in 0..helpers.min(count.saturating_sub(1)) {
        let shared = Arc::clone(&shared);
        spawn(Box::new(move || shared.help()));
    }
    let mut own = 0;
    while let Some((share, _taken)) = shared.take() {
        // SAFETY: this is the caller's own closure, alive in this call.
        (unsafe { &*shared.job })(share);
        own += 1;
    }
    let waited = shared.close();
    drop(closing);
    if shared.panicked.load(Relaxed) {
        panic!("a share of the heap sync panicked on a helper's thread");
    }
    let done = Done { own, helped: shared.helped.load(Relaxed), waited };
    count_taking(done);
    done
}

/// [`run_with`] with rayon's workers as the helpers.
#[cfg(windows)]
pub(crate) fn run<F: Fn(usize) + Sync>(count: usize, helpers: usize, job: F) -> Done {
    run_on(crate::sync_workers::selected_pool(), count, helpers, job)
}

#[cfg(windows)]
fn run_on<F: Fn(usize) + Sync>(pool: Option<&rayon::ThreadPool>, count: usize, helpers: usize, job: F) -> Done {
    // Keep the submitter on its own thread. Only helpers use the pool.
    run_with(count, helpers, |help| match pool {
        Some(own) => own.spawn(help),
        None => rayon::spawn(help),
    }, job)
}

mod n {
    pub(super) const TAKINGS: usize = 0;
    pub(super) const OWN: usize = 1;
    pub(super) const HELPED: usize = 2;
    pub(super) const WAITED_NS: usize = 3;
    pub(super) const WAITED_MAX_NS: usize = 4;
    pub(super) const ALONE: usize = 5;
    pub(super) const COUNT: usize = 6;
}
static N: [AtomicU64; n::COUNT] = [const { AtomicU64::new(0) }; n::COUNT];

fn count_taking(done: Done) {
    N[n::TAKINGS].fetch_add(1, Relaxed);
    N[n::OWN].fetch_add(done.own, Relaxed);
    N[n::HELPED].fetch_add(done.helped, Relaxed);
    N[n::ALONE].fetch_add(u64::from(done.helped == 0), Relaxed);
    let waited = done.waited.as_nanos() as u64;
    N[n::WAITED_NS].fetch_add(waited, Relaxed);
    N[n::WAITED_MAX_NS].fetch_max(waited, Relaxed);
}

/// The line after the frame summary over `frames` frames; `None` without the switch or with no taking.
pub(crate) fn line(frames: f64) -> Option<String> {
    if !on() {
        return None;
    }
    let c: [u64; n::COUNT] = std::array::from_fn(|i| N[i].swap(0, Relaxed));
    words(c, frames.max(1.0))
}

fn words(c: [u64; n::COUNT], frames: f64) -> Option<String> {
    if c[n::TAKINGS] == 0 {
        return None;
    }
    let a = |i: usize| c[i] as f64 / frames;
    Some(format!(
        "heap sync by the caller (VICTORY_HEAP_SYNC_CALLER=1): takings shared {:.2} a frame, shares done by the caller {:.1} a frame and by \
         helpers {:.1}; takings no helper reached {:.2} a frame; the caller waited at the end for helpers' shares {:.3} ms a frame (the \
         longest {:.3} ms)",
        a(n::TAKINGS),
        a(n::OWN),
        a(n::HELPED),
        a(n::ALONE),
        c[n::WAITED_NS] as f64 / 1e6 / frames,
        c[n::WAITED_MAX_NS] as f64 / 1e6
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// The helpers `spawn` was given, kept to be run when the test says.
    type Kept = Mutex<Vec<Box<dyn FnOnce() + Send>>>;

    fn keep(kept: &Kept) -> impl Fn(Box<dyn FnOnce() + Send>) + '_ {
        move |help| kept.lock().unwrap().push(help)
    }

    #[cfg(windows)]
    #[test]
    fn assisted_sync_keeps_helpers_in_the_selected_pool() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let caller = std::thread::current().id();
        let (sent, got) = std::sync::mpsc::channel();
        let got = Mutex::new(got);
        let seen = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let done = run_on(Some(&pool), 2, 1, |i| {
            seen[i].fetch_add(1, Relaxed);
            if std::thread::current().id() == caller {
                // Ensure the helper runs, even if the caller won the first share.
                got.lock().unwrap().recv_timeout(Duration::from_secs(5)).expect("helper");
            } else {
                assert!(pool.current_thread_index().is_some());
                sent.send(()).unwrap();
            }
        });
        assert!(done.helped > 0);
        assert_eq!(done.own + done.helped, 2);
        assert!(seen.iter().all(|n| n.load(Relaxed) == 1));
    }

    /// No helper ever runs: the caller does every share, once each, and waits for nothing.
    #[test]
    fn with_no_helper_the_caller_does_every_share() {
        let kept = Kept::default();
        let seen: Vec<AtomicUsize> = (0..100).map(|_| AtomicUsize::new(0)).collect();
        let done = run_with(100, 5, keep(&kept), |i| {
            seen[i].fetch_add(1, Relaxed);
        });
        assert!(seen.iter().all(|n| n.load(Relaxed) == 1));
        assert_eq!((done.own, done.helped, done.waited), (100, 0, Duration::ZERO));
        // (Helpers were asked for, five of them; none had run.)
        assert_eq!(kept.lock().unwrap().len(), 5);
        // No helpers asked for at all, and one share: the same.
        let none = run_with(1, 0, |_| panic!("no helper is asked for"), |i| assert_eq!(i, 0));
        assert_eq!((none.own, none.helped), (1, 0));
        assert_eq!(run_with(0, 5, |_| panic!("nothing to share"), |_| panic!("no share")).own, 0);
    }

    /// A helper that begins after the taking was closed does nothing: the
    /// caller's closure is not called, though what it borrowed is gone.
    #[test]
    fn a_late_helper_finds_the_taking_closed_and_touches_nothing() {
        let kept = Kept::default();
        let calls = Arc::new(AtomicUsize::new(0));
        {
            let frame = vec![1u32; 64];
            let counted = Arc::clone(&calls);
            let done = run_with(8, 3, keep(&kept), |i| {
                assert_eq!(frame[i], 1);
                counted.fetch_add(1, Relaxed);
            });
            assert_eq!(done.own, 8);
        }
        // The caller has left, its frame is dropped; now the helpers get their cores.
        let late: Vec<_> = std::mem::take(&mut *kept.lock().unwrap());
        assert_eq!(late.len(), 3);
        let threads: Vec<_> = late.into_iter().map(std::thread::spawn).collect();
        threads.into_iter().for_each(|t| t.join().expect("a late helper leaves quietly"));
        assert_eq!(calls.load(Relaxed), 8);
    }

    /// Helpers on threads of their own: every share once, whoever did it,
    /// and the result is the one thread's. The caller returns only after
    /// the helpers' shares are done.
    #[test]
    fn with_helpers_every_share_is_done_once_and_the_sum_is_the_same() {
        let want: u64 = (0..4000u64).map(|i| i * i).sum();
        for _ in 0..50 {
            let sum = AtomicU64::new(0);
            let seen: Vec<AtomicUsize> = (0..4000).map(|_| AtomicUsize::new(0)).collect();
            let in_flight = AtomicUsize::new(0);
            let done = run_with(
                4000,
                5,
                |help| {
                    std::thread::spawn(help);
                },
                |i| {
                    in_flight.fetch_add(1, Relaxed);
                    seen[i].fetch_add(1, Relaxed);
                    sum.fetch_add((i * i) as u64, Relaxed);
                    in_flight.fetch_sub(1, Relaxed);
                },
            );
            // (Read right after the return: no share is still at work.)
            assert_eq!(in_flight.load(Relaxed), 0);
            assert_eq!(sum.load(Relaxed), want);
            assert!(seen.iter().all(|n| n.load(Relaxed) == 1));
            assert_eq!(done.own + done.helped, 4000);
        }
    }

    /// A share that panics, on a helper or on the caller: the caller does
    /// not hang, the panic comes out of the call, and by then no share is
    /// at work.
    #[test]
    fn a_panic_in_a_share_comes_out_of_the_call_after_the_wait() {
        // On a helper: the caller's shares wait on a gate until the helper has taken the bad one.
        let in_flight = Arc::new(AtomicUsize::new(0));
        let helper_took = Arc::new(AtomicBool::new(false));
        let caller_thread = std::thread::current().id();
        let out = catch_unwind(AssertUnwindSafe(|| {
            run_with(
                64,
                1,
                |help| {
                    std::thread::spawn(help);
                },
                |_| {
                    in_flight.fetch_add(1, Relaxed);
                    if std::thread::current().id() == caller_thread {
                        // (The caller goes slowly until the helper has had a share.)
                        let began = Instant::now();
                        while !helper_took.load(Relaxed) && began.elapsed() < Duration::from_secs(5) {
                            std::thread::yield_now();
                        }
                        in_flight.fetch_sub(1, Relaxed);
                    } else {
                        helper_took.store(true, Relaxed);
                        in_flight.fetch_sub(1, Relaxed);
                        panic!("a helper's share");
                    }
                },
            )
        }));
        assert!(helper_took.load(Relaxed), "the helper never ran: the test proved nothing");
        assert!(out.is_err());
        assert_eq!(in_flight.load(Relaxed), 0);
        // On the caller, with nothing else at work: out it comes, and helpers kept for later find it closed.
        let kept = Kept::default();
        let calls = AtomicUsize::new(0);
        let out = catch_unwind(AssertUnwindSafe(|| {
            run_with(8, 2, keep(&kept), |i| {
                calls.fetch_add(1, Relaxed);
                if i == 2 {
                    panic!("the caller's share");
                }
            })
        }));
        assert!(out.is_err());
        assert_eq!(calls.load(Relaxed), 3);
        let late: Vec<_> = std::mem::take(&mut *kept.lock().unwrap());
        late.into_iter().for_each(|help| help());
        assert_eq!(calls.load(Relaxed), 3);
    }

    #[test]
    fn the_line_counts_the_callers_shares_and_its_wait() {
        let mut c = [0u64; n::COUNT];
        (c[n::TAKINGS], c[n::OWN], c[n::HELPED], c[n::ALONE]) = (20, 300, 100, 5);
        (c[n::WAITED_NS], c[n::WAITED_MAX_NS]) = (5_000_000, 1_500_000);
        let line = words(c, 10.0).unwrap();
        assert!(line.contains("takings shared 2.00 a frame, shares done by the caller 30.0 a frame and by helpers 10.0"), "{line}");
        assert!(line.ends_with("for helpers' shares 0.500 ms a frame (the longest 1.500 ms)"), "{line}");
        assert_eq!(words([0; n::COUNT], 10.0), None);
    }
}
