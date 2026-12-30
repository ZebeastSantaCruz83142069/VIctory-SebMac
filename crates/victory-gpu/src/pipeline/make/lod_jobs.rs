//! Keep the two below-normal mask workers. Demand goes directly to them as
//! before. At most one message for learned work can be queued or executing.
//! A draw can take any queued hint immediately, and never locks that queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::{Pending, lod_history, set_priority, waiting};

struct Jobs {
    // Some: a draw asked. None: recheck priorities and try one hint.
    send: Sender<Option<Arc<Pending>>>,
    requests: AtomicUsize,
    workers: usize,
    hints: Mutex<Hints>,
}

#[derive(Default)]
struct Hints {
    queued: VecDeque<Weak<Pending>>,
    busy: bool,
}

impl Hints {
    fn offer(&mut self, p: &Arc<Pending>, workers: usize) -> bool {
        if workers < 2 || self.queued.len() >= lod_history::LIMIT {
            return false;
        }
        self.queued.push_back(Arc::downgrade(p));
        p.lod_seen.queued();
        true
    }

    fn schedule(&mut self, requests: usize, base: u64) -> bool {
        if self.busy || self.queued.is_empty() || requests != 0 || base != 0 {
            return false;
        }
        self.busy = true;
        true
    }

    fn next(&mut self, requests: usize, base: u64) -> Option<Weak<Pending>> {
        // A draw may have arrived after the wakeup. Leave this item
        // untouched. The last ordinary completion will wake us again.
        if !self.busy || self.queued.is_empty() || requests != 0 || base != 0 {
            self.busy = false;
            return None;
        }
        self.queued.pop_front()
    }
}

static JOBS: OnceLock<Jobs> = OnceLock::new();

fn jobs() -> &'static Jobs {
    JOBS.get_or_init(|| {
        let (send, queue) = channel::<Option<Arc<Pending>>>();
        let queue = Arc::new(Mutex::new(queue));
        let mut workers = 0;
        for i in 0..2 {
            let queue = queue.clone();
            let spawned = std::thread::Builder::new().name(format!("victory-pipelines-mask-{i}")).spawn(move || {
                set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    match next {
                        Ok(Some(p)) => jobs().requested(&p),
                        Ok(None) => jobs().speculative(),
                        Err(_) => break,
                    }
                }
            });
            match spawned {
                Ok(_) => workers += 1,
                Err(e) => tracing::warn!(error = %e, "no worker for the variants of draws under a sample mask"),
            }
        }
        Jobs { send, requests: AtomicUsize::new(0), workers, hints: Mutex::default() }
    })
}

pub(in crate::pipeline) fn want_lod(p: &Arc<Pending>) {
    if !p.claim_lod() {
        return;
    }
    let jobs = jobs();
    jobs.requests.fetch_add(1, Ordering::SeqCst);
    if jobs.send.send(Some(p.clone())).is_err() {
        jobs.requests.fetch_sub(1, Ordering::SeqCst);
        p.lod_refused.store(true, Ordering::Relaxed);
    }
}

// Called by a regular background worker only after it has published the
// normal pipeline. Preset variants already have lod_asked set. In particular,
// this also admits depth-only pipelines, which have no pixel hash to select.
pub(super) fn consider(p: &Arc<Pending>) {
    if lod_history::has_prior() {
        consider_with(p, lod_history::claim);
    }
}

