//! mac: `VICTORY_FRAME_LATE=1` (off by default, Metal): where the GPU is the
//! limit, the title begins its next frame later, so that a picture is shown
//! sooner after the controls it was made from were read.
//!
//! The title polls a frame's origin with no time-out ([`crate::frame`]): it
//! begins the next one as soon as the last has left its hands and runs up to
//! a picture ahead of the GPU, where its work then waits (27 December 2026,
//! 62 ms a picture: 80 ms from the hand-over of a picture to the end of its
//! work on the GPU). Held back by as much as that work waits, less what
//! keeps the GPU busy through an uneven frame, the same pictures come as
//! often, from newer controls.
//!
//! A frame's slack is the least time, of all its submissions, by which one
//! was there before the GPU had finished the work ahead of it; below 0 the
//! GPU had nothing to do. The hold follows it: up slowly while the slack is
//! more than is needed, down at once when it is less. Where the processor is
//! the limit the slack is small, and nothing is held.
//!
//! `VICTORY_FRAME_LATE=log` holds nothing and only writes the line, every
//! 5 s: from the origin to a frame's first submission, to its present and to
//! the end of its work on the GPU, and the slack. A number of milliseconds
//! (`14`) is the least slack to keep (10). With `VICTORY_METAL_AB=late` the
//! frames of every other 64 are held (B), and each half has its numbers.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const MS: i64 = 1_000_000;
/// Frames kept, by their token: more than the title can have under way.
const SLOTS: usize = 32;
/// The slack to keep through an even drive.
const KEEP: i64 = 10 * MS;
/// The longest hold.
const MOST: i64 = 45 * MS;

#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Off,
    Log,
    Hold(i64),
}

fn how_of(value: Option<&str>) -> How {
    match value.map(str::trim) {
        Some("1") => How::Hold(KEEP),
        Some("log") => How::Log,
        Some(ms) => match ms.parse::<f64>() {
            Ok(ms) if (2.0..=40.0).contains(&ms) => How::Hold((ms * MS as f64) as i64),
            _ => How::Off,
        },
        None => How::Off,
    }
}

/// The switch, and whether only half B is held.
fn how() -> (How, bool) {
    static HOW: OnceLock<(How, bool)> = OnceLock::new();
    *HOW.get_or_init(|| {
        let how = how_of(std::env::var("VICTORY_FRAME_LATE").ok().as_deref());
        let halves = std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "late");
        match how {
            How::Off => {}
            How::Log => tracing::info!("VICTORY_FRAME_LATE=log: from a frame's origin to the end of its work on the GPU, a line every 5 s; nothing is held"),
            How::Hold(keep) => tracing::info!(halves, keep_ms = keep / MS, "VICTORY_FRAME_LATE: the title's next frame begins later where its work would wait for the GPU"),
        }
        (how, halves)
    })
}

