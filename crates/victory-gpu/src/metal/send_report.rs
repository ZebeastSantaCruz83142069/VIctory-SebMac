//! mac (`VICTORY_METAL_SEND_REPORT=1`, log only; off by default): how long
//! the GPU had nothing of ours to run while a submission of the title's was
//! being prepared.
//!
//! `queue::execute` prepares a submission on the title's thread before any
//! of its command buffers goes to the submit worker: the heaps' sync, the
//! viewed textures' uploads, the completions, then the pump that cuts the
//! lists' segments into chunks. Sending the first lists of a large
//! submission while the rest is still being prepared (vodka-macos e64c6ae,
//! `larp-gpu/src/host/sendprep.rs`) can only win back time in which the GPU
//! stands idle during that preparation. This counts it, changing nothing:
//!
//! - a submission is *idle at its start* when everything enqueued before it
//!   has already run on the GPU (`queue::token_finished`): the GPU then has
//!   nothing of ours for the whole preparation, a lower bound;
//! - *idle at its end* when that holds just before the pump: the GPU ran dry
//!   at some point of the preparation, so the whole preparation is an upper
//!   bound of what it stood idle for.
//!
//! A line every 5 s, per frame: submissions, those idle at the start and at
//! the end, the preparation's time for all, and for the idle ones split
//! into heap sync, uploads and the rest.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Whether the report is on (read once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_SEND_REPORT");
        if on {
            tracing::info!(
                "VICTORY_METAL_SEND_REPORT=1: the time the GPU had nothing to run while a submission was prepared, a line every 5 s (counts only)"
            );
        }
        on
    })
}

/// What a window of the report has counted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) submissions: u64,
    pub(crate) idle_start: u64,
    pub(crate) idle_end: u64,
    /// Preparation time of all submissions (ns).
    pub(crate) all_ns: u64,
    /// Of those idle at the start: all of it, its heap sync, its uploads.
    pub(crate) start_ns: [u64; 3],
    /// Of those idle at the end: the same.
    pub(crate) end_ns: [u64; 3],
}

impl Counts {
    /// Adds one submission's preparation: `parts` its heap sync, uploads and
    /// whole time.
    pub(crate) fn add(&mut self, idle_start: bool, idle_end: bool, sync: Duration, upload: Duration, whole: Duration) {
        let parts = [whole, sync, upload].map(|d| d.as_nanos() as u64);
        self.submissions += 1;
        self.all_ns += parts[0];
        if idle_start {
            self.idle_start += 1;
            for (sum, part) in self.start_ns.iter_mut().zip(parts) {
                *sum += part;
            }
        }
        if idle_end {
            self.idle_end += 1;
            for (sum, part) in self.end_ns.iter_mut().zip(parts) {
                *sum += part;
            }
        }
    }

    /// The window's line for `frames` frames.
    pub(crate) fn line(&self, frames: u64) -> String {
        let f = frames.max(1) as f64;
        let ms = |ns: u64| ns as f64 / 1e6 / f;
        let rest = |p: &[u64; 3]| p[0].saturating_sub(p[1] + p[2]);
        format!(
            "send report (5 s, {frames} frames; per frame): submissions {:.1}, preparation {:.2} ms; GPU idle at the start of {:.1}: {:.2} ms (heap sync {:.2}, uploads {:.2}, rest {:.2}); idle at the end of {:.1}: {:.2} ms (heap sync {:.2}, uploads {:.2}, rest {:.2})",
            self.submissions as f64 / f,
            ms(self.all_ns),
            self.idle_start as f64 / f,
            ms(self.start_ns[0]),
            ms(self.start_ns[1]),
            ms(self.start_ns[2]),
            ms(rest(&self.start_ns)),
            self.idle_end as f64 / f,
            ms(self.end_ns[0]),
            ms(self.end_ns[1]),
            ms(self.end_ns[2]),
            ms(rest(&self.end_ns)),
        )
    }
}

static WINDOW: Mutex<Option<(Instant, u64, Counts)>> = Mutex::new(None);
/// Submissions being prepared at once (the title submits from more than one
/// thread): counted, since their times overlap.
static OVERLAPPED: AtomicU64 = AtomicU64::new(0);
static OPEN: AtomicU64 = AtomicU64::new(0);

/// One submission's preparation being timed.
pub(crate) struct Timing {
    start: Instant,
    idle_start: bool,
    sync: Duration,
    upload: Duration,
    mark: Instant,
}

/// Begins timing a submission, if the report is on; `idle` says whether the
/// GPU has nothing of ours to run now.
pub(crate) fn begin(idle: impl FnOnce() -> bool) -> Option<Timing> {
    if !on() {
        return None;
    }
    if OPEN.fetch_add(1, Relaxed) > 0 {
        OVERLAPPED.fetch_add(1, Relaxed);
    }
    let now = Instant::now();
    Some(Timing { start: now, idle_start: idle(), sync: Duration::ZERO, upload: Duration::ZERO, mark: now })
}

impl Timing {
    /// The heap sync has ended.
    pub(crate) fn synced(&mut self) {
        let now = Instant::now();
        self.sync = now - self.mark;
        self.mark = now;
    }

    /// The viewed textures' uploads have ended.
    pub(crate) fn uploaded(&mut self) {
        let now = Instant::now();
        self.upload = now - self.mark;
        self.mark = now;
    }

    /// The preparation has ended (right before the pump); `idle` says
    /// whether the GPU has nothing of ours to run now.
    pub(crate) fn done(self, idle: impl FnOnce() -> bool) {
        let whole = self.start.elapsed();
        let idle_end = idle();
        OPEN.fetch_sub(1, Relaxed);
        let frame = crate::frame::current();
        let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let (since, first, counts) = window.get_or_insert_with(|| (Instant::now(), frame, Counts::default()));
        counts.add(self.idle_start, idle_end, self.sync, self.upload, whole);
        if since.elapsed() >= Duration::from_secs(5) {
            let frames = frame.saturating_sub(*first);
            tracing::info!("{}; prepared while another was: {}", counts.line(frames), OVERLAPPED.swap(0, Relaxed));
            *window = Some((Instant::now(), frame, Counts::default()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_counts_idle_submissions_and_their_parts() {
        let ms = Duration::from_millis;
        let mut c = Counts::default();
        // Busy all through, idle all through, and one the GPU ran dry in.
        c.add(false, false, ms(2), ms(1), ms(4));
        c.add(true, true, ms(3), ms(2), ms(6));
        c.add(false, true, ms(1), ms(0), ms(2));
        assert_eq!((c.submissions, c.idle_start, c.idle_end), (3, 1, 2));
        assert_eq!(c.all_ns, 12_000_000);
        assert_eq!(c.start_ns, [6_000_000, 3_000_000, 2_000_000]);
        assert_eq!(c.end_ns, [8_000_000, 4_000_000, 2_000_000]);
        let line = c.line(2);
        assert!(line.starts_with("send report (5 s, 2 frames; per frame): submissions 1.5, preparation 6.00 ms; "), "{line}");
        assert!(line.contains("GPU idle at the start of 0.5: 3.00 ms (heap sync 1.50, uploads 1.00, rest 0.50)"), "{line}");
        assert!(line.ends_with("idle at the end of 1.0: 4.00 ms (heap sync 2.00, uploads 1.00, rest 1.00)"), "{line}");
        // No frame yet: counted as one.
        assert!(Counts::default().line(0).contains("submissions 0.0"));
    }
}
