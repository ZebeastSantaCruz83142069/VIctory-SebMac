//! mac: `VICTORY_MIP_TIMES=1` (off by default, log only): how long a texture
//! that asks for finer levels takes to show them, by step of the title's own
//! stream tick. A line every 5 s:
//!
//! - asked -> in: from the residency update that starts the job (its reads
//!   are issued there) to the swap that puts the levels in the slot;
//! - in -> shown: from there to the finer view update of a texture whose
//!   memory changed. This normally occurs on release of the old memory.
//!   Earlier rewrites are timed at the swap and counted separately. An
//!   in-place update keeps its memory and is not counted here.
//!
//! Also the ticks and the entries of their jobs (the title takes so many a
//! job at most), and what is still on its way for over a second: a request
//! that never ends would be in no time above.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(5);

/// A texture's change under way: when it was asked for, and when it came in.
#[derive(Clone, Copy)]
struct Open {
    change: (u32, u32),
    asked: Instant,
    came_in: Option<Instant>,
}

#[derive(Default)]
struct Times {
    /// By the title's texinfo address.
    open: HashMap<usize, Open>,
    came_in_ms: Vec<f32>,
    shown_ms: Vec<f32>,
    early: u32,
    jobs: u32,
    grows: u32,
    drops: u32,
    /// The most entries of one job.
    most: u32,
    since: Option<Instant>,
}

impl Times {
    fn asked(&mut self, texinfo: usize, change: (u32, u32), now: Instant) {
        self.grows += 1;
        self.open.insert(texinfo, Open { change, asked: now, came_in: None });
    }

    /// `ends`: the finer view base is set at the swap.
    fn came_in(&mut self, texinfo: usize, change: (u32, u32), ends: bool, now: Instant) {
        let Some(open) = self.open.get_mut(&texinfo).filter(|o| o.change == change && o.came_in.is_none()) else { return };
        open.came_in = Some(now);
        self.came_in_ms.push((now - open.asked).as_secs_f32() * 1e3);
        if ends {
            self.open.remove(&texinfo);
        }
    }

    fn shown(&mut self, texinfo: usize, change: (u32, u32), now: Instant) {
        if let Some(came_in) = self.open.get(&texinfo).filter(|o| o.change == change).and_then(|o| o.came_in) {
            self.shown_ms.push((now - came_in).as_secs_f32() * 1e3);
            self.open.remove(&texinfo);
        }
    }

    fn early(&mut self, texinfo: usize, change: (u32, u32), now: Instant) {
        let before = self.shown_ms.len();
        self.shown(texinfo, change, now);
        if self.shown_ms.len() != before {
            self.early += 1;
        }
    }

    fn job(&mut self, entries: u32, drops: u32) {
        self.jobs += 1;
        self.drops += drops;
        self.most = self.most.max(entries);
    }

    /// The line, once [`EVERY`]; what it counts starts over.
    fn line(&mut self, now: Instant) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        if now - since < EVERY {
            return None;
        }
        let late = self.open.values().filter(|o| now - o.asked >= Duration::from_secs(1)).count();
        let oldest = self.open.values().map(|o| (now - o.asked).as_secs_f32()).fold(0.0, f32::max);
        let mut line = format!(
            "mip times ({:.1} s): jobs {}, the most entries in one {}, grows {}, drops {}; asked -> in ms {}; in -> shown ms {}; \
             on their way {}, over 1 s {late}, the oldest {oldest:.1} s",
            (now - since).as_secs_f32(),
            self.jobs,
            self.most,
            self.grows,
            self.drops,
            spread(&mut self.came_in_ms),
            spread(&mut self.shown_ms),
            self.open.len(),
        );
        if self.early != 0 {
            line.push_str(&format!("; {} finer views at swap", self.early));
        }
        // A texture freed on its way ends in no swap.
        self.open.retain(|_, o| now - o.asked < Duration::from_secs(60));
        *self = Times { open: std::mem::take(&mut self.open), since: Some(now), ..Times::default() };
        Some(line)
    }
}

/// "n p50/p95/max", emptied.
fn spread(ms: &mut Vec<f32>) -> String {
    if ms.is_empty() {
        return "0 -".into();
    }
    ms.sort_by(f32::total_cmp);
    let at = |p: usize| ms[(ms.len() - 1) * p / 100];
    let text = format!("{} {:.0}/{:.0}/{:.0}", ms.len(), at(50), at(95), at(100));
    ms.clear();
    text
}

static TIMES: OnceLock<Mutex<Times>> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);

