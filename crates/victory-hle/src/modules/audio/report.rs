// SPDX-License-Identifier: GPL-3.0-or-later
//! mac (`VICTORY_AUDIO_REPORT=1`, off by default; log only): whether the sound
//! holds out while the title plays. One line every five seconds: the blocks
//! its mixer handed over and the longest time between two of them, the least
//! the output still held ready, how often it ran dry, and the longest time
//! the XMA decoder stayed away from the voices it fills. The threads that
//! make the sound only count; a thread of its own writes the line, so that a
//! slow log cannot cost a sample. No samples, names or places are kept.

use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

/// How often a line is written.
pub(crate) const EVERY: Duration = Duration::from_secs(5);

/// Frames a second, of the output and of what the decoder fills.
const RATE: u32 = 48_000;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_AUDIO_REPORT").as_deref() == Ok("1"))
}

fn micros(d: Duration) -> u32 {
    d.as_micros().min(u32::MAX as u128) as u32
}

/// What was counted since the last line.
pub(crate) struct Counts {
    blocks: AtomicU32,
    gap_us: AtomicU32,
    /// The least that was ready, in frames, and the most it aims for; the
    /// first is `u32::MAX` until the output has played.
    ready: AtomicU32,
    aim: AtomicU32,
    dry: AtomicU32,
    passes: AtomicU32,
    away_us: AtomicU32,
    late: AtomicU32,
}

pub(crate) static COUNTS: Counts = Counts::new();

impl Counts {
    pub(crate) const fn new() -> Self {
        Counts {
            blocks: AtomicU32::new(0),
            gap_us: AtomicU32::new(0),
            ready: AtomicU32::new(u32::MAX),
            aim: AtomicU32::new(0),
            dry: AtomicU32::new(0),
            passes: AtomicU32::new(0),
            away_us: AtomicU32::new(0),
            late: AtomicU32::new(0),
        }
    }

    /// The title's mixer handed a block over, so long after the one before.
    pub(crate) fn block(&self, gap: Option<Duration>) {
        self.blocks.fetch_add(1, Relaxed);
        self.gap_us.fetch_max(gap.map_or(0, micros), Relaxed);
    }

    /// While it plays, the output holds `ready` frames of `aim`; `dry`: it
    /// has just run out.
    pub(crate) fn output(&self, ready: u32, aim: u32, dry: bool) {
        self.ready.fetch_min(ready, Relaxed);
        self.aim.store(aim, Relaxed);
        self.dry.fetch_add(u32::from(dry), Relaxed);
    }

    /// The decoder comes round to the voices again after `away`; `ring`: how
    /// long the shortest of their buffers lasts.
    pub(crate) fn decoder(&self, away: Option<Duration>, ring: Option<Duration>) {
        self.passes.fetch_add(1, Relaxed);
        self.away_us.fetch_max(away.map_or(0, micros), Relaxed);
        let late = matches!((away, ring), (Some(away), Some(ring)) if away > ring);
        self.late.fetch_add(u32::from(late), Relaxed);
    }

    /// What was counted, and starts anew; none when nothing played.
    pub(crate) fn take(&self) -> Option<Line> {
        let line = Line {
            blocks: self.blocks.swap(0, Relaxed),
            gap_us: self.gap_us.swap(0, Relaxed),
            ready: self.ready.swap(u32::MAX, Relaxed),
            aim: self.aim.load(Relaxed),
            dry: self.dry.swap(0, Relaxed),
            passes: self.passes.swap(0, Relaxed),
            away_us: self.away_us.swap(0, Relaxed),
            late: self.late.swap(0, Relaxed),
        };
        (line.blocks != 0 || line.passes != 0 || line.dry != 0).then_some(line)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) blocks: u32,
    pub(crate) gap_us: u32,
    pub(crate) ready: u32,
    pub(crate) aim: u32,
    pub(crate) dry: u32,
    pub(crate) passes: u32,
    pub(crate) away_us: u32,
    pub(crate) late: u32,
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = |us: u32| f64::from(us) / 1000.0;
        write!(f, "sound: {} blocks, longest {:.1} ms apart", self.blocks, ms(self.gap_us))?;
        if self.ready != u32::MAX {
            let frames = |n: u32| f64::from(n) * 1000.0 / f64::from(RATE);
            write!(f, "; output never below {:.1} of {:.1} ms, ran dry {} times", frames(self.ready), frames(self.aim), self.dry)?;
        }
        if self.passes != 0 {
            write!(f, "; decoder {} passes, longest {:.1} ms apart, {} of them too late for a voice", self.passes, ms(self.away_us), self.late)?;
        }
        Ok(())
    }
}

/// Starts the thread that writes the line, once.
pub(crate) fn start(write: fn(Line)) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if !on() {
        return;
    }
    STARTED.get_or_init(|| {
        // (Without the thread nothing is written; the sound goes on.)
        let _ = std::thread::Builder::new().name("victory sound report".into()).spawn(move || {
            loop {
                std::thread::sleep(EVERY);
                if let Some(line) = COUNTS.take() {
                    write(line);
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_quiet_spell_writes_nothing_and_a_line_starts_anew() {
        let c = Counts::new();
        assert_eq!(c.take(), None);
        // The first block has none before it; the least that was ready counts, not the last.
        c.block(None);
        c.block(Some(6 * MS));
        c.block(Some(5 * MS));
        c.output(2048, 3072, false);
        c.output(480, 3072, false);
        c.output(2560, 4096, false);
        let line = c.take().unwrap();
        assert_eq!((line.blocks, line.gap_us, line.ready, line.aim, line.dry), (3, 6000, 480, 4096, 0));
        assert_eq!(line.to_string(), "sound: 3 blocks, longest 6.0 ms apart; output never below 10.0 of 85.3 ms, ran dry 0 times");
        assert_eq!(c.take(), None);
    }

    #[test]
    fn running_dry_and_a_decoder_that_comes_too_late_are_counted() {
        let c = Counts::new();
        c.output(0, 4608, true);
        c.output(0, 4608, false);
        // Late is longer than the shortest ring lasts; without voices or a pass before there is nothing to be late for.
        c.decoder(None, Some(8 * MS));
        c.decoder(Some(8 * MS), Some(8 * MS));
        c.decoder(Some(30 * MS), Some(8 * MS));
        c.decoder(Some(900 * MS), None);
        let line = c.take().unwrap();
        assert_eq!((line.ready, line.dry, line.passes, line.away_us, line.late), (0, 1, 4, 900_000, 1));
        assert_eq!(
            line.to_string(),
            "sound: 0 blocks, longest 0.0 ms apart; output never below 0.0 of 96.0 ms, ran dry 1 times; \
             decoder 4 passes, longest 900.0 ms apart, 1 of them too late for a voice"
        );
        // (A decoder at work without the buffered output: nothing is said about an output.)
        c.decoder(Some(2 * MS), Some(8 * MS));
        assert_eq!(c.take().unwrap().to_string(), "sound: 0 blocks, longest 0.0 ms apart; decoder 1 passes, longest 2.0 ms apart, 0 of them too late for a voice");
    }
}
