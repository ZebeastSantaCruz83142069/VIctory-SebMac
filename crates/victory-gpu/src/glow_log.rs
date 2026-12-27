//! mac: `VICTORY_GLOW_LOG=1` (off by default), log only: which depth picture
//! the glows of the title's lamps are measured against.
//!
//! `VS_corona` takes 24 single points of a depth picture around a lamp and
//! dims its glow by the fourth power of the share that does not hide it. A
//! picture that is another frame's, or is not written yet, so makes a lamp
//! blink. Every [`EVERY`] draws a line says how many frames ago the pictures
//! read were last written by the GPU, and what they are.

// Reached from the Metal lists, which only the Windows build has.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::{Mutex, OnceLock};

const NAME: &str = "VICTORY_GLOW_LOG";
/// `VS_corona` and `VS_corona_nofade`, as `shader translated` lines print them.
const PROGRAMS: [&str; 2] = ["9453de2c1f865e27", "d52c2286c6b43156"];
/// The depth picture: the root parameter and the place in its table in bytes.
pub(crate) const DEPTH: (usize, u64) = (0, 64 * 4);
/// Draws between two lines.
const EVERY: u64 = 256;

/// Whether the switch is on, read once.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on(NAME))
}

/// Whether the program with this hash is one to log.
pub(crate) fn follows(hash: &str) -> bool {
    PROGRAMS.contains(&hash) && on()
}

/// A depth picture a glow reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub(crate) address: usize,
    pub(crate) size: (u32, u32),
    pub(crate) format: u64,
    /// The frame the GPU last wrote it in (`u64::MAX`: never).
    pub(crate) written: u64,
}

/// What was read since the last line.
#[derive(Default)]
struct Since {
    draws: u64,
    /// Draws by how many frames ago their picture was written: this frame,
    /// the one before, two, longer ago, never; and with no picture found.
    ages: [u64; 6],
    pictures: Vec<Picture>,
}

impl Since {
    fn add(&mut self, frame: u64, picture: Option<Picture>) {
        self.draws += 1;
        let Some(p) = picture else {
            self.ages[5] += 1;
            return;
        };
        self.ages[match p.written {
            u64::MAX => 4,
            w => usize::try_from(frame.saturating_sub(w)).unwrap_or(3).min(3),
        }] += 1;
        if self.pictures.len() < 8 && !self.pictures.iter().any(|q| (q.address, q.size, q.format) == (p.address, p.size, p.format)) {
            self.pictures.push(p);
        }
    }
}

/// A draw of the glows reads `picture`.
pub(crate) fn note(picture: Option<Picture>) {
    static SINCE: Mutex<Option<Since>> = Mutex::new(None);
    let mut guard = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let since = guard.get_or_insert_default();
    since.add(crate::frame::current(), picture);
    if since.draws >= EVERY {
        let Since { draws, ages, pictures } = std::mem::take(since);
        let pictures: Vec<_> = pictures.iter().map(|p| format!("{:x} {}x{} f{}", p.address & 0xffff_ffff, p.size.0, p.size.1, p.format)).collect();
        tracing::info!(draws, ?ages, ?pictures, "{NAME}: the glows' depth, by frames since it was written (this, 1, 2, more, never, not found)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_told_by_the_frames_since_they_were_written() {
        let p = |written| Some(Picture { address: 1, size: (4, 4), format: 55, written });
        let mut s = Since::default();
        for x in [p(10), p(9), p(9), p(8), p(2), p(11), p(u64::MAX), None] {
            s.add(10, x);
        }
        assert_eq!((s.draws, s.ages, s.pictures.len()), (8, [2, 2, 1, 1, 1, 1], 1));
    }

    #[test]
    fn nothing_is_followed_with_the_switch_off() {
        assert!(!follows("0000000000000000"));
        assert!(!follows(PROGRAMS[0]), "off by default");
    }
}
