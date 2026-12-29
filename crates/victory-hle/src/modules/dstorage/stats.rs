//! `VICTORY_DSTORAGE_STATS=1` (off by default): how far DirectStorage
//! lags, one info line every 5 s.
//!
//! A read's latency runs from the moment it is ours (the title's Submit, or
//! a half-full queue submitting itself) to the moment its worker is done:
//! the wait for a worker and staging space, then the read, inflate and
//! unpack. Reads into physical pages that wait for the title's Submit are
//! counted from that Submit. The title's own wait shows as its polls of a
//! status entry still pending (it polls in a `Sleep(1)` loop), and whole as
//! the time from its queueing a status entry to our writing it: the reads
//! before the entry (a batch) and whatever went ahead of them. Batches under
//! [`SMALL`] are told apart: a piece of map, a dictionary, a model.
//!
//! The cost when on: a hash map entry per read and a few integers, all
//! under the scheduler's lock it already holds; one sort per 5 s.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The switch, read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DSTORAGE_STATS").is_some_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_DSTORAGE_STATS=1: a DirectStorage lag line every 5 s");
        }
        on
    })
}

/// The title's polls of a status entry that was still pending.
static PENDING_POLLS: AtomicU64 = AtomicU64::new(0);

/// Second file reads begun in this reporting window, including cache
/// fallbacks. A declined retry or another look at a page list is no read.
static FILE_RETRIES: AtomicU64 = AtomicU64::new(0);

