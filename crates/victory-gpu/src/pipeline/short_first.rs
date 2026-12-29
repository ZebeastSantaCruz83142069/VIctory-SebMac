//! mac: `VICTORY_SHORT_FIRST=1|count` (off unless requested): of the pipelines draws wait for, those with
//! small programs are made first.
//!
//! The workers take them in the order the draws asked ([`super::make`]). While a first start makes hundreds, a small
//! one stands behind large ones that take seconds each, and what it draws is missing until then. The size of its
//! programs, known when it is created, tells the price ahead: in a run of 26 December with an empty cache (1,043 pairs
//! of a mesh and a pixel shader; translation, conversion and Metal's compile together) the two went by rank with 0.88,
//! and the smaller two fifths of those made in the world's first three minutes, up to [`SMALL`], took 6 % of the time.
//!
//! - `=1`: a pipeline whose programs are [`SMALL`] or less in all goes ahead of the larger ones, but no more than
//!   [`IN_ROW`] times in a row while a larger one waits: then that one has its turn. Among the small and among the
//!   large the order stays, so the oldest large one is always the next of them.
//! - `=count`: the order stays as it is, and the same line says how long small and large ones waited.
//!
//! What it does not do: a worker busy with a large pipeline is not interrupted, so with all of them busy a small one
//! waits for the first that is done. Pipelines started early (nothing waits for them) stay behind all of these and
//! passes over the screen have workers of their own, both as before. No program and no cache key depends on it.
//!
//! SebMac keeps its dispatch and screen priorities. Only jobs in the same class compete by size.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::make::Pending;

/// The bytes a small pipeline's programs have in all, at most (the title's containers).
const SMALL: usize = 16 << 10;
/// How many small ones may be taken in a row while a larger one waits.
const IN_ROW: u32 = 3;
const LINE_EVERY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Count,
    On,
}

/// The switch's value; `None`: not understood.
fn parse(value: Option<&str>) -> Option<Mode> {
    match value.map_or("", str::trim) {
        "" | "0" => Some(Mode::Off),
        "count" => Some(Mode::Count),
        "1" => Some(Mode::On),
        _ => None,
    }
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("VICTORY_SHORT_FIRST").ok();
        let mode = parse(value.as_deref()).unwrap_or_else(|| {
            tracing::warn!("VICTORY_SHORT_FIRST={}: not understood (1 or count), off", value.as_deref().unwrap_or(""));
            Mode::Off
        });
        match mode {
            Mode::Off => {}
            Mode::Count => tracing::info!("VICTORY_SHORT_FIRST=count: how long pipelines of small and of large programs wait is counted, their order stays"),
            Mode::On => tracing::info!(
                "VICTORY_SHORT_FIRST=1: pipelines with programs of {} KiB or less are made ahead of larger ones, {IN_ROW} in a row at most",
                SMALL >> 10
            ),
        }
        mode
    })
}

/// A pipeline in a queue.
struct Entry {
    p: Arc<Pending>,
    small: bool,
    /// When a draw asked for it; `None` with the switch off, and for one started early.
    asked: Option<Instant>,
    /// Its number among all that came into the queues.
    number: u64,
}

/// What a worker takes.
pub(super) struct Taken {
    pub(super) p: Arc<Pending>,
    small: bool,
    asked: Option<Instant>,
    /// It went ahead of a larger one a draw had asked for before.
    passed: bool,
    /// Since when the next large one waits.
    next_large: Option<Instant>,
}

/// The queues of one kind of workers: the small ones draws wait for (`=1` alone; else empty), the others draws wait
/// for, and those started early.
pub(super) struct Lines {
    queues: [VecDeque<Entry>; 3],
    /// Small ones taken in a row while a larger one waited.
    in_row: u32,
    /// How many came in so far.
    came: u64,
}

impl Lines {
    pub(super) const fn new() -> Self {
        Self { queues: [VecDeque::new(), VecDeque::new(), VecDeque::new()], in_row: 0, came: 0 }
    }

    /// `p` is to be made, for a draw that waits for it (`now`) or early.
    pub(super) fn push(&mut self, p: Arc<Pending>, now: bool, mode: Mode) {
        let small = mode != Mode::Off && p.program_bytes() <= SMALL;
        let asked = (now && mode != Mode::Off).then(Instant::now);
        let queue = match (now, small && mode == Mode::On) {
            (true, true) => 0,
            (true, false) => 1,
            (false, _) => 2,
        };
        self.came += 1;
        self.queues[queue].push_back(Entry { p, small, asked, number: self.came });
    }

