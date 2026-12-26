// SPDX-License-Identifier: GPL-3.0-or-later
//! `VICTORY_STARTUP_REPORT=1` (macOS port, off by default, log only): what a
//! start that stands still before its menu waits for.
//!
//! The two black starts of 25 December went on presenting pictures, but no
//! file was read any more, and nothing in their logs said what the title
//! waited for. With this a thread of ours looks once a second whether the
//! title's storage requests go on, from the first one until a start screen
//! is drawn or ten minutes have passed. When none was finished for
//! [`QUIET`] it writes down the state of the storage queues, the system
//! calls not answered yet and where every waiting thread stands
//! ([`victory_loader::look`]), and [`AGAIN`] later once more, to tell a wait
//! from slow work. After [`MOST`] reports it ends.
//!
//! A start that goes on costs a look a second at two counts. A report stops
//! each waiting thread for the time of one walk of its stack. It holds
//! modules and offsets, counts and times: no path, no name of a file and
//! nothing the title keeps in memory.

use std::time::Duration;

use super::priority::SCREEN_DRAWS;

const QUIET: Duration = Duration::from_secs(30);
const AGAIN: Duration = Duration::from_secs(10);
const LONGEST: Duration = Duration::from_secs(600);
const MOST: u32 = 4;

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    /// How long nothing has been finished.
    Report(Duration),
    Over(&'static str),
}

/// What the looks so far have seen.
#[derive(Default)]
struct Watch {
    /// Requests finished at the last look, and when that last changed.
    finished: u64,
    since: Duration,
    /// Reports so far, and when the last one of this standstill was.
    reports: u32,
    last: Option<Duration>,
}

impl Watch {
    /// One look, `at` after the watch began: `finished` storage requests so
    /// far, `draws` in the last presented frame.
    fn look(&mut self, at: Duration, finished: u64, draws: u64) -> Step {
        if draws >= SCREEN_DRAWS {
            return Step::Over("a start screen is drawn");
        }
        if at >= LONGEST {
            return Step::Over("ten minutes have passed");
        }
        if finished != self.finished {
            (self.finished, self.since, self.last) = (finished, at, None);
        }
        // (Before the first request there is nothing that could stand still.)
        let due = finished > 0
            && match self.last {
                None => at - self.since >= QUIET,
                // Two reports for one standstill: a third would say the same.
                Some(last) => at - last >= AGAIN && last - self.since < QUIET + AGAIN,
            };
        if !due {
            return Step::Wait;
        }
        if self.reports == MOST {
            return Step::Over("enough was said");
        }
        self.reports += 1;
        self.last = Some(at);
        Step::Report(at - self.since)
    }
}

/// Starts the watch if the switch asks for it: called once, with the storage
/// workers. With the switch or without, one line has the Mac's time since
/// boot, for `tools/macos/startup-compare.py`: the two black starts were the
/// only two of 113 made within ten minutes of a restart.
pub(super) fn start() {
    // SAFETY: a plain query.
    let up = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    tracing::info!(up_s = up / 1000, "the computer's time since boot at this start");
    if !std::env::var("VICTORY_STARTUP_REPORT").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    let watch = || {
        let (start, mut watch) = (std::time::Instant::now(), Watch::default());
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let draws = victory_gpu::queue::last_presented().1;
            match watch.look(start.elapsed(), super::dstorage::finished(), draws) {
                Step::Wait => {}
                Step::Report(quiet) => report(quiet),
                Step::Over(why) => {
                    tracing::info!(why, reports = watch.reports, "VICTORY_STARTUP_REPORT: the watch ended");
                    return;
                }
            }
        }
    };
    if std::thread::Builder::new().name("victory startup report".into()).spawn(watch).is_err() {
        tracing::warn!("VICTORY_STARTUP_REPORT: not started: its thread did not start");
    }
}

fn report(quiet: Duration) {
    let (frame, draws) = victory_gpu::queue::last_presented();
    tracing::warn!(
        "startup report: no storage request was finished for {} s and no start screen is drawn: {} finished so far, frame {frame} with {draws} draws",
        quiet.as_secs(),
        super::dstorage::finished(),
    );
    for line in super::dstorage::state() {
        tracing::warn!("startup report: storage: {line}");
    }
    for line in super::xasync::unanswered(victory_loader::locate) {
        tracing::warn!("startup report: system calls: {line}");
    }
    let found = victory_loader::look(Duration::from_secs(1), Duration::from_secs(3));
    let moving: Vec<String> = found.moving.iter().take(24).map(|(thread, place)| format!("{thread} at {place}")).collect();
    tracing::warn!("startup report: {} threads are on their way: {}", found.moving.len(), moving.join(", "));
    for (threads, frames) in &found.places {
        let ids: Vec<String> = threads.iter().take(12).map(u32::to_string).collect();
        let more = if threads.len() > ids.len() { ", …" } else { "" };
        tracing::warn!("startup report: {} waiting ({}{more}): {}", threads.len(), ids.join(", "), frames.join(" < "));
    }
    if found.left > 0 {
        tracing::warn!("startup report: {} more waiting threads were not looked at", found.left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The watch's steps, a look a second: (from second, finished, draws).
    fn run(events: &[(u64, u64, u64)], until: u64) -> Vec<(u64, Step)> {
        let (mut watch, mut said) = (Watch::default(), Vec::new());
        for at in 1..=until {
            let &(_, finished, draws) = events.iter().rev().find(|e| e.0 <= at).unwrap();
            match watch.look(Duration::from_secs(at), finished, draws) {
                Step::Wait => {}
                step => {
                    let over = matches!(step, Step::Over(_));
                    said.push((at, step));
                    if over {
                        break;
                    }
                }
            }
        }
        said
    }

    fn report(quiet: u64) -> Step {
        Step::Report(Duration::from_secs(quiet))
    }

    #[test]
    fn a_start_that_goes_on_is_never_reported() {
        let menu = Step::Over("a start screen is drawn");
        // The slowest start that recovered on its own had no pause of 30 s in its reads after the first.
        let events = [(0, 0, 0), (45, 1_000, 3), (60, 5_120, 3), (89, 6_000, 3), (100, 6_000, 11)];
        assert_eq!(run(&events, 700), [(100, menu)]);
        // No storage request yet: nothing stands still.
        assert_eq!(run(&[(0, 0, 0)], 599), []);
        assert_eq!(run(&[(0, 0, 0)], 700), [(600, Step::Over("ten minutes have passed"))]);
    }

    #[test]
    fn a_black_start_is_reported_twice() {
        // As on 25 December: 5,120 reads by the ninth second, then pictures of 1 to 3 draws alone.
        let events = [(0, 0, 0), (2, 1_000, 1), (8, 5_120, 3)];
        assert_eq!(run(&events, 599), [(38, report(30)), (48, report(40))]);
        // Going on afterwards ends the watch at the menu, a second standstill is said again.
        let events = [(0, 0, 0), (8, 5_120, 3), (60, 5_200, 3), (120, 5_300, 11)];
        let menu = Step::Over("a start screen is drawn");
        assert_eq!(run(&events, 599), [(38, report(30)), (48, report(40)), (90, report(30)), (100, report(40)), (120, menu)]);
        // Never more than MOST.
        let events = [(0, 1, 3), (60, 2, 3), (120, 3, 3), (180, 4, 3)];
        let said = run(&events, 599);
        assert_eq!((said.len(), &said[4].1), (5, &Step::Over("enough was said")));
    }

    /// The report itself, of this test's own process.
    #[test]
    fn a_report_can_be_made_at_any_time() {
        super::report(Duration::from_secs(30));
    }
}
