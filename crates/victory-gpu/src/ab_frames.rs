//! mac: the frames' times by half of a run whose `VICTORY_METAL_AB` names a
//! switch of the runtime's (`typed`, `frame_wait`, `late`, `args_plan`, `slot_nulls`, and `victory_hle`'s
//! `idle`, `title`, `record` and `yield`): a line
//! every 5 s with each half's frames, their time from one present to the
//! next, the frames of over 100 ms and the longest. A mean alone does not
//! say what a switch does to the slow frames.
//!
//! Those switches' halves go by the frame's number (`frame::half_b`
//! of [`crate::frame::current`]), not by the bridge's presents as the
//! bridge's own do (its "ab frames" line has the same three numbers for
//! them), so they are counted here: a frame is of the half its present
//! falls in.

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The names whose halves are the runtime's.
const NAMES: [&str; 13] = ["typed", "idle", "title", "record", "yield", "frame_wait", "late", "args_plan", "slot_nulls", "small_passes", "mips_outside", "tex_early", "lean"];

/// A frame longer than this is a slow one.
const SLOW: Duration = Duration::from_millis(100);

fn named(ab: Option<&str>) -> Option<&'static str> {
    let ab = ab?.trim();
    NAMES.into_iter().find(|&name| name == ab)
}

/// The run's name of them, if it has one (read once).
fn name() -> Option<&'static str> {
    static NAME: OnceLock<Option<&'static str>> = OnceLock::new();
    *NAME.get_or_init(|| named(std::env::var("VICTORY_METAL_AB").ok().as_deref()))
}

/// Whether the run's halves are those of `this` switch.
pub(crate) fn names(this: &str) -> bool {
    name() == Some(this)
}

/// A half's frames since the last line.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct Half {
    frames: u64,
    time: Duration,
    slow: u64,
    longest: Duration,
}

impl Half {
    const NONE: Half = Half { frames: 0, time: Duration::ZERO, slow: 0, longest: Duration::ZERO };

    fn add(&mut self, took: Duration) {
        self.frames += 1;
        self.time += took;
        self.slow += u64::from(took > SLOW);
        self.longest = self.longest.max(took);
    }

    fn text(&self) -> String {
        format!(
            "frames {}, frame time {:.1} ms, frames over 100 ms {}, the longest {:.1} ms",
            self.frames,
            self.time.as_secs_f64() * 1e3,
            self.slow,
            self.longest.as_secs_f64() * 1e3
        )
    }
}

#[derive(Default)]
struct Window {
    /// The present before, and the line before.
    last: Option<Instant>,
    said: Option<Instant>,
    halves: [Half; 2],
}

impl Window {
    const NEW: Window = Window { last: None, said: None, halves: [Half::NONE; 2] };

    /// A present at `now`, in half B or not: the halves' text if a line is
    /// due (5 s from the last, or from the first present).
    fn presented(&mut self, now: Instant, b: bool) -> Option<[String; 2]> {
        if let Some(last) = self.last.replace(now) {
            self.halves[usize::from(b)].add(now.duration_since(last));
        }
        if now.duration_since(*self.said.get_or_insert(now)) < Duration::from_secs(5) {
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.halves).map(|h| h.text()))
    }
}

use crate::frame::half_b;

/// A frame was presented.
pub(crate) fn presented() {
    let Some(name) = name() else { return };
    static WINDOW: Mutex<Window> = Mutex::new(Window::NEW);
    let b = half_b(crate::frame::current());
    let due = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).presented(Instant::now(), b);
    if let Some([a, b]) = due {
        tracing::info!("ab frames {name} (5 s; halves by the frame's number): A {a}; B {b}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_runtimes_own_names_are_counted_here() {
        assert_eq!(named(Some(" idle ")), Some("idle"));
        assert_eq!(named(Some("title")), Some("title"));
        assert_eq!(named(Some("typed")), Some("typed"));
        assert_eq!(named(Some("record")), Some("record"));
        assert_eq!(named(Some("yield")), Some("yield"));
        assert_eq!(named(Some("frame_wait")), Some("frame_wait"));
        assert_eq!(named(Some("late")), Some("late"));
        assert_eq!(named(Some("args_plan")), Some("args_plan"));
        assert_eq!(named(Some("slot_nulls")), Some("slot_nulls"));
        assert_eq!(named(Some("small_passes")), Some("small_passes"));
        assert_eq!(named(Some("mips_outside")), Some("mips_outside"));
        assert_eq!(named(Some("tex_early")), Some("tex_early"));
        assert_eq!(named(Some("lean")), Some("lean"));
        for other in [None, Some(""), Some("pad"), Some("skip"), Some("idles")] {
            assert_eq!(named(other), None, "{other:?}");
        }
    }

    #[test]
    fn a_frame_is_of_the_half_its_present_falls_in() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut w = Window::default();
        assert_eq!(w.presented(at(0), false), None, "the first present starts the count");
        assert_eq!(w.presented(at(40), false), None);
        assert_eq!(w.presented(at(160), false), None);
        assert_eq!(w.presented(at(260), true), None, "100 ms is not over 100 ms");
        assert_eq!(w.presented(at(510), true), None);
        assert_eq!(w.presented(at(4990), false), None);
        let [a, b] = w.presented(at(5000), true).expect("5 s from the first present");
        assert_eq!(a, "frames 3, frame time 4640.0 ms, frames over 100 ms 2, the longest 4480.0 ms");
        assert_eq!(b, "frames 3, frame time 360.0 ms, frames over 100 ms 1, the longest 250.0 ms");
        assert_eq!(w.presented(at(5030), true), None, "the next line is 5 s from the last");
        let [a, b] = w.presented(at(10_000), true).expect("the second line");
        assert_eq!(a, "frames 0, frame time 0.0 ms, frames over 100 ms 0, the longest 0.0 ms");
        assert_eq!(b, "frames 2, frame time 5000.0 ms, frames over 100 ms 1, the longest 4970.0 ms");
    }
}