    /// The next one to make. (With no small ones apart: the first a draw waits for, else the first started early.)
    pub(super) fn take(&mut self) -> Option<Taken> {
        let [small, others, early] = &mut self.queues;
        let ahead = !small.is_empty() && (others.is_empty() || self.in_row < IN_ROW);
        let queue = if ahead {
            small
        } else if !others.is_empty() {
            &mut *others
        } else {
            early
        };
        let Entry { p, small, asked, number } = queue.pop_front()?;
        // (One a worker has already, from its other entry, is nobody's turn.)
        if !p.is_taken() {
            self.in_row = if ahead && !others.is_empty() { self.in_row + 1 } else { 0 };
        }
        // (The first of them, but with `=count`: there small ones may stand before it.)
        let next = others.iter().find(|e| !e.small);
        let passed = ahead && next.is_some_and(|large| large.number < number);
        Some(Taken { p, small, asked, passed, next_large: next.and_then(|e| e.asked) })
    }
}

/// How long the pipelines of one size waited for a worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Waits {
    taken: u64,
    sum: Duration,
    longest: Duration,
}

impl Waits {
    const fn new() -> Self {
        Self { taken: 0, sum: Duration::ZERO, longest: Duration::ZERO }
    }

    fn add(&mut self, waited: Duration) {
        self.taken += 1;
        self.sum += waited;
        self.longest = self.longest.max(waited);
    }

    fn text(&self) -> String {
        let mean = self.sum.as_millis() / u128::from(self.taken.max(1));
        format!("{}, {mean} ms on average and {} ms at most", self.taken, self.longest.as_millis())
    }
}

/// Since the start.
struct Totals {
    small: Waits,
    large: Waits,
    passed: u64,
    /// Since when the next large one waits.
    next_large: Option<Instant>,
    said: Option<Instant>,
    changed: bool,
}

impl Totals {
    const fn new() -> Self {
        Self { small: Waits::new(), large: Waits::new(), passed: 0, next_large: None, said: None, changed: false }
    }

    fn line(&self, mode: Mode, now: Instant) -> String {
        format!(
            "pipelines draws wait for, {} (VICTORY_SHORT_FIRST), since the start, how long until a worker took them: of {} KiB or less {}; larger {}; \
             small ones that went ahead of a larger one asked for before: {}; the next larger one has waited {} ms",
            if mode == Mode::On { "small ones first" } else { "in the order asked for" },
            SMALL >> 10,
            self.small.text(),
            self.large.text(),
            self.passed,
            self.next_large.map_or(0, |since| now.saturating_duration_since(since).as_millis()),
        )
    }
}

static TOTALS: Mutex<Totals> = Mutex::new(Totals::new());

impl Taken {
    /// A worker makes it now (nothing with the switch off, and for one no draw waits for). Not under the queues' lock.
    pub(super) fn begins(&self) {
        let Some(asked) = self.asked else { return };
        let now = Instant::now();
        {
            let mut t = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
            let waits = if self.small { &mut t.small } else { &mut t.large };
            waits.add(now.saturating_duration_since(asked));
            t.passed += u64::from(self.passed);
            (t.next_large, t.changed) = (self.next_large, true);
        }
        say(false);
    }
}

/// The line, every [`LINE_EVERY`] at most, or `now` that the workers have run out of work; nothing if nothing is new.
pub(super) fn say(now: bool) {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    let at = Instant::now();
    let line = {
        let mut t = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        if !t.changed || !now && t.said.is_some_and(|said| at.saturating_duration_since(said) < LINE_EVERY) {
            return;
        }
        (t.said, t.changed) = (Some(at), false);
        t.line(mode, at)
    };
    tracing::info!("{line}");
}

#[cfg(test)]
mod tests {
    use super::super::make::sized_for_test;
    use super::*;

    const LARGE: usize = SMALL + 1;

    /// Puts pipelines of `sizes` in, draws waiting for them.
    fn asked(lines: &mut Lines, sizes: &[usize], mode: Mode) {
        for &size in sizes {
            lines.push(sized_for_test(&[size]), true, mode);
        }
    }

    /// The sizes in the order the workers take them, and whether each went ahead of an older one.
    fn order(lines: &mut Lines) -> Vec<(usize, bool)> {
        std::iter::from_fn(|| lines.take()).map(|t| (t.p.program_bytes(), t.passed)).collect()
    }

    /// Off and counting, the order is the one draws asked in, then the early starts, whatever their size.
    #[test]
    fn without_the_switch_the_order_is_the_one_asked_for() {
        for mode in [Mode::Off, Mode::Count] {
            let mut lines = Lines::new();
            lines.push(sized_for_test(&[1]), false, mode);
            asked(&mut lines, &[LARGE, 2, LARGE + 1, 3], mode);
            assert_eq!(order(&mut lines), [LARGE, 2, LARGE + 1, 3, 1].map(|s| (s, false)), "{mode:?}");
        }
    }