fn on() -> bool {
    how().0 != How::Off
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Frame {
    token: u64,
    /// Whether it was one of those held back (half B).
    held: bool,
    origin: i64,
    /// Its first submission and its present (0: not yet).
    first: i64,
    present: i64,
    /// Its last serial on the GPU's queue.
    last: u64,
    slack: Option<i64>,
}

/// A submission the GPU had other work before: what that ends with, when the
/// submission was there, and its frame.
struct Waits {
    before: u64,
    at: i64,
    token: u64,
}

/// What came of a half's frames since the last line, in ns.
#[derive(Default)]
struct Half {
    first: Vec<i64>,
    present: Vec<i64>,
    end: Vec<i64>,
    slack: Vec<i64>,
    hold: Vec<i64>,
}

fn share(of: &mut [i64], part: f64) -> f64 {
    if of.is_empty() {
        return 0.0;
    }
    of.sort_unstable();
    of[((of.len() - 1) as f64 * part).round() as usize] as f64 / MS as f64
}

impl Half {
    fn text(&mut self) -> String {
        let empty = self.slack.iter().filter(|&&s| s < 0);
        let (idle, idle_ms) = (empty.clone().count(), empty.map(|s| -s).sum::<i64>() as f64 / MS as f64);
        format!(
            "frames {}, to the first submission {:.1}, to the present {:.1}, to the end on the GPU {:.1} (90 % {:.1}), slack {:.1} (10 % {:.1}), held {:.1}, the GPU without work {idle} times {idle_ms:.1}",
            self.end.len(),
            share(&mut self.first, 0.5),
            share(&mut self.present, 0.5),
            share(&mut self.end, 0.5),
            share(&mut self.end, 0.9),
            share(&mut self.slack, 0.5),
            share(&mut self.slack, 0.1),
            share(&mut self.hold, 0.5),
        )
    }
}

#[derive(Default)]
struct Late {
    frames: [Frame; SLOTS],
    waits: VecDeque<Waits>,
    /// The last serial the GPU finished, and when.
    finished: u64,
    finished_at: i64,
    keep: i64,
    /// What the next origin is held by, the slack's mean and its mean
    /// distance from it.
    hold: f64,
    mean: f64,
    spread: f64,
    /// The frame's mean time, from one origin to the next.
    frame: f64,
    last_origin: i64,
    settled_at: i64,
    said_at: i64,
    halves: [Half; 2],
}

impl Late {
    fn frame(&mut self, token: u64) -> Option<&mut Frame> {
        let f = &mut self.frames[token as usize % SLOTS];
        (token != 0 && f.token == token).then_some(f)
    }

    /// What to hold the frame by that would begin at `now`: nothing after a
    /// pause, or while nothing has come of the frames before it.
    fn holds(&self, now: i64) -> i64 {
        if self.last_origin == 0 || now - self.last_origin > 250 * MS || now - self.settled_at > 500 * MS {
            return 0;
        }
        (self.hold as i64).clamp(0, MOST).min((self.frame * 0.6) as i64)
    }

    /// Frame `token` begins, `hold` after the title asked for it.
    fn begins(&mut self, token: u64, now: i64, hold: i64, held: bool) {
        if self.last_origin != 0 {
            let took = ((now - self.last_origin) as f64).min(250.0 * MS as f64);
            self.frame += (took - self.frame) * if self.frame == 0.0 { 1.0 } else { 0.1 };
        }
        self.last_origin = now;
        self.frames[token as usize % SLOTS] = Frame { token, held, origin: now, ..Frame::default() };
        self.halves[usize::from(held)].hold.push(hold);
    }

    fn submits(&mut self, token: u64, now: i64) {
        if let Some(f) = self.frame(token)
            && f.first == 0
        {
            f.first = now;
        }
    }

    /// A present of frame `token`; one that does not say its frame (0) is of
    /// the oldest that has work under way.
    fn presents(&mut self, token: u64, now: i64) {
        let told = if token != 0 {
            token
        } else {
            self.frames.iter().filter(|f| f.first != 0 && f.present == 0).map(|f| f.token).min().unwrap_or(0)
        };
        if let Some(f) = self.frame(told)
            && f.present == 0
        {
            f.present = now;
        }
    }

    fn slack(&mut self, token: u64, slack: i64) {
        if let Some(f) = self.frame(token) {
            f.slack = Some(f.slack.map_or(slack, |s| s.min(slack)));
        }
    }

    /// Work of frame `token` went to the GPU as `serial`, which had finished
    /// `finished` then.
    fn commits(&mut self, token: u64, serial: u64, finished: u64, now: i64) {
        self.finishes(finished, now);
        let Some(f) = self.frame(token) else { return };
        f.last = f.last.max(serial);
        let before = serial.saturating_sub(1);
        if self.finished >= before {
            let idle = if self.finished_at == 0 { 0 } else { now - self.finished_at };
            self.slack(token, -idle);
        } else {
            self.waits.push_back(Waits { before, at: now, token });
        }
    }

    /// The GPU has finished every serial up to `finished`: the frames that
    /// are done with it.
    fn finishes(&mut self, finished: u64, now: i64) {
        if finished <= self.finished {
            return;
        }
        (self.finished, self.finished_at) = (finished, now);
        while self.waits.front().is_some_and(|w| w.before <= finished) {
            let w = self.waits.pop_front().unwrap();
            self.slack(w.token, now - w.at);
        }
        for i in 0..SLOTS {
            let f = self.frames[i];
            if f.token != 0 && f.present != 0 && f.last != 0 && f.last <= finished {
                self.frames[i] = Frame::default();
                self.settles(f, now);
            }
        }
    }

    fn settles(&mut self, f: Frame, now: i64) {
        let Some(slack) = f.slack else { return };
        let half = &mut self.halves[usize::from(f.held)];
        half.first.push(if f.first == 0 { 0 } else { f.first - f.origin });
        half.present.push(f.present - f.origin);
        half.end.push(now - f.origin);
        half.slack.push(slack);
        self.settled_at = now;
        // (Those of half A say nothing about the hold.)
        if !f.held {
            return;
        }
        let s = slack.clamp(-60 * MS, 90 * MS) as f64;
        self.spread += ((s - self.mean).abs() - self.spread) * 0.08;
        self.mean += (s - self.mean) * 0.08;
        let over = s - self.keep as f64 - 1.25 * self.spread;
        // A picture's slack is known two or three pictures after its hold
        // was chosen: up by a small part of what is over, so that it does
        // not swing; down by most of what is missing.
        self.hold += if over > 0.0 { 0.12 * over.min(25.0 * MS as f64) } else { 0.5 * over };
        self.hold = self.hold.clamp(0.0, MOST as f64);
    }

    /// The halves' text, if a line is due.
    fn says(&mut self, now: i64) -> Option<[String; 2]> {
        if self.said_at == 0 {
            self.said_at = now;
        }
        if now - self.said_at < 5_000 * MS {
            return None;
        }
        self.said_at = now;
        Some(std::mem::take(&mut self.halves).map(|mut h| h.text()))
    }
}

fn now() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as i64 + 1
}

