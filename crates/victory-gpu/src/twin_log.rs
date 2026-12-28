//! mac: `VICTORY_TWIN_LOG=1` (off by default, Metal), log only: the depth
//! pictures compute programs write, and whether each is brought back before
//! a frame is shown.
//!
//! A depth picture a compute program writes has a second allocation for it
//! ([`crate::metal::texture`], its twin). What is written there is copied
//! back when a list draws to it, reads it by a table, or names it in a
//! barrier. A program that finds its pictures by index (the light of the
//! title's lamps finds their shadow maps so) reads the depth picture as it
//! stands, so one that is still behind its twin is an older shadow. Every
//! 5 s a line has how many were written, brought back and left behind, and
//! which.

// Reached from the Metal queue, which only the Windows build has.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const NAME: &str = "VICTORY_TWIN_LOG";
const EVERY: Duration = Duration::from_secs(5);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on(NAME))
}

/// A picture's size and layers.
pub(crate) type Size = (u32, u32, u32);

/// What became of one in a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The twin is newer: written, and not brought back yet.
    Behind,
    /// Both are the same, or the depth picture is newer.
    Current,
}

#[derive(Default)]
struct Log {
    frame: u64,
    /// Those behind their twin, since which frame.
    behind: HashMap<usize, (u64, Size)>,
    frames: u64,
    written: u64,
    /// Brought back by a later list of the same frame, or of a later one.
    same: u64,
    later: u64,
    /// Left behind when a frame was shown: sum, most, frames with any.
    left: u64,
    most: u64,
    with: u64,
    /// The longest one stayed behind, in frames.
    longest: u64,
    sizes: BTreeMap<Size, u64>,
}

impl Log {
    fn ends(&mut self, key: usize, size: Size, end: End) {
        match end {
            End::Behind => {
                self.written += 1;
                let frame = self.frame;
                self.behind.entry(key).or_insert((frame, size));
            }
            End::Current => {
                if let Some((since, _)) = self.behind.remove(&key) {
                    if since == self.frame {
                        self.same += 1;
                    } else {
                        self.later += 1;
                    }
                }
            }
        }
    }

    fn shows(&mut self) {
        self.frames += 1;
        // (What was written in this frame and is still behind.)
        let (mut now, mut longest) = (0, 0);
        for &(since, size) in self.behind.values() {
            now += 1;
            longest = longest.max(self.frame + 1 - since);
            *self.sizes.entry(size).or_default() += 1;
        }
        self.left += now;
        self.most = self.most.max(now);
        self.with += u64::from(now > 0);
        self.longest = self.longest.max(longest);
        self.frame += 1;
    }

    fn line(&mut self) -> String {
        let frames = self.frames.max(1) as f64;
        let mut sizes: Vec<_> = std::mem::take(&mut self.sizes).into_iter().collect();
        sizes.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let sizes: Vec<String> =
            sizes.iter().take(6).map(|&((w, h, layers), n)| format!("{w}x{h}x{layers} {:.2}", n as f64 / frames)).collect();
        let line = format!(
            "twin log: {} frames; lists that left a depth picture written by a compute program {:.2} a frame; brought back in the same frame {:.2}, later {:.2}; behind when a frame was shown {:.2} (most {}, in {} frames, one for {} frames): {}",
            self.frames,
            self.written as f64 / frames,
            self.same as f64 / frames,
            self.later as f64 / frames,
            self.left as f64 / frames,
            self.most,
            self.with,
            self.longest,
            if sizes.is_empty() { "none".to_owned() } else { sizes.join(", ") },
        );
        let (frame, behind) = (self.frame, std::mem::take(&mut self.behind));
        *self = Self { frame, behind, ..Self::default() };
        line
    }
}

fn log() -> std::sync::MutexGuard<'static, (Log, Option<Instant>)> {
    static LOG: OnceLock<Mutex<(Log, Option<Instant>)>> = OnceLock::new();
    LOG.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A list that used the depth picture `key` went to the GPU.
pub(crate) fn submitted(key: usize, size: Size, end: End) {
    if on() {
        log().0.ends(key, size, end);
    }
}

/// The title presents a frame.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    let mut log = log();
    log.0.shows();
    let now = Instant::now();
    if now.duration_since(*log.1.get_or_insert(now)) >= EVERY {
        log.1 = Some(now);
        let line = log.0.line();
        drop(log);
        tracing::info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_is_not_brought_back_is_told() {
        let (mut l, lamp, cube) = (Log::default(), (256, 256, 3), (128, 128, 6));
        // Frame 0: two are written, one is brought back at once.
        l.ends(1, lamp, End::Behind);
        l.ends(2, cube, End::Behind);
        l.ends(1, lamp, End::Current);
        l.shows();
        // Frame 1: nothing brings the other back. Frame 2 does.
        l.shows();
        l.ends(2, cube, End::Current);
        l.ends(3, lamp, End::Current);
        l.shows();
        assert_eq!((l.written, l.same, l.later, l.left, l.most, l.with, l.longest), (2, 1, 1, 2, 1, 2, 2));
        let line = l.line();
        assert!(line.contains("3 frames") && line.ends_with("one for 2 frames): 128x128x6 0.67"), "{line}");
        assert_eq!((l.frame, l.frames, l.left), (3, 0, 0));
        assert!(l.line().ends_with("none"));
    }
}