pub(in crate::pipeline) fn consider_with(p: &Arc<Pending>, claim: impl FnOnce(&str) -> bool) {
    if !p.lod_asked.load(Ordering::Relaxed)
        && !p.now.load(Ordering::Relaxed)
        && !p.screen
        && p.graphics.as_ref().is_some_and(|g| g.samples.Count <= 1)
        && p.metal.get().is_some_and(Option::is_some)
        && claim(&p.key)
    {
        let jobs = jobs();
        let admitted = jobs.hints.lock().unwrap_or_else(|e| e.into_inner()).offer(p, jobs.workers);
        if admitted {
            QUEUED.fetch_add(1, Ordering::Relaxed);
        } else {
            SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(in crate::pipeline) fn idle() {
    if let Some(jobs) = JOBS.get() && QUEUED.load(Ordering::Relaxed) != 0 {
        jobs.kick();
    }
}

impl Jobs {
    fn requested(&self, p: &Pending) {
        if !p.try_lod(false) {
            tracing::info!(shaders = ?p.shaders, "no variant for draws under a sample mask; they are drawn whole");
        }
        if self.requests.fetch_sub(1, Ordering::SeqCst) == 1 {
            idle();
        }
    }

    fn kick(&self) {
        let mut hints = self.hints.lock().unwrap_or_else(|e| e.into_inner());
        if hints.schedule(self.requests.load(Ordering::SeqCst), waiting()) && self.send.send(None).is_err() {
            hints.busy = false;
            SKIPPED.fetch_add(hints.queued.len() as u64, Ordering::Relaxed);
            hints.queued.clear();
        }
    }

    fn speculative(&self) {
        let next = {
            let mut hints = self.hints.lock().unwrap_or_else(|e| e.into_inner());
            hints.next(self.requests.load(Ordering::SeqCst), waiting())
        };
        let Some(next) = next else { return };
        let event = match next.upgrade() {
            None => &EXPIRED,
            Some(p) if !p.claim_lod() => &PROMOTED,
            Some(p) if p.try_lod(true) => &PREPARED,
            Some(_) => &FAILED,
        };
        event.fetch_add(1, Ordering::Relaxed);
        self.hints.lock().unwrap_or_else(|e| e.into_inner()).busy = false;
        self.kick();
    }
}

static QUEUED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static EXPIRED: AtomicU64 = AtomicU64::new(0);
static PROMOTED: AtomicU64 = AtomicU64::new(0);
static PREPARED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn log() {
    lod_history::log_first();
    let [queued, skipped, expired, promoted, prepared, failed] =
        [&QUEUED, &SKIPPED, &EXPIRED, &PROMOTED, &PREPARED, &FAILED].map(|n| n.load(Ordering::Relaxed));
    if queued + skipped != 0 {
        tracing::info!(queued, skipped, expired, promoted, prepared, failed,
            "VICTORY_METAL_LOD_HISTORY: cumulative background variants");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::sized_for_test;

    #[test]
    fn backlog_defers_work_even_if_it_arrives_after_the_wakeup() {
        let p = sized_for_test(&[8]);
        let mut hints = Hints::default();
        assert!(!hints.offer(&p, 1));
        assert!(hints.offer(&p, 2));
        assert!(!hints.schedule(1, 0));
        assert!(!hints.schedule(0, 10));
        for (requests, base) in [(1, 0), (0, 1)] {
            assert!(hints.schedule(0, 0));
            assert!(!hints.schedule(0, 0));
            assert!(hints.next(requests, base).is_none());
            assert_eq!(hints.queued.len(), 1);
        }
        assert!(hints.schedule(0, 0));
        let next = hints.next(0, 0).unwrap().upgrade().unwrap();
        assert!(Arc::ptr_eq(&next, &p));
        assert!(hints.offer(&p, 2));
        assert!(!hints.schedule(0, 0), "at most one outstanding");
    }

    #[test]
    fn queued_hint_yields_to_a_draw_and_never_retains_a_pipeline() {
        let p = sized_for_test(&[9]);
        let mut hints = Hints::default();
        assert!(hints.offer(&p, 2));
        assert_eq!(Arc::strong_count(&p), 1);
        assert!(hints.schedule(0, 0));
        assert!(p.claim_lod(), "a draw claims the queued variant");
        let next = hints.next(0, 0).unwrap().upgrade().unwrap();
        assert!(!next.claim_lod(), "a worker cannot claim the same variant");
        for _ in 0..lod_history::LIMIT {
            assert!(hints.offer(&p, 2));
        }
        assert!(!hints.offer(&p, 2));
        drop((p, next));
        assert!(hints.queued.iter().all(|weak| weak.upgrade().is_none()));
    }

    #[test]
    fn a_failed_speculation_leaves_one_ordinary_attempt() {
        let p = sized_for_test(&[10]); // No graphics state: fails before any GPU call.
        assert!(p.claim_lod());
        assert!(!p.try_lod(true));
        assert!(!p.lod_refused.load(Ordering::Relaxed));
        assert!(p.claim_lod());
        assert!(!p.try_lod(false));
        assert!(p.lod_refused.load(Ordering::Relaxed));
        assert!(!p.claim_lod());
    }
}