fn state() -> MutexGuard<'static, Late> {
    static STATE: OnceLock<Mutex<Late>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            let keep = if let How::Hold(keep) = how().0 { keep } else { KEEP };
            Mutex::new(Late { keep, spread: 8.0 * MS as f64, mean: 20.0 * MS as f64, ..Late::default() })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The title's frame `token` begins: held first, if it is to be.
pub(crate) fn begin(token: u64) {
    if !on() {
        return;
    }
    let (how, halves) = how();
    let held = matches!(how, How::Hold(_)) && (!halves || crate::frame::half_b(token));
    let hold = if held { state().holds(now()) } else { 0 };
    if hold > 0 {
        crate::frame::rest(Duration::from_nanos(hold as u64), true);
    }
    let mut s = state();
    let at = now();
    s.begins(token, at, hold, held);
    let line = s.says(at);
    drop(s);
    if let Some([a, b]) = line {
        tracing::info!("frame late (5 s, medians in ms from the frame's origin; halves {halves}): not held: {a}; held: {b}");
    }
}

thread_local! {
    /// The frame this thread's submission says it is of (0: none said).
    static SUBMITTING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A submission of frame `token` runs `run`.
pub(crate) fn submitting(token: u64, run: impl FnOnce()) {
    if !on() {
        return run();
    }
    let token = if token == 0 { crate::frame::current() } else { token };
    state().submits(token, now());
    let before = SUBMITTING.replace(token);
    run();
    SUBMITTING.set(before);
}

/// The frame of the submission that runs on this thread, if it said one.
pub(crate) fn frame_here() -> u64 {
    SUBMITTING.get()
}

/// Work of frame `token` went to the GPU's queue as `serial`; `finished`: the
/// last the GPU had done just before.
pub(crate) fn committed(token: u64, serial: u64, finished: u64) {
    if token != 0 && on() {
        state().commits(token, serial, finished, now());
    }
}

/// The GPU has finished every serial up to `finished`.
pub(crate) fn finished(finished: u64) {
    if on() {
        state().finishes(finished, now());
    }
}

/// The title presents frame `token`.
pub(crate) fn presented(token: u64) {
    if on() {
        state().presents(token, now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_a_word_or_a_time() {
        assert_eq!(how_of(None), How::Off);
        assert_eq!(how_of(Some("0")), How::Off);
        assert_eq!(how_of(Some("x")), How::Off);
        assert_eq!(how_of(Some("log")), How::Log);
        assert_eq!(how_of(Some("1")), How::Hold(10 * MS));
        assert_eq!(how_of(Some(" 14.5 ")), How::Hold(14_500_000));
        assert_eq!(how_of(Some("400")), How::Off);
    }

    #[test]
    fn slack_is_the_least_by_which_a_frames_work_came_early() {
        let mut l = Late { keep: KEEP, ..Late::default() };
        l.begins(1, 10 * MS, 0, true);
        l.submits(1, 12 * MS);
        // Two pieces of work, behind serial 4 and 5; the GPU finishes them at 40 and 45.
        l.commits(1, 5, 3, 15 * MS);
        l.commits(1, 6, 3, 30 * MS);
        l.presents(1, 32 * MS);
        l.finishes(4, 40 * MS);
        assert_eq!(l.frame(1).unwrap().slack, Some(25 * MS));
        l.finishes(5, 45 * MS);
        assert_eq!(l.frame(1).unwrap().slack, Some(15 * MS));
        assert!(l.halves[1].end.is_empty(), "its own work is not done");
        l.finishes(6, 70 * MS);
        assert_eq!((l.halves[1].end[0], l.halves[1].slack[0], l.halves[1].first[0]), (60 * MS, 15 * MS, 2 * MS));
        assert!(l.frame(1).is_none());
        // The next one comes 8 ms after the GPU ran dry.
        l.begins(2, 71 * MS, 0, true);
        l.commits(2, 7, 6, 78 * MS);
        assert_eq!(l.frame(2).unwrap().slack, Some(-8 * MS));
        // A present without its frame's token is of the oldest frame that has work under way.
        l.begins(3, 90 * MS, 0, true);
        l.presents(0, 91 * MS);
        assert_eq!((l.frame(2).unwrap().present, l.frame(3).unwrap().present), (0, 0), "neither has submitted yet");
        l.submits(3, 92 * MS);
        l.submits(2, 93 * MS);
        l.presents(0, 94 * MS);
        l.presents(0, 95 * MS);
        l.presents(0, 96 * MS);
        assert_eq!((l.frame(2).unwrap().present, l.frame(3).unwrap().present), (94 * MS, 95 * MS));
        // Work of a frame not known, or told of late, changes nothing.
        l.commits(9, 8, 6, 79 * MS);
        l.finishes(3, 80 * MS);
        assert_eq!((l.finished, l.finished_at), (6, 70 * MS));
    }

    /// A title that runs ahead of the GPU by one picture, as the real one:
    /// it begins a frame once the last is presented and the one two before is
    /// done. The hold takes away most of the wait, and the GPU stays busy.
    #[test]
    fn the_hold_takes_the_wait_and_leaves_the_gpu_busy() {
        fn drive(hold: bool, gpu_ms: f64, uneven: f64) -> (f64, f64, i64) {
            let mut l = Late { keep: KEEP, spread: 8.0 * MS as f64, mean: 20.0 * MS as f64, ..Late::default() };
            let ms = |t: f64| (t * MS as f64) as i64;
            let (mut free, mut t, mut serial) = (0.0f64, 1.0f64, 1u64);
            let mut done: Vec<(u64, f64)> = vec![(1, 0.5)];
            let (mut ages, mut idle, n) = (Vec::new(), 0.0, 600u64);
            let mut seed = 7u64;
            let mut last_done = [0.0f64; 3];
            for token in 1..=n {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let luck = (seed >> 33) as f64 / (1u64 << 31) as f64;
                let tell = |l: &mut Late, upto: f64, done: &mut Vec<(u64, f64)>| {
                    while done.first().is_some_and(|d| d.1 <= upto) {
                        let d = done.remove(0);
                        l.finishes(d.0, ms(d.1));
                    }
                };
                // The title waits for the frame two before to be done.
                t = t.max(last_done[1]);
                tell(&mut l, t, &mut done);
                let wait = if hold { l.holds(ms(t)) } else { 0 };
                t += wait as f64 / MS as f64;
                tell(&mut l, t, &mut done);
                l.begins(token, ms(t), wait, true);
                let origin = t;
                // 24 ms of its own, uneven; three pieces of work on the way.
                let cpu = 24.0 + uneven * luck;
                for k in 1..=3 {
                    let at = origin + cpu * f64::from(k) / 3.0;
                    tell(&mut l, at, &mut done);
                    serial += 1;
                    l.submits(token, ms(at));
                    l.commits(token, serial, l.finished, ms(at));
                    if at > free && token > 30 {
                        idle += at - free;
                    }
                    free = free.max(at) + gpu_ms / 3.0;
                    done.push((serial, free));
                }
                t = origin + cpu + 1.0;
                l.presents(token, ms(t));
                last_done = [free, last_done[0], last_done[1]];
                if token > 100 {
                    ages.push(ms(free - origin));
                }
            }
            (share(&mut ages, 0.5), idle / n as f64, l.hold as i64 / MS)
        }
        let (before, idle_before, _) = drive(false, 60.0, 8.0);
        let (after, idle_after, held) = drive(true, 60.0, 8.0);
        assert!(before > 110.0, "{before}");
        assert!(after < before - 22.0, "{after} of {before}, held {held}");
        assert!(idle_after < idle_before + 0.4, "{idle_after} {idle_before}");
        // Where the processor is the limit nothing is held for long.
        let (_, idle, held) = drive(true, 15.0, 8.0);
        assert!(held <= 1, "{held}, {idle}");
    }
}