/// Reads the switch (once, where the functions are replaced).
pub(super) fn start() {
    if std::env::var("VICTORY_MIP_TIMES").is_ok_and(|v| v.trim() == "1") {
        ON.store(true, Ordering::Relaxed);
        tracing::info!("VICTORY_MIP_TIMES=1: how long finer texture levels take to come in and to show, a line every 5 s");
    }
}

fn with(f: impl FnOnce(&mut Times)) {
    if ON.load(Ordering::Relaxed) {
        f(&mut TIMES.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// A drop can overtake an earlier request before it has changed the view.
pub(super) fn superseded(texinfo: usize) {
    with(|t| { t.open.remove(&texinfo); });
}

pub(super) fn asked(texinfo: usize, change: (u32, u32)) {
    with(|t| t.asked(texinfo, change, Instant::now()));
}

pub(super) fn came_in(texinfo: usize, change: (u32, u32), ends: bool) {
    with(|t| t.came_in(texinfo, change, ends, Instant::now()));
}

pub(super) fn early(texinfo: usize, change: (u32, u32)) {
    with(|t| t.early(texinfo, change, Instant::now()));
}

pub(super) fn shown(texinfo: usize, change: (u32, u32)) {
    with(|t| t.shown(texinfo, change, Instant::now()));
}

/// A residency update of `entries` entries ends; writes the line when due.
pub(super) fn job(entries: u32, drops: u32) {
    with(|t| {
        t.job(entries, drops);
        if let Some(line) = t.line(Instant::now()) {
            tracing::info!("{line}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_early_rewrite_is_counted_once_even_after_release() {
        let mut t = Times::default();
        let start = Instant::now();
        assert_eq!(t.line(start), None);
        t.asked(1, (1, 2), start);
        t.came_in(1, (1, 2), false, start + Duration::from_millis(60));
        t.early(1, (1, 2), start + Duration::from_millis(62));
        t.shown(1, (1, 2), start + Duration::from_millis(198));
        t.early(2, (1, 2), start + Duration::from_millis(211));
        assert_eq!(t.shown_ms, [2.0]);
        let line = t.line(start + EVERY).unwrap();
        assert!(line.ends_with("; 1 finer views at swap"));
        assert!(t.line(start + EVERY * 2).is_some_and(|l| !l.contains("finer views at swap")));
    }

    #[test]
    fn an_old_swap_or_release_cannot_finish_a_different_growth() {
        let mut t = Times::default();
        let now = Instant::now();
        let ms = |n| now + Duration::from_millis(n);
        t.asked(1, (1, 2), now);
        t.asked(1, (2, 4), ms(1));
        t.came_in(1, (1, 2), false, ms(12));
        t.early(1, (1, 2), ms(13));
        t.came_in(1, (2, 4), false, ms(15));
        t.shown(1, (1, 2), ms(16));
        assert_eq!(t.early, 0);
        assert_eq!(t.came_in_ms, [14.0]);
        assert!(t.shown_ms.is_empty());
        t.shown(1, (2, 4), ms(35));
        assert_eq!(t.shown_ms, [20.0]);
    }

    #[test]
    fn a_change_is_timed_to_its_swap_and_to_its_release() {
        let mut t = Times::default();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert_eq!(t.line(t0), None);
        t.asked(1, (1, 2), ms(0));
        t.asked(2, (1, 2), ms(0));
        t.asked(3, (1, 2), ms(100));
        t.job(3, 0);
        t.came_in(1, (1, 2), false, ms(40));
        t.came_in(1, (1, 2), false, ms(90)); // already in: not counted twice
        t.came_in(2, (1, 2), true, ms(60));
        t.shown(2, (1, 2), ms(70)); // ended at its swap
        t.shown(1, (1, 2), ms(140));
        t.shown(9, (1, 2), ms(140)); // never asked for
        t.job(1, 1);
        assert_eq!(t.line(ms(4_999)), None);
        let line = t.line(ms(5_100)).expect("due");
        assert!(line.starts_with("mip times (5.1 s): jobs 2, the most entries in one 3, grows 3, drops 1; asked -> in ms 2 40/40/60; in -> shown ms 1 100/100/100;"), "{line}");
        assert!(line.ends_with("on their way 1, over 1 s 1, the oldest 5.0 s"), "{line}");
        // Starts over, but what is on its way stays until it has been for a minute.
        let line = t.line(ms(10_200)).expect("due");
        assert!(line.contains("jobs 0,") && line.contains("asked -> in ms 0 -") && line.contains("on their way 1"), "{line}");
        assert!(t.line(ms(70_000)).is_some_and(|l| l.contains("on their way 1")));
        assert!(t.line(ms(76_000)).is_some_and(|l| l.contains("on their way 0")));
    }
}
