//! The auto-exposure adapts at the clock's rate (`VICTORY_EXPOSURE_REALTIME`,
//! off by default). Mac. Plain std, so its tests run everywhere.
//!
//! After some cuts in the opening the picture stays white for 11 to 13 s
//! (`notes/white-flash.md`). The title's `PS_CalculateExposure`
//! (`00fae01469d3945d`) moves the exposure towards its target by
//! `min(dt * speed, 1)` of the gap a frame, `dt` from dword 233 (byte
//! 0x3a4) of its constant buffer b6 and `speed` from dword 236. The title
//! fills that `dt` with its timer step, which it clamps to 1/15 s; at the
//! 0.3 to 0.9 s our frames take, the eye adapts 5 to 13 times slower than
//! on the console, in real time. `VICTORY_TIME_STEP_MAX` (victory-loader)
//! lifts the clamp, but for all seven clamped timers (physics, AI,
//! animation too).
//!
//! With the switch on, that program alone reads its `dt` from a user-data
//! dword the host fills ([`victory_shader::emit::USER_FRAME_SECONDS`],
//! `emit::Options::frame_seconds_at`): the time between the last two
//! presents, clamped to [1/60 s, 1 s]. The rate clamps (dwords 234/235),
//! the snap threshold (237) and the speed (236) stay the title's. No other
//! program and no timer changes. The translation of that one program
//! differs, so the shader cache keys on it (`shader_cache`).
//!
//! `VICTORY_EXPOSURE_REALTIME=1` (or `on`): the measured frame time. A
//! number of seconds instead (`0.5`): that step every frame, for replays
//! and tests (clamped likewise). `first`: `1` in the first run alone, off
//! in every later one. Unset, empty, `0` or `off`: off, and nothing here
//! runs.
//!
//! The first run is the slow one: every program is new, frames take 140 to
//! 250 ms, and the world comes out of the loading white. It is told by a
//! file in the folder of this translator's shader cache ([`kept_in`]): the
//! file is made once a run has presented for [`FIRST_LASTS`], so a run that
//! ended sooner is not the first yet, and a new translator, whose folder is
//! new and whose programs are too, has a first run again. A cache filled
//! ahead of the run (`victory translate`) does not count as a run.

#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// `PS_CalculateExposure`, as `shader translated` lines print it.
pub(crate) const PROGRAM: &str = "00fae01469d3945d";
/// The byte of its constant buffer b6 that holds the title's step (dword
/// 233).
pub(crate) const STEP_BYTE: u32 = 0x3a4;
/// The shortest and longest step passed, in seconds.
const STEP_MIN: f32 = 1.0 / 60.0;
const STEP_MAX: f32 = 1.0;
/// Until two presents were seen: the title's own clamped step.
const TITLE_STEP: f32 = 1.0 / 15.0;

/// What the switch says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Rule {
    Off,
    /// The time between the last two presents.
    Clock,
    /// This step, in seconds, every frame.
    Fixed(f32),
}

/// `VICTORY_EXPOSURE_REALTIME`'s rule in a run that is the `first` or not.
pub(crate) fn rule_of(value: Option<&str>, first: bool) -> Rule {
    let value = value.unwrap_or_default().trim();
    match value.to_ascii_lowercase().as_str() {
        "" | "0" | "off" => Rule::Off,
        "1" | "on" => Rule::Clock,
        FIRST if first => Rule::Clock,
        FIRST => Rule::Off,
        v => match v.parse::<f32>() {
            Ok(s) if s.is_finite() && s > 0.0 => Rule::Fixed(clamp_step(f64::from(s))),
            _ => Rule::Off,
        },
    }
}

/// This run's rule, read once.
pub(crate) fn rule() -> Rule {
    static RULE: OnceLock<Rule> = OnceLock::new();
    *RULE.get_or_init(|| rule_of(asked().as_deref(), MARK.get().is_none_or(|mark| mark.first)))
}

fn asked() -> Option<String> {
    std::env::var("VICTORY_EXPOSURE_REALTIME").ok()
}

/// The value of the switch that asks for the first run alone.
const FIRST: &str = "first";
/// For how long a run has to present to have been the first.
const FIRST_LASTS: std::time::Duration = std::time::Duration::from_secs(600);

/// The file that says there was a first run.
struct Mark {
    file: PathBuf,
    /// It was not there as this run began.
    first: bool,
    /// Nothing is left to do: it is there, or could not be made.
    done: AtomicBool,
}

static MARK: OnceLock<Mark> = OnceLock::new();