    /// Counting, the large one that waits is told also from behind small ones, and nothing went ahead of it.
    #[test]
    fn a_large_one_behind_small_ones_is_seen_waiting() {
        let mut lines = Lines::new();
        asked(&mut lines, &[LARGE, 2, 3, LARGE + 1], Mode::Count);
        let waits: Vec<(bool, bool)> =
            std::iter::from_fn(|| lines.take()).map(|t| (t.next_large.is_some(), t.passed)).collect();
        assert_eq!(waits, [(true, false), (true, false), (true, false), (false, false)]);
    }

    /// Small ones go first, each kind in its order; a small one started early waits behind all of them.
    #[test]
    fn small_ones_go_ahead_and_early_starts_do_not() {
        let mut lines = Lines::new();
        lines.push(sized_for_test(&[1]), false, Mode::On);
        asked(&mut lines, &[2, LARGE, 3, LARGE + 1, 4], Mode::On);
        // (The first was asked for before any large one.)
        let want = [(2, false), (3, true), (4, true), (LARGE, false), (LARGE + 1, false), (1, false)];
        assert_eq!(order(&mut lines), want);
    }

    /// However many small ones come, a large one has its turn after [`IN_ROW`] of them, the oldest first.
    #[test]
    fn a_large_one_waits_for_so_many_small_ones_and_no_more() {
        let mut lines = Lines::new();
        asked(&mut lines, &[LARGE, LARGE + 1], Mode::On);
        let mut taken = Vec::new();
        for _ in 0..3 * (IN_ROW as usize + 1) {
            asked(&mut lines, &[5, 5], Mode::On);
            taken.push(lines.take().unwrap().p.program_bytes());
        }
        let turn = IN_ROW as usize;
        let mut want = vec![5; taken.len()];
        (want[turn], want[2 * turn + 1]) = (LARGE, LARGE + 1);
        assert_eq!(taken, want);
    }

    /// Small ones taken while no large one waits do not count against those that come later.
    #[test]
    fn the_count_begins_when_a_large_one_waits() {
        let mut lines = Lines::new();
        asked(&mut lines, &[6; 5], Mode::On);
        for _ in 0..5 {
            assert_eq!(lines.take().unwrap().p.program_bytes(), 6);
        }
        asked(&mut lines, &[LARGE, 7, 7, 7, 7], Mode::On);
        let sizes: Vec<usize> = order(&mut lines).into_iter().map(|(s, _)| s).collect();
        assert_eq!(sizes, [7, 7, 7, LARGE, 7]);
    }

    /// The other entry of a pipeline a worker has already takes nobody's turn: neither the large one's nor a small one's.
    #[test]
    fn an_entry_a_worker_has_already_is_no_turn() {
        let mut lines = Lines::new();
        let gone = |size| {
            let p = sized_for_test(&[size]);
            p.take_for_test();
            p
        };
        lines.push(gone(LARGE), true, Mode::On);
        asked(&mut lines, &[LARGE + 1], Mode::On);
        lines.push(gone(8), true, Mode::On);
        asked(&mut lines, &[9; 5], Mode::On);
        let sizes: Vec<usize> = order(&mut lines).into_iter().map(|(s, _)| s).collect();
        assert_eq!(sizes, [8, 9, 9, 9, LARGE, LARGE + 1, 9, 9]);
    }

    /// All programs of a pipeline count together, up to the limit and with it.
    #[test]
    fn a_pipelines_programs_are_counted_together() {
        let mut lines = Lines::new();
        for sizes in [[SMALL, 1], [SMALL - 1, 1]] {
            lines.push(sized_for_test(&sizes), true, Mode::On);
        }
        assert_eq!(order(&mut lines), [(SMALL, true), (SMALL + 1, false)]);
    }

    #[test]
    fn the_line_says_how_long_both_waited() {
        let now = Instant::now();
        let mut t = Totals::new();
        t.small.add(Duration::from_millis(10));
        t.small.add(Duration::from_millis(30));
        t.large.add(Duration::from_millis(4_000));
        (t.passed, t.next_large) = (2, Some(now));
        let line = t.line(Mode::On, now + Duration::from_millis(1_500));
        for part in [
            "small ones first",
            "16 KiB or less 2, 20 ms on average and 30 ms at most",
            "larger 1, 4000 ms on average and 4000 ms at most",
            "asked for before: 2",
            "has waited 1500 ms",
        ] {
            assert!(line.contains(part), "{part}: {line}");
        }
        assert!(Totals::new().line(Mode::Count, now).contains("in the order asked for"));
    }

    #[test]
    fn the_switch_is_one_or_count() {
        for (value, want) in [
            (None, Some(Mode::Off)),
            (Some(""), Some(Mode::Off)),
            (Some("0"), Some(Mode::Off)),
            (Some("1"), Some(Mode::On)),
            (Some(" count "), Some(Mode::Count)),
            (Some("2"), None),
        ] {
            assert_eq!(parse(value), want, "{value:?}");
        }
    }
}
