//! The waiting a title frame allows for pipelines still being made
//! (`super::make`), kept for all the frame's threads together.
//!
//! What counts is the time during which at least one thread waits: the
//! title records a frame on several threads, and those waiting side by side
//! hold the frame up once, not once each. A wait is charged from the moment
//! it begins, so a thread that comes while another waits is given what is
//! left of that wait and both end together. (Before, each read the time
//! waits had ended with and added its own when it was over: threads that
//! came while one waited each took the whole allowance, and a frame with a
//! pipeline that was not made in time waited the allowance once a thread,
//! 102 ms a frame at 50 on the M1 Max, 9 December.)
//!
//! Plain std; the clock is the caller's, so its tests need no sleeping.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One frame's waiting.
struct Frame {
    frame: u64,
    /// The waiting that is over.
    spent: Duration,
    /// The threads waiting now, and since when at least one has been.
    waiters: u32,
    since: Option<Instant>,
    // Timestamps are sampled before the mutex. The final thread to leave
    // may have woken first. Never move a span end back or count it twice.
    latest: Option<Instant>,
}

/// The frame's waiting so far, for every thread that waits in it.
pub(super) struct FrameWait(Mutex<Frame>);

impl FrameWait {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(Frame { frame: u64::MAX, spent: Duration::ZERO, waiters: 0, since: None, latest: None }))
    }

    /// A thread is about to wait in frame `frame` at `now`, where a frame
    /// may wait `allowed` in all: how long it may wait, `None` if nothing is
    /// left. A wait that is given must be ended with [`FrameWait::leave`].
    #[cfg(test)]
    pub(super) fn enter(&self, frame: u64, now: Instant, allowed: Duration) -> Option<Duration> {
        self.enter_current(frame, now, allowed).map(|(_, left)| left)
    }

    /// A caller arriving with an older frame can share the time still
    /// left on the current one. Return the frame to pass to leave.
    pub(super) fn enter_current(&self, frame: u64, now: Instant, allowed: Duration) -> Option<(u64, Duration)> {
        self.enter_if(frame, now, allowed, |f, left| Some((f, left)))
    }

    // Join the pipeline and frame allowance together, always in that
    // order. Neither account is charged if either budget ran out.
    pub(super) fn enter_if<T>(
        &self, frame: u64, now: Instant, allowed: Duration,
        admit: impl FnOnce(u64, Duration) -> Option<T>,
    ) -> Option<T> {
        let mut f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // The counter is monotone. A caller preempted before taking this
        // lock must not replace a newer frame and renew its allowance.
        let frame = if f.frame == u64::MAX { frame } else { frame.max(f.frame) };
        if f.frame != frame {
            // (Threads still waiting in the frame before leave without being counted.)
            *f = Frame { frame, spent: Duration::ZERO, waiters: 0, since: None, latest: None };
        }
        let now = f.latest.map_or(now, |last| last.max(now));
        let running = f.since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        let left = allowed.saturating_sub(f.spent.saturating_add(running));
        if left.is_zero() {
            return None;
        }
        let entry = admit(frame, left)?;
        if f.waiters == 0 {
            f.since = Some(now);
        }
        f.latest = Some(now);
        f.waiters += 1;
        Some(entry)
    }

    pub(super) fn elapsed(&self, now: Instant) -> Duration {
        let f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = f.latest.map_or(now, |last| last.max(now));
        f.spent.saturating_add(f.since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t)))
    }

    /// The wait [`FrameWait::enter_current`] gave in frame `frame` ends at `now`.
    /// With the last thread waiting, the time the frame was held up since
    /// the first of them began (for the frame line); `None` while another
    /// still waits, or once a later frame has begun.
    pub(super) fn leave(&self, frame: u64, now: Instant) -> Option<Duration> {
        let mut f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if f.frame != frame || f.waiters == 0 {
            return None;
        }
        let now = f.latest.map_or(now, |last| last.max(now));
        f.latest = Some(now);
        f.waiters -= 1;
        if f.waiters > 0 {
            return None;
        }
        let held = f.since.take().map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        f.spent = f.spent.saturating_add(held);
        Some(held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn late_final_leave_cannot_refund_the_longer_wait() {
        let (w, t) = (FrameWait::new(), Instant::now());
        assert_eq!(w.enter(0, t + 37 * MS, 50 * MS), Some(50 * MS));
        assert_eq!(w.enter(0, t + 48 * MS, 50 * MS), Some(39 * MS));
        assert_eq!(w.leave(0, t + 87 * MS), None);
        assert_eq!(w.elapsed(t + 50 * MS), 50 * MS);
        assert_eq!(w.enter(0, t + 51 * MS, 50 * MS), None);
        assert_eq!(w.leave(0, t + 50 * MS), Some(50 * MS));
        assert_eq!(w.enter(0, t + 90 * MS, 50 * MS), None);
    }

    #[test]
    fn late_arrival_does_not_reopen_the_next_frames_budget() {
        let (w, t) = (FrameWait::new(), Instant::now());
        assert_eq!(w.enter(7, t, 50 * MS), Some(50 * MS));
        assert_eq!(w.enter(8, t + MS, 50 * MS), Some(50 * MS));
        let (live, left) = w.enter_current(7, t + 47 * MS, 50 * MS).unwrap();
        assert_eq!((live, left), (8, 4 * MS));
        assert_eq!(w.leave(live, t + 48 * MS), None);
        assert_eq!(w.leave(7, t + 48 * MS), None);
        assert_eq!(w.enter(8, t + 49 * MS, 50 * MS), Some(2 * MS));
        assert_eq!(w.leave(8, t + 50 * MS), None);
        assert_eq!(w.leave(8, t + 51 * MS), Some(50 * MS));
        assert_eq!(w.enter_current(7, t + 52 * MS, 50 * MS), None);
    }

    /// Waits one after another on one thread: each gets what the ones
    /// before left, and the next frame the whole allowance again.
    #[test]
    fn waits_in_turn_share_the_frames_allowance() {
        let (wait, t) = (FrameWait::new(), Instant::now());
        assert_eq!(wait.enter(3, t, 50 * MS), Some(50 * MS));
        assert_eq!(wait.leave(3, t + 20 * MS), Some(20 * MS));
        assert_eq!(wait.enter(3, t + 25 * MS, 50 * MS), Some(30 * MS), "the time between waits is not waiting");
        assert_eq!(wait.leave(3, t + 55 * MS), Some(30 * MS));
        assert_eq!(wait.enter(3, t + 56 * MS, 50 * MS), None, "used up");
        assert_eq!(wait.enter(4, t + 57 * MS, 50 * MS), Some(50 * MS), "a frame of its own");
        assert_eq!(wait.leave(4, t + 58 * MS), Some(MS));
        assert_eq!(wait.enter(4, t + 60 * MS, Duration::ZERO), None, "no waiting allowed");
    }

    /// Threads that wait side by side end together, and the frame is held
    /// up the allowance once (each took the whole of it before).
    #[test]
    fn threads_waiting_together_take_one_allowance() {
        let (wait, t) = (FrameWait::new(), Instant::now());
        assert_eq!(wait.enter(7, t, 50 * MS), Some(50 * MS));
        assert_eq!(wait.enter(7, t, 50 * MS), Some(50 * MS), "at the same moment: the same end");
        assert_eq!(wait.enter(7, t + 40 * MS, 50 * MS), Some(10 * MS), "the wait under way is counted already");
        assert_eq!(wait.leave(7, t + 50 * MS), None);
        assert_eq!(wait.leave(7, t + 50 * MS), None);
        assert_eq!(wait.enter(7, t + 50 * MS, 50 * MS), None, "none left while the last one still waits");
        assert_eq!(wait.leave(7, t + 51 * MS), Some(51 * MS), "the whole span, once");
        assert_eq!(wait.enter(7, t + 60 * MS, 50 * MS), None);
    }

    /// A thread that leaves after the next frame began changes nothing in it.
    #[test]
    fn a_wait_that_outlives_its_frame_is_not_counted_in_the_next() {
        let (wait, t) = (FrameWait::new(), Instant::now());
        assert_eq!(wait.enter(1, t, 50 * MS), Some(50 * MS));
        assert_eq!(wait.enter(2, t + 10 * MS, 50 * MS), Some(50 * MS));
        assert_eq!(wait.leave(1, t + 30 * MS), None);
        assert_eq!(wait.enter(2, t + 30 * MS, 50 * MS), Some(30 * MS), "frame 2's own wait runs on");
        assert_eq!(wait.leave(2, t + 40 * MS), None);
        assert_eq!(wait.leave(2, t + 45 * MS), Some(35 * MS));
        assert_eq!(wait.leave(2, t + 46 * MS), None, "nobody waits");
    }
}
