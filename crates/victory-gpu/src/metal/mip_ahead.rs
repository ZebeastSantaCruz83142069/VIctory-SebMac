//! Adapted from Twister's ZverDVD 0.6.5 mip_ahead (098a8d38), 2026-12-29.
//! With VICTORY_MIPS_BURST_AHEAD=1 an upload backlog can make the submitter's
//! textures ahead of time. Only empty allocations can move. Uploads, copies,
//! exchanges, recorded flags and descriptor writes stay on the original drain.
//! The worker takes weak names newest first while the drain starts at the front.
//! A refused allocation must remain retryable by the drain.

use std::sync::{Arc, Mutex, OnceLock, Weak};

const BURST: usize = 128;
const MAX_NAMES: usize = 2048;
const MAX_BYTES: u64 = 64 << 20;
const MAX_TEXTURE: u64 = 4 << 20;
const RESERVE: u64 = 2 << 30;

/// A conservative charge for tight upload bytes. Metal also has a minimum
/// page footprint. This is a limit on estimates, not driver accounting.
fn charge(bytes: u64, remaining: u64) -> Option<u64> {
    if !(1..=MAX_TEXTURE).contains(&bytes) {
        return None;
    }
    let cost = bytes.next_multiple_of(16 << 10);
    (cost <= remaining).then_some(cost)
}

fn room(available: Option<u64>, low: u64) -> bool {
    available.is_some_and(|n| n.saturating_sub(low.max(RESERVE)) >= MAX_BYTES)
}

struct Names<T> {
    jobs: Vec<Weak<T>>,
    total: usize,
    sealed: bool,
}

impl<T> Names<T> {
    const fn new() -> Self {
        Self { jobs: Vec::new(), total: 0, sealed: false }
    }

    /// Some(true) once at the threshold. The cap applies across the whole
    /// batch even if the helper consumes names faster than they arrive.
    fn push(&mut self, t: &Arc<T>) -> Option<bool> {
        if self.sealed || self.total >= MAX_NAMES {
            return None;
        }
        if self.jobs.last().is_some_and(|last| last.as_ptr() == Arc::as_ptr(t)) {
            return Some(false);
        }
        self.jobs.try_reserve(1).ok()?;
        self.jobs.push(Arc::downgrade(t));
        self.total += 1;
        Some(self.total == BURST)
    }

    fn reset(&mut self) {
        self.jobs.clear();
        self.total = 0;
        self.sealed = false;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    Skipped,
    Made,
    Refused,
}

/// OnceLock::get_or_try_init is unavailable on the workspace toolchain.
/// Both paths use the same per-texture gate when speculation is enabled.
/// A ready entry never locks. Only the regular caller may publish None.
pub(crate) fn get_or_make<'a, T>(
    slot: &'a OnceLock<Option<T>>,
    gate: &Mutex<()>,
    enabled: bool,
    met: impl FnOnce(),
    make: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    if let Some(done) = slot.get() {
        return done.as_ref();
    }
    let _guard = enabled.then(|| match gate.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            met();
            gate.lock().unwrap_or_else(|e| e.into_inner())
        }
    });
    slot.get_or_init(make).as_ref()
}

pub(crate) fn prepare<T>(
    slot: &OnceLock<Option<T>>,
    gate: &Mutex<()>,
    make: impl FnOnce() -> Option<T>,
) -> Attempt {
    let Ok(_guard) = gate.try_lock() else { return Attempt::Skipped };
    if slot.get().is_some() {
        return Attempt::Skipped;
    }
    let Some(value) = make() else { return Attempt::Refused };
    if slot.set(Some(value)).is_ok() { Attempt::Made } else { Attempt::Skipped }
}

#[cfg(windows)]
pub(crate) use live::*;

