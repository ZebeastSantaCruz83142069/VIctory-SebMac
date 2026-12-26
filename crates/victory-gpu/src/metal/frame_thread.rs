//! mac: `VICTORY_METAL_FRAME_THREAD=1` (off by default, log only): what the
//! title's threads that submit, present and close lists spend a frame on.
//!
//! Every thread measures itself, at its own calls, through the bridge, which
//! asks macOS: under Wine `GetThreadTimes` gives 0 for another thread and the
//! whole process's time for the calling one (17 December 2026, the test
//! below), and to ask macOS for another thread by its block could stop threads. So its window closes at its
//! first call after the lines were said, and the lines tell of the window
//! before: some 5 s late.
//!
//! Every 5 s, per frame, a line for each thread that called
//! `ExecuteCommandLists` or PresentX: its processor time (`GetThreadTimes`),
//! its time in our `execute` (the heap sync, `upload_viewed`, the rest up to
//! the end of `pump`) and in our `present` (of which waiting for the present
//! before), its waits for the GPU in the title's patched fence waits
//! (`victory_loader::amd`, which counts them by thread), and what is left of
//! the window. One more line has the threads that closed lists: their
//! processor time and how many each closed.
//!
//! Reading it: the processor time is what the thread computed; in the rest of
//! the frame it waited, or got no core (8.5 of 10 were busy), which the line
//! cannot tell apart. Waits through events (`SetEventOnCompletion`) and fences
//! read straight from memory are in what is left, not in the GPU waits.

#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Whether the switch is on (read and said once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_FRAME_THREAD");
        if on {
            tracing::info!("VICTORY_METAL_FRAME_THREAD=1: the submitting, presenting and closing threads' time a frame, a line each every 5 s (log only)");
        }
        on
    })
}

/// A part of a thread's time, in nanoseconds since the last line.
#[derive(Clone, Copy)]
pub(crate) enum Part {
    Execute = 0,
    HeapSync = 1,
    Upload = 2,
    Present = 3,
    PresentQueue = 4,
}
const PARTS: usize = 5;

/// What a thread did how many times since the last line.
#[derive(Clone, Copy)]
enum Call {
    Execute = 0,
    Present = 1,
    Close = 2,
}

/// The calling thread's open window.
struct Open {
    epoch: u64,
    since: Instant,
    frame: u64,
    /// Its processor time (100 ns units) and GPU waits (ns) at the start.
    processor: u64,
    waits: u64,
    ns: [u64; PARTS],
    calls: [u64; 3],
}

/// Counts the times the lines were said: a thread whose window is of an
/// earlier one closes it.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// Windows closed and not said yet.
static CLOSED: Mutex<Vec<Window>> = Mutex::new(Vec::new());

/// The GPU waits of a thread so far in ns, by its id
/// (`victory_loader::amd::thread_waits`; that crate is not ours to name).
static WAITS: OnceLock<fn(u32) -> u64> = OnceLock::new();

/// Takes the count of the title's waits for the GPU by thread.
pub(crate) fn waits_from(of: fn(u32) -> u64) {
    let _ = WAITS.set(of);
}

fn waits(id: u32) -> u64 {
    WAITS.get().map_or(0, |of| of(id))
}

/// The calling thread's processor time so far in 100 ns units (0 without
/// the bridge).
fn processor_time() -> u64 {
    super::thread_cpu_ns().unwrap_or(0) / 100
}

#[cfg(windows)]
fn thread_id() -> u32 {
    // SAFETY: no arguments, no failure.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn thread_id() -> u32 {
    0
}

impl Open {
    fn new() -> Open {
        Open {
            epoch: EPOCH.load(Relaxed),
            since: Instant::now(),
            frame: crate::frame::current(),
            processor: processor_time(),
            waits: waits(thread_id()),
            ns: [0; PARTS],
            calls: [0; 3],
        }
    }