impl Mark {
    fn in_folder(folder: &Path) -> Self {
        let file = folder.join("first-run-done");
        let there = file.exists();
        Self { file, first: !there, done: AtomicBool::new(there) }
    }

    /// The run has presented for `presenting`: makes the file when that is
    /// long enough.
    fn presented(&self, presenting: std::time::Duration) {
        if presenting < FIRST_LASTS || self.done.swap(true, Ordering::Relaxed) {
            return;
        }
        match std::fs::File::create_new(&self.file) {
            Ok(_) => tracing::info!(
                "VICTORY_EXPOSURE_REALTIME=first: the first run is long enough: from the next on the step is the title's own"
            ),
            Err(e) => tracing::warn!(
                error = %e,
                "VICTORY_EXPOSURE_REALTIME=first: the first run could not be noted: the next counts as the first too"
            ),
        }
    }
}

/// The folder kept from run to run: this translator's in the shader cache.
/// Called before the first frame. Without a folder every run is the first,
/// as for the shaders. Nothing without `=first`.
pub fn kept_in(folder: &Path) {
    if asked().is_some_and(|v| v.trim().eq_ignore_ascii_case(FIRST)) {
        let _ = MARK.set(Mark::in_folder(folder));
    }
}

/// The byte whose dword the translation of the program with hash `hash`
/// (16 digits) reads from the host instead: only `PS_CalculateExposure`'s,
/// only with the switch on.
pub(crate) fn step_byte_for(rule: Rule, hash: &str) -> Option<u32> {
    (rule != Rule::Off && hash == PROGRAM).then_some(STEP_BYTE)
}

/// A step in seconds as passed: within [1/60, 1].
pub(crate) fn clamp_step(seconds: f64) -> f32 {
    (seconds as f32).clamp(STEP_MIN, STEP_MAX)
}

/// The step between presents at `last` and `now` (nanoseconds on one
/// clock); `None` before the first.
pub(crate) fn step_between(last: Option<u64>, now: u64) -> Option<f32> {
    last.map(|l| clamp_step(now.saturating_sub(l) as f64 / 1e9))
}

/// The step from present to present.
struct Presents {
    /// The last step measured, as f32 bits.
    step: AtomicU32,
    /// The last present, nanoseconds since [`start`] plus one (0: none yet).
    last: AtomicU64,
    /// Its frame.
    frame: AtomicU64,
}

static PRESENTS: Presents = Presents::new();

impl Presents {
    const fn new() -> Self {
        Self { step: AtomicU32::new(TITLE_STEP.to_bits()), last: AtomicU64::new(0), frame: AtomicU64::new(0) }
    }

    /// The frame `frame` (from 1) was presented at `now`. Told of one frame
    /// twice, the first counts: from one telling to the other is no frame's
    /// time.
    fn presented(&self, frame: u64, now: u64) {
        if self.frame.swap(frame, Ordering::Relaxed) == frame {
            return;
        }
        let last = self.last.swap(now, Ordering::Relaxed);
        if let Some(step) = step_between((last != 0).then_some(last), now) {
            self.step.store(step.to_bits(), Ordering::Relaxed);
            note(step);
        }
    }
}

fn start() -> &'static std::time::Instant {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now)
}

/// The frame `frame` was presented: the step is the time since the one
/// before.
pub(crate) fn presented(frame: u64) {
    if rule() != Rule::Clock {
        return;
    }
    // (The clock starts at the first present.)
    let presenting = start().elapsed();
    PRESENTS.presented(frame, presenting.as_nanos() as u64 + 1);
    if let Some(mark) = MARK.get() {
        mark.presented(presenting);
    }
}

/// The steps so far as a line in the log, every [`NOTE_EVERY`] frames: what
/// share of them was the least step says whether they follow the frames.
fn note(step: f32) {
    static LEAST: AtomicU64 = AtomicU64::new(0);
    static ALL: AtomicU64 = AtomicU64::new(0);
    if step <= STEP_MIN {
        LEAST.fetch_add(1, Ordering::Relaxed);
    }
    if ALL.fetch_add(1, Ordering::Relaxed) % NOTE_EVERY == NOTE_EVERY - 1 {
        let least = LEAST.swap(0, Ordering::Relaxed);
        tracing::info!(step, least, frames = NOTE_EVERY, "VICTORY_EXPOSURE_REALTIME: the exposure's step in seconds");
    }
}

const NOTE_EVERY: u64 = 1800;

/// The step the program reads, as f32 bits (the user-data dword).
pub(crate) fn step_bits() -> u32 {
    match rule() {
        Rule::Fixed(s) => s.to_bits(),
        Rule::Clock => PRESENTS.step.load(Ordering::Relaxed),
        Rule::Off => TITLE_STEP.to_bits(),
    }
}