pub(super) fn file_retry() {
    if on() {
        FILE_RETRIES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Counts a poll that found the entry pending.
pub(super) fn pending_poll() {
    if on() {
        PENDING_POLLS.fetch_add(1, Ordering::Relaxed);
    }
}

/// A batch under this many bytes is a small one.
const SMALL: u64 = 1 << 20;

/// One 5-second window, kept in the scheduler's state.
#[derive(Default)]
pub(super) struct Stats {
    /// Reads that are ours and not finished: when they became ours, and
    /// their priority class (0 low, 1 normal, 2 high).
    open: HashMap<u64, (Instant, usize)>,
    /// Finished in the window, microseconds: from ours to done, by class;
    /// and the worker's own time.
    latency: [Vec<u32>; 3],
    run: Vec<u32>,
    /// Status entries written in the window, microseconds from queued to
    /// written: after small batches, and after others.
    entries: [Vec<u32>; 2],
    source_bytes: u64,
    written_bytes: u64,
    failed: u64,
    dropped: u64,
    /// The most reads waiting for a worker on one queue, seen as reads
    /// arrived.
    waiting_max: usize,
}

pub(super) fn micros(d: Duration) -> u32 {
    d.as_micros().min(u128::from(u32::MAX)) as u32
}

/// The nearest-rank `q` quantile of sorted `v`, in milliseconds.
fn quantile_ms(v: &[u32], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let rank = ((q * v.len() as f64).ceil() as usize).clamp(1, v.len());
    f64::from(v[rank - 1]) / 1000.0
}

/// What the scheduler adds to a line: its state at the moment.
pub(super) struct Now {
    pub waiting: usize,
    pub running: usize,
    pub held: usize,
    pub staged: u64,
    pub staging: u64,
    pub staging_waits: u64,
}

impl Stats {
    /// A read became ours.
    pub(super) fn submitted(&mut self, seq: u64, class: usize, waiting: usize) {
        self.open.insert(seq, (Instant::now(), class.min(2)));
        self.waiting_max = self.waiting_max.max(waiting);
    }

    /// A read's worker is done; `run`: the worker's own time.
    pub(super) fn finished(&mut self, seq: u64, run: Duration, source: u32, written: u32) {
        if let Some((at, class)) = self.open.remove(&seq) {
            self.latency[class].push(micros(at.elapsed()));
        }
        self.run.push(micros(run));
        self.source_bytes += u64::from(source);
        self.written_bytes += u64::from(written);
    }

    /// Status entries written: microseconds since they were queued, and the
    /// bytes of their batches.
    pub(super) fn written(&mut self, entries: impl Iterator<Item = (u32, u64)>) {
        for (took, batch) in entries {
            self.entries[usize::from(batch >= SMALL)].push(took);
        }
    }

    pub(super) fn failed(&mut self) {
        self.failed += 1;
    }

    /// Reads a closed queue dropped before they started.
    pub(super) fn dropped(&mut self, seqs: impl Iterator<Item = u64>) {
        for seq in seqs {
            if self.open.remove(&seq).is_some() {
                self.dropped += 1;
            }
        }
    }

    /// The line for a window of `elapsed`, and a fresh window (reads still
    /// open stay).
    pub(super) fn line(&mut self, elapsed: Duration, now: &Now) -> String {
        self.line_with_retries(elapsed, now, &FILE_RETRIES)
    }

    fn line_with_retries(&mut self, elapsed: Duration, now: &Now, retries: &AtomicU64) -> String {
        let secs = elapsed.as_secs_f64().max(1e-3);
        let oldest = self
            .open
            .values()
            .map(|(at, _)| at.elapsed())
            .max()
            .unwrap_or_default();
        let mut all: Vec<u32> = self.latency.iter().flatten().copied().collect();
        all.sort_unstable();
        for v in &mut self.latency {
            v.sort_unstable();
        }
        self.run.sort_unstable();
        let entries = self.entries.each_mut().map(|v| {
            v.sort_unstable();
            format!("{} {:.1}/{:.1}/{:.1}", v.len(), quantile_ms(v, 0.5), quantile_ms(v, 0.95), quantile_ms(v, 1.0))
        });
        let by_class = |c: usize| {
            let v = &self.latency[c];
            format!(
                "{} {:.1}/{:.1}",
                v.len(),
                quantile_ms(v, 0.95),
                quantile_ms(v, 1.0)
            )
        };
        let polls = PENDING_POLLS.swap(0, Ordering::Relaxed);
        let retried = retries.swap(0, Ordering::Relaxed);
        let label = if retried == 0 { "no retries" } else { "file reads" };
        let line = format!(
            "dstorage lag ({secs:.1} s): reads {} ({:.0}/s), in {:.1} MB/s, out {:.1} MB/s; \
             latency ms p50 {:.1} p95 {:.1} max {:.1}; by class (low, normal, high: n p95/max) {} | {} | {}; \
             worker ms p50 {:.2} p95 {:.2} max {:.1}; waiting {} (most on one queue {}), running {}, held for Submit {}, \
             oldest open {:.0} ms; staging {:.1}/{:.0} MiB, waits for staging {}; failed {}, dropped {}, retried {retried} \
             ({label}); title polls of a pending status {:.0}/s; status entries ms from queued to written (n p50/p95/max): \
             after batches under 1 MiB {}, after others {}",
            all.len(),
            all.len() as f64 / secs,
            self.source_bytes as f64 / secs / 1e6,
            self.written_bytes as f64 / secs / 1e6,
            quantile_ms(&all, 0.5),
            quantile_ms(&all, 0.95),
            quantile_ms(&all, 1.0),
            by_class(0),
            by_class(1),
            by_class(2),
            quantile_ms(&self.run, 0.5),
            quantile_ms(&self.run, 0.95),
            quantile_ms(&self.run, 1.0),
            now.waiting,
            self.waiting_max,
            now.running,
            now.held,
            oldest.as_secs_f64() * 1000.0,
            now.staged as f64 / f64::from(1 << 20),
            now.staging as f64 / f64::from(1 << 20),
            now.staging_waits,
            self.failed,
            self.dropped,
            polls as f64 / secs,
            entries[0],
            entries[1],
        );
        let open = std::mem::take(&mut self.open);
        *self = Stats {
            open,
            ..Stats::default()
        };
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_are_nearest_rank() {
        let v: Vec<u32> = (1..=100).map(|i| i * 1000).collect();
        assert_eq!(quantile_ms(&v, 0.5), 50.0);
        assert_eq!(quantile_ms(&v, 0.95), 95.0);
        assert_eq!(quantile_ms(&v, 1.0), 100.0);
        assert_eq!(quantile_ms(&[], 0.95), 0.0);
        assert_eq!(quantile_ms(&[7000], 0.5), 7.0);
    }

    #[test]
    fn file_retries_are_reported_once_per_window() {
        let mut stats = Stats::default();
        let now = Now { waiting: 0, running: 0, held: 0, staged: 0, staging: 0, staging_waits: 0 };
        let retries = AtomicU64::new(3);
        let mut line = || stats.line_with_retries(Duration::from_secs(5), &now, &retries);
        assert!(line().contains("failed 0, dropped 0, retried 3 (file reads); title polls"));
        assert!(line().contains("failed 0, dropped 0, retried 0 (no retries); title polls"));
        retries.fetch_add(1, Ordering::Relaxed);
        assert!(line().contains("retried 1 (file reads); title polls"));
    }

    #[test]
    fn a_window_counts_finished_reads_and_keeps_open_ones() {
        let mut s = Stats::default();
        s.submitted(1, 2, 3);
        s.submitted(2, 0, 5);
        s.submitted(3, 1, 1);
        s.finished(1, Duration::from_millis(2), 100, 400);
        s.dropped([2, 99].into_iter());
        s.failed();
        s.written([(3000, 100), (9000, 4096), (700_000, 2 << 20)].into_iter());
        let now = Now {
            waiting: 0,
            running: 1,
            held: 0,
            staged: 0,
            staging: 32 << 20,
            staging_waits: 0,
        };
        let line = s.line(Duration::from_secs(5), &now);
        assert!(line.contains("reads 1 "), "{line}");
        assert!(line.contains("(most on one queue 5)"), "{line}");
        assert!(line.contains("failed 1, dropped 1"), "{line}");
        assert!(line.ends_with("under 1 MiB 2 3.0/9.0/9.0, after others 1 700.0/700.0/700.0"), "{line}");
        assert!(s.entries.iter().all(Vec::is_empty));
        assert!(
            line.contains("| 1 "),
            "the high class holds the one read: {line}"
        );
        // Read 3 is still open into the next window; the rest starts over.
        assert_eq!(s.open.len(), 1);
        assert!(s.latency.iter().all(Vec::is_empty) && s.run.is_empty());
        assert_eq!((s.failed, s.dropped, s.waiting_max), (0, 0, 0));
    }
}