    /// This window up to `next`, which begins now.
    fn closed(&self, next: &Open) -> Window {
        Window {
            id: thread_id(),
            ms: next.since.duration_since(self.since).as_secs_f64() * 1e3,
            frames: next.frame.saturating_sub(self.frame).max(1),
            processor: next.processor.saturating_sub(self.processor) as f64 / 1e4,
            parts: self.ns.map(|ns| ns as f64 / 1e6),
            calls: self.calls,
            waits: next.waits.saturating_sub(self.waits) as f64 / 1e6,
        }
    }
}

/// `f` on the calling thread's window; `end`: a call of its ends here, so
/// that the window may too.
fn mine(end: bool, f: impl FnOnce(&mut Open)) {
    thread_local! {
        static MINE: RefCell<Option<Open>> = const { RefCell::new(None) };
    }
    MINE.with_borrow_mut(|open| {
        let window = open.get_or_insert_with(Open::new);
        f(window);
        if end && window.epoch != EPOCH.load(Relaxed) {
            let next = Open::new();
            let closed = window.closed(&next);
            *window = next;
            CLOSED.lock().unwrap_or_else(|e| e.into_inner()).push(closed);
        }
    });
}

/// Counts `time` to the calling thread's `part`.
pub(crate) fn add(part: Part, time: Duration) {
    if on() {
        mine(false, |w| w.ns[part as usize] += time.as_nanos() as u64);
    }
}

/// The calling thread is in our `execute` or `present` until this goes.
pub(crate) struct Inside(Option<(Call, Instant)>);

pub(crate) fn executing() -> Inside {
    Inside(on().then(|| (Call::Execute, Instant::now())))
}

pub(crate) fn presenting() -> Inside {
    Inside(on().then(|| (Call::Present, Instant::now())))
}

impl Drop for Inside {
    fn drop(&mut self) {
        let Some((call, started)) = self.0 else { return };
        let part = if matches!(call, Call::Present) { Part::Present } else { Part::Execute };
        add(part, started.elapsed());
        mine(true, |w| w.calls[call as usize] += 1);
        if matches!(call, Call::Present) {
            report();
        }
    }
}

/// The calling thread closed a list.
pub(crate) fn closed() {
    if on() {
        mine(true, |w| w.calls[Call::Close as usize] += 1);
    }
}

/// One thread's window, in milliseconds.
struct Window {
    id: u32,
    ms: f64,
    frames: u64,
    processor: f64,
    parts: [f64; PARTS],
    calls: [u64; 3],
    waits: f64,
}

/// The lines every 5 s, from the presenting thread: the windows closed since
/// the last ones; then every thread's next call closes another.
fn report() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(5) {
            return;
        }
        *last = Some(Instant::now());
    }
    let windows = std::mem::take(&mut *CLOSED.lock().unwrap_or_else(|e| e.into_inner()));
    EPOCH.fetch_add(1, Relaxed);
    for line in lines(windows) {
        tracing::info!("{line}");
    }
}