/// Says what is on, once, when the host device is ready.
pub(crate) fn announce() {
    let rule = rule();
    if asked().is_some_and(|v| v.trim().eq_ignore_ascii_case(FIRST)) {
        if rule == Rule::Off {
            tracing::info!("VICTORY_EXPOSURE_REALTIME=first: not the first run: PS_CalculateExposure ({PROGRAM}) keeps the title's step");
        } else {
            tracing::info!(folder = MARK.get().is_some(), "VICTORY_EXPOSURE_REALTIME=first: the first run (without a folder to note it in, every run is)");
        }
    }
    match rule {
        Rule::Off => {}
        Rule::Clock => tracing::info!(
            "VICTORY_EXPOSURE_REALTIME=1: PS_CalculateExposure ({PROGRAM}) steps by the time between presents (1/60 to 1 s), not the title's clamped step"
        ),
        Rule::Fixed(s) => tracing::info!(
            "VICTORY_EXPOSURE_REALTIME={s}: PS_CalculateExposure ({PROGRAM}) steps by {s} s every frame"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        for first in [true, false] {
            let rule_of = |value| rule_of(value, first);
            for off in [None, Some(""), Some("0"), Some("off"), Some(" OFF "), Some("x"), Some("-1"), Some("nan")] {
                assert_eq!(rule_of(off), Rule::Off, "{off:?}");
            }
            assert_eq!(rule_of(Some("1")), Rule::Clock);
            assert_eq!(rule_of(Some("on")), Rule::Clock);
            assert_eq!(rule_of(Some("0.5")), Rule::Fixed(0.5));
            assert_eq!(rule_of(Some("5")), Rule::Fixed(1.0));
            assert_eq!(rule_of(Some("0.001")), Rule::Fixed(1.0 / 60.0));
        }
        assert_eq!(rule_of(Some("first"), true), Rule::Clock);
        assert_eq!(rule_of(Some(" First "), false), Rule::Off);
    }

    /// A run that ended early leaves the next one the first; one that lasted
    /// does not, for as long as the folder is there.
    #[test]
    fn the_first_run_is_the_first_that_lasted() {
        use std::time::Duration;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let folder = std::env::temp_dir().join(format!("victory-first-run-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let run = |lasts: Duration| {
            let mark = Mark::in_folder(&folder);
            for part in 0..=4 {
                mark.presented(lasts * part / 4);
            }
            mark.first
        };
        assert!(run(FIRST_LASTS / 2), "never run");
        assert!(run(FIRST_LASTS * 2), "the one before ended early");
        assert!(!run(FIRST_LASTS * 2));
        assert!(!run(Duration::ZERO));
        std::fs::remove_file(folder.join("first-run-done")).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        assert!(run(FIRST_LASTS), "no folder: a first run, and nothing fails");
        assert!(run(FIRST_LASTS));
    }

    #[test]
    fn only_the_exposure_program() {
        assert_eq!(step_byte_for(Rule::Clock, "00fae01469d3945d"), Some(0x3a4));
        assert_eq!(step_byte_for(Rule::Fixed(0.5), "00fae01469d3945d"), Some(0x3a4));
        assert_eq!(step_byte_for(Rule::Off, "00fae01469d3945d"), None);
        // PS_ResetExposure snaps and has no step.
        assert_eq!(step_byte_for(Rule::Clock, "42ac930cbc57650f"), None);
    }

    #[test]
    fn steps() {
        assert_eq!(step_between(None, 5), None);
        assert_eq!(step_between(Some(0), 600_000_000), Some(0.6));
        // A fast frame and a stall are clamped.
        assert_eq!(step_between(Some(0), 1_000_000), Some(1.0 / 60.0));
        assert_eq!(step_between(Some(0), 4_000_000_000), Some(1.0));
        // A clock that went back gives the least step.
        assert_eq!(step_between(Some(10), 5), Some(1.0 / 60.0));
    }

    /// The queue's present and Metal's behind it both told of each frame, so
    /// the step was the time between the two: 1/60 s in every frame, a
    /// quarter of the title's own.
    #[test]
    fn a_frame_told_of_twice_counts_once() {
        let presents = Presents::new();
        let step = || f32::from_bits(presents.step.load(Ordering::Relaxed));
        for frame in 1..5u64 {
            presents.presented(frame, frame * 200_000_000);
            presents.presented(frame, frame * 200_000_000 + 3_000_000);
            let want = if frame == 1 { TITLE_STEP } else { 0.2 };
            assert_eq!(step(), want, "frame {frame}");
        }
    }
}