#[cfg(windows)]
mod live {
    use super::*;
    use crate::metal::mipcard::Hosted;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Condvar, MutexGuard};
    use std::thread::{Builder, JoinHandle};
    use std::time::{Duration, Instant};

    static STARTED: AtomicU64 = AtomicU64::new(0);
    static SPAWN_US: AtomicU64 = AtomicU64::new(0);
    static JOIN_US: AtomicU64 = AtomicU64::new(0);
    static MADE: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    static MET: AtomicU64 = AtomicU64::new(0);
    static REFUSED: AtomicU64 = AtomicU64::new(0);
    static LIMITED: AtomicU64 = AtomicU64::new(0);
    static PRESSURE: AtomicU64 = AtomicU64::new(0);
    static NAMES: Mutex<Names<Hosted>> = Mutex::new(Names::new());
    static MORE: Condvar = Condvar::new();
    // The handle lock serializes creation with the drain. Neither lock
    // is held across a join. The helper never needs the handle lock.
    static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let one = |key| std::env::var(key).is_ok_and(|v| v.trim() == "1");
            if !one("VICTORY_MIPS_BURST_AHEAD") || !crate::mips::on() {
                return false;
            }
            if one("VICTORY_MIPS_TEXTURE_EARLY") {
                tracing::warn!("mip burst helper off while VICTORY_MIPS_TEXTURE_EARLY=1");
                return false;
            }
            tracing::info!(BURST, MAX_NAMES, MAX_BYTES, "VICTORY_MIPS_BURST_AHEAD=1");
            true
        })
    }

    fn names() -> MutexGuard<'static, Names<Hosted>> {
        NAMES.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Under the original upload lock. Never starts a thread here.
    pub(crate) fn note(t: &Arc<Hosted>) -> bool {
        if !on() || t.asked() || !t.eligible_ahead() {
            return false;
        }
        let mut n = names();
        let wake = n.jobs.is_empty() && n.total >= BURST;
        let Some(start) = n.push(t) else {
            LIMITED.fetch_add(1, Relaxed);
            return false;
        };
        drop(n);
        if wake {
            MORE.notify_one();
        }
        start
    }

    /// Called after dropping the mip and upload locks. The drain may
    /// already have taken this burst by then.
    pub(crate) fn start() {
        let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        let n = names();
        if worker.is_some() || n.sealed || n.total < BURST {
            return;
        }
        drop(n);
        let then = Instant::now();
        match Builder::new().name("victory-mip-ahead".into()).spawn(work) {
            Ok(job) => {
                *worker = Some(job);
                STARTED.fetch_add(1, Relaxed);
            }
            Err(e) => tracing::warn!(%e, "mip helper unavailable, allocating on drain"),
        }
        SPAWN_US.fetch_add(then.elapsed().as_micros() as u64, Relaxed);
    }

    fn next() -> Option<Weak<Hosted>> {
        let mut n = names();
        if n.jobs.is_empty() && !n.sealed && n.total < MAX_NAMES {
            // A producer may still be filling this batch. Never leave a
            // waiting thread behind if the title stops submitting.
            n = MORE.wait_timeout(n, Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner()).0;
        }
        n.jobs.pop()
    }

    fn work() {
        use crate::release_copies::{Mode, host, mode};
        let low = match mode() {
            Mode::Host { free, .. } => free,
            _ => 0,
        };
        let mut left = MAX_BYTES;
        let mut until_check = 0;
        while let Some(weak) = next() {
            let Some(t) = weak.upgrade() else { continue };
            if t.asked() {
                continue;
            }
            let Some(cost) = t.bytes().and_then(|b| charge(b, left)) else {
                LIMITED.fetch_add(1, Relaxed);
                continue;
            };
            if until_check == 0 {
                if !room(host::memory().map(|m| m.available), low) {
                    PRESSURE.fetch_add(1, Relaxed);
                    break;
                }
                until_check = 64;
            }
            until_check -= 1;
            match t.prepare() {
                Attempt::Skipped => continue,
                Attempt::Refused => {
                    REFUSED.fetch_add(1, Relaxed);
                    break;
                }
                Attempt::Made => {
                    MADE.fetch_add(1, Relaxed);
                    BYTES.fetch_add(cost, Relaxed);
                    left -= cost;
                    if left == 0 {
                        LIMITED.fetch_add(1, Relaxed);
                        break;
                    }
                }
            }
        }
    }

    /// Exactly one drain records at a time, protected by hold_late.
    /// A later batch arriving during recording follows the usual path.
    pub(crate) struct Drain(Option<JoinHandle<()>>);

    pub(crate) fn seal() -> Option<Drain> {
        if !on() {
            return None;
        }
        let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        names().sealed = true;
        MORE.notify_one();
        Some(Drain(worker.take()))
    }

    impl Drop for Drain {
        fn drop(&mut self) {
            // Stop taking work before joining. Never wait while holding
            // any lock acquired by the helper.
            names().jobs.clear();
            MORE.notify_one();
            if let Some(job) = self.0.take() {
                let then = Instant::now();
                let result = job.join();
                JOIN_US.fetch_add(then.elapsed().as_micros() as u64, Relaxed);
                if result.is_err() {
                    tracing::warn!("mip helper stopped early");
                }
            }
            names().reset();
        }
    }

    pub(crate) fn met() {
        MET.fetch_add(1, Relaxed);
    }

    pub(crate) fn line(frames: u64) {
        if on() {
            tracing::info!(
                frames,
                bursts = STARTED.swap(0, Relaxed),
                spawn_us = SPAWN_US.swap(0, Relaxed),
                join_us = JOIN_US.swap(0, Relaxed),
                made = MADE.swap(0, Relaxed),
                charged_kib = BYTES.swap(0, Relaxed) >> 10,
                waits = MET.swap(0, Relaxed),
                refusals = REFUSED.swap(0, Relaxed),
                limited = LIMITED.swap(0, Relaxed),
                pressure = PRESSURE.swap(0, Relaxed),
                "mip textures ahead of drain"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_starts_once_and_takes_the_tail_without_owning_uploads() {
        let mut n = Names::new();
        let mut objects: Vec<_> = (0..BURST).map(Arc::new).collect();
        for (i, t) in objects.iter().enumerate() {
            assert_eq!(n.push(t), Some(i + 1 == BURST));
            assert_eq!(n.push(t), Some(false));
            assert_eq!(Arc::strong_count(t), 1);
        }
        drop(objects.pop());
        assert!(n.jobs.pop().unwrap().upgrade().is_none());
        assert_eq!(*n.jobs.pop().unwrap().upgrade().unwrap(), BURST - 2);
        assert!(objects.iter().enumerate().all(|(i, t)| i == **t));
        n.sealed = true;
        assert_eq!(n.push(&objects[0]), None);
        n.reset();
        assert!(n.jobs.is_empty());
        assert_eq!(n.push(&objects[0]), Some(false));
    }

    #[test]
    fn limits_apply_even_when_a_worker_pops_every_name() {
        let mut n = Names::new();
        for i in 0..MAX_NAMES {
            assert_eq!(n.push(&Arc::new(i)), Some(i + 1 == BURST));
            n.jobs.pop();
        }
        assert_eq!(n.push(&Arc::new(99)), None);
        assert_eq!(charge(0, MAX_BYTES), None);
        assert_eq!(charge(1, MAX_BYTES), Some(16 << 10));
        assert_eq!(charge(1, 4096), None);
        assert_eq!(charge(MAX_TEXTURE, MAX_TEXTURE), Some(MAX_TEXTURE));
        assert_eq!(charge(MAX_TEXTURE + 1, MAX_BYTES), None);
        assert_eq!(charge(u64::MAX, MAX_BYTES), None);
        assert!(!room(None, 0));
        assert!(!room(Some(RESERVE), 0));
        assert!(!room(Some(RESERVE + MAX_BYTES), RESERVE * 2));
        assert!(room(Some(RESERVE + MAX_BYTES), 0));
    }

    #[test]
    fn a_failed_prediction_leaves_one_normal_allocation_and_no_stale_null() {
        let (slot, gate) = (OnceLock::new(), Mutex::new(()));
        assert_eq!(prepare(&slot, &gate, || None), Attempt::Refused);
        assert!(slot.get().is_none());
        let ordinary = || get_or_make(&slot, &gate, true, || panic!(), || Some(7));
        assert_eq!(ordinary(), Some(&7));
        assert_eq!(prepare(&slot, &gate, || panic!()), Attempt::Skipped);
        assert_eq!(ordinary(), Some(&7));
        let refused = OnceLock::<Option<u8>>::new();
        assert_eq!(get_or_make(&refused, &gate, true, || panic!(), || None), None);
        assert_eq!(prepare(&refused, &gate, || panic!()), Attempt::Skipped);
        assert_eq!(refused.get(), Some(&None));
    }

    #[test]
    fn a_drain_meeting_the_worker_reuses_one_result() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let (slot, gate) = (OnceLock::new(), Mutex::new(()));
        let (began, making) = channel();
        let (met, release) = channel();
        std::thread::scope(|scope| {
            let (s, g) = (&slot, &gate);
            let job = scope.spawn(move || {
                prepare(s, g, || {
                    began.send(()).unwrap();
                    release.recv_timeout(Duration::from_secs(5)).unwrap();
                    Some(27)
                })
            });
            making.recv_timeout(Duration::from_secs(5)).unwrap();
            let result = get_or_make(&slot, &gate, true, || met.send(()).unwrap(), || panic!());
            assert_eq!(result, Some(&27));
            assert_eq!(job.join().unwrap(), Attempt::Made);
        });
        let _busy = gate.lock().unwrap();
        assert_eq!(prepare(&OnceLock::new(), &gate, || Some(0)), Attempt::Skipped);
    }

    #[cfg(windows)]
    fn hosted() -> Arc<crate::metal::mipcard::Hosted> {
        use crate::metal::mipcard::{Hosted, handle_shape};
        let mut desc = [0u32; 14];
        desc[0] = 3;
        (desc[4], desc[6], desc[7]) = (64, 64, 1 | 7 << 16);
        (desc[8], desc[9]) = (71, 1);
        Hosted::for_handle(&handle_shape(&desc, 0).unwrap()).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn made_ahead_is_the_same_texture_and_never_marks_a_preview_recorded() {
        use std::sync::atomic::Ordering::Acquire;
        if crate::metal::metal().is_none() {
            println!("SKIPPED made_ahead_is_the_same_texture_and_never_marks_a_preview_recorded: no bridge");
            return;
        }
        let _one = super::super::gpu_tests::ONE.lock().unwrap_or_else(|e| e.into_inner());
        let t = hosted();
        assert!(t.eligible_ahead());
        assert_eq!(t.prepare(), Attempt::Made);
        let first = t.texture().unwrap();
        assert_eq!(t.prepare(), Attempt::Skipped);
        assert!(Arc::ptr_eq(first, t.texture().unwrap()));
        assert!(!t.recorded.load(Acquire));
    }

    #[cfg(windows)]
    #[test]
    fn two_bursts_release_their_threads_and_all_texture_holds_at_drain() {
        use crate::metal::mipcard;
        if !on() || crate::metal::metal().is_none() {
            println!("SKIPPED two_bursts_release_their_threads_and_all_texture_holds_at_drain: needs burst mode and bridge");
            return;
        }
        let _one = super::super::gpu_tests::ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _late = crate::metal::queue::hold_late_alone();
        let before = mipcard::standing();
        for round in 0..2 {
            let all: Vec<_> = (0..BURST).map(|_| hosted()).collect();
            for (i, t) in all.iter().enumerate() {
                assert_eq!(note(t), i + 1 == BURST);
            }
            assert!(all.iter().all(|t| !t.asked()));
            start();
            let batch = seal().unwrap();
            if round == 0 {
                // Only the helper can publish the tail before the drain.
                // In round two let the drain race the worker immediately.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !all.last().unwrap().asked() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                assert!(all.last().unwrap().asked(), "the burst worker made no texture before drain");
            }
            for t in &all {
                assert!(t.texture().is_some());
            }
            drop(batch);
            assert_eq!(mipcard::standing(), before + BURST as u64);
            assert!(all.iter().all(|t| Arc::strong_count(t) == 1));
            drop(all);
            assert_eq!(mipcard::standing(), before);
        }
    }
}