fn lines(mut windows: Vec<Window>) -> Vec<String> {
    let a_frame = |w: &Window, ms: f64| ms / w.frames as f64;
    windows.sort_by(|a, b| a_frame(b, b.processor).total_cmp(&a_frame(a, a.processor)));
    let mut out: Vec<String> = windows
        .iter()
        .filter(|w| w.calls[0] + w.calls[1] > 0)
        .map(|w| {
            let per = |ms: f64| a_frame(w, ms);
            let role = match (w.calls[0] > 0, w.calls[1] > 0) {
                (true, true) => "submits and presents",
                (true, false) => "submits",
                _ => "presents",
            };
            let closes = if w.calls[2] > 0 { format!(" and closes {:.1} lists", per(w.calls[2] as f64)) } else { String::new() };
            let [execute, sync, upload, present, queue] = w.parts;
            format!(
                "frame thread {} {role}{closes} ({:.1} s, {} frames of {:.1} ms; per frame): processor {:.2} ms; \
                 in execute {:.2} ms ({:.1} times: heap_sync {:.2}, upload_viewed {:.2}, the rest {:.2}); \
                 in present {:.2} ms (behind the one before {:.2}); GPU waits {:.2} ms; the title's own and other waits {:.2} ms",
                w.id,
                w.ms / 1e3,
                w.frames,
                per(w.ms),
                per(w.processor),
                per(execute),
                per(w.calls[0] as f64),
                per(sync),
                per(upload),
                per((execute - sync - upload).max(0.0)),
                per(present),
                per(queue),
                per(w.waits),
                per((w.ms - execute - present - w.waits).max(0.0)),
            )
        })
        .collect();
    let closers: Vec<String> = windows
        .iter()
        .filter(|w| w.calls[0] + w.calls[1] == 0)
        .map(|w| {
            let per = |ms: f64| a_frame(w, ms);
            format!("{} processor {:.2} ms, {:.1} lists, GPU waits {:.2} ms", w.id, per(w.processor), per(w.calls[2] as f64), per(w.waits))
        })
        .collect();
    if !closers.is_empty() {
        out.push(format!("frame threads closing lists alone (per frame): {}", closers.join(" | ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the lines stand on: a thread's own processor time grows while it
    /// computes and not while it sleeps, whatever other threads do meanwhile
    /// (Wine's `GetThreadTimes` counted theirs too: 1500 ms for these 200).
    #[cfg(windows)]
    #[test]
    fn processor_time_grows_with_work_and_not_with_sleep() {
        if super::super::metal().is_none() {
            println!("SKIPPED processor_time_grows_with_work_and_not_with_sleep: no Metal bridge");
            return;
        }
        let ms = |from: u64| (processor_time() - from) as f64 / 1e4;
        let done = std::sync::atomic::AtomicBool::new(false);
        let done = &done;
        std::thread::scope(|s| {
            // Three threads that compute beside it.
            for _ in 0..3 {
                s.spawn(move || {
                    while !done.load(Relaxed) {
                        std::hint::spin_loop();
                    }
                });
            }
            let (start, started) = (processor_time(), Instant::now());
            while started.elapsed() < Duration::from_millis(200) {
                std::hint::spin_loop();
            }
            let worked = ms(start);
            let start = processor_time();
            std::thread::sleep(Duration::from_millis(200));
            let slept = ms(start);
            done.store(true, Relaxed);
            println!("200 ms of work: {worked:.1} ms; 200 ms of sleep: {slept:.1} ms");
            // (Other tests run beside it too: it may have had no core for a while.)
            assert!(worked > 20.0 && worked < 230.0, "{worked}");
            assert!(slept < 20.0, "{slept}");
        });
    }

    /// Wine maps the priority steps around normal to fixed Mach deltas.
    /// The task's own scheduling priority shifts the whole scale (normal
    /// was 31 during play and 26 in a background test process).
    #[cfg(windows)]
    #[test]
    fn a_threads_priority_on_macos_follows_the_one_it_sets() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        if super::super::metal().is_none() {
            println!("SKIPPED a_threads_priority_on_macos_follows_the_one_it_sets: no Metal bridge");
            return;
        }
        // Sleeping at idle can leave the test thread unscheduled under load.
        // Take that reading immediately and return to normal before yielding.
        let read = std::thread::spawn(|| {
            [0, -1, -2, -15, 1, 2, 15].map(|windows| {
                // SAFETY: the calling thread's own priority.
                let set = unsafe { SetThreadPriority(GetCurrentThread(), windows) };
                assert_ne!(set, 0, "priority {windows} was not set");
                if windows != -15 {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let reading = super::super::thread_mac_priority();
                // SAFETY: restore only this test thread.
                let reset = unsafe { SetThreadPriority(GetCurrentThread(), 0) };
                assert_ne!(reset, 0, "could not restore normal priority");
                (windows, reading.expect("the bridge's answer"))
            })
        })
        .join()
        .expect("the thread");
        for (windows, [base, current]) in read {
            println!("Windows priority {windows}: macOS base {base}, current {current}");
        }
        let base = |windows: i32| read.iter().find(|r| r.0 == windows).expect("read").1[0];
        let delta = |p| i64::from(base(p)) - i64::from(base(0));
        assert_eq!([-2, -1, 1, 2].map(delta), [-9, -4, 5, 9], "Wine priority steps from normal");
        assert!(base(-15) < base(-2) && base(2) < base(15), "idle and time-critical bracket the ordinary priorities");
    }

    /// A thread below normal stands at highest while raised and has its own
    /// place back after it; one that was given another priority meanwhile
    /// keeps that; one that stands as high is left alone. Windows reads what
    /// was set all along.
    #[cfg(windows)]
    #[test]
    fn a_raised_thread_gets_its_own_place_back() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};
        if super::super::metal().is_none() {
            println!("SKIPPED a_raised_thread_gets_its_own_place_back: no Metal bridge");
            return;
        }
        std::thread::spawn(|| {
            // SAFETY: the calling thread's own priority.
            let set = |windows| assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), windows) }, 0);
            // SAFETY: as above.
            let read = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let base = || super::super::thread_mac_priority().expect("the bridge's answer")[0];
            let [normal, below, lowest, highest] = [0, -1, -2, 2].map(|windows| {
                set(windows);
                base()
            });
            set(-1);
            for _ in 0..3 {
                let raised = super::super::raised().expect("it stands lower");
                assert_eq!((base(), read()), (highest, -1));
                assert!(super::super::raised().is_none(), "raised already");
                assert_eq!(base(), highest, "what was not raised gives nothing back");
                drop(raised);
                assert_eq!((base(), read()), (below, -1));
            }
            let raised = super::super::raised();
            set(-2);
            drop(raised);
            assert_eq!((base(), read()), (lowest, -2), "set meanwhile");
            for windows in [2, 15] {
                set(windows);
                let was = base();
                assert!(super::super::raised().is_none(), "{windows} stands as high");
                assert_eq!(base(), was);
            }
            set(0);
            assert_eq!(base(), normal);
        })
        .join()
        .expect("the thread");
    }

    /// A thread's window closes at its first call after the lines, with what
    /// it did since the last.
    #[cfg(windows)]
    #[test]
    fn a_window_closes_at_the_threads_next_call() {
        std::thread::spawn(|| {
            let id = thread_id();
            let closed = || -> Vec<([u64; 3], f64)> {
                CLOSED.lock().unwrap().iter().filter(|w| w.id == id).map(|w| (w.calls, w.parts[Part::HeapSync as usize])).collect()
            };
            mine(true, |w| w.calls[0] += 1);
            mine(false, |w| w.ns[Part::HeapSync as usize] += 3_000_000);
            mine(true, |w| w.calls[0] += 1);
            assert!(closed().is_empty());
            EPOCH.fetch_add(1, Relaxed);
            mine(false, |w| w.ns[Part::HeapSync as usize] += 1_000_000);
            assert!(closed().is_empty(), "in the middle of a call");
            mine(true, |w| w.calls[0] += 1);
            assert_eq!(closed(), [([3, 0, 0], 4.0)]);
            mine(true, |w| w.calls[2] += 1);
            assert_eq!(closed().len(), 1);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn each_thread_has_its_line_by_what_it_does() {
        let w = |id, processor: f64, calls, parts| Window { id, ms: 5000.0, frames: 100, processor, parts, calls, waits: 500.0 };
        let out = lines(vec![
            w(3, 900.0, [0, 0, 400], [0.0; PARTS]),
            w(1, 2500.0, [300, 100, 100], [800.0, 300.0, 100.0, 200.0, 50.0]),
            w(4, 1200.0, [0, 0, 200], [0.0; PARTS]),
        ]);
        assert_eq!(out, [
            "frame thread 1 submits and presents and closes 1.0 lists (5.0 s, 100 frames of 50.0 ms; per frame): processor 25.00 ms; \
             in execute 8.00 ms (3.0 times: heap_sync 3.00, upload_viewed 1.00, the rest 4.00); in present 2.00 ms (behind the one before 0.50); \
             GPU waits 5.00 ms; the title's own and other waits 35.00 ms",
            "frame threads closing lists alone (per frame): 4 processor 12.00 ms, 2.0 lists, GPU waits 5.00 ms | \
             3 processor 9.00 ms, 4.0 lists, GPU waits 5.00 ms",
        ]);
    }
}
