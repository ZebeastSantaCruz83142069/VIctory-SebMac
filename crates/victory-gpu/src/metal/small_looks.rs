//! mac: `VICTORY_METAL_SMALL_LOOKS=shared` compares small CPU pictures in
//! full on their ordinary turns and immediately on coming back into use.
//! A positive number gives them a separate rotation of that size instead.
//! Zero or an unset value leaves the ordinary sampled checks alone.
//!
//! Why: the GPU has a copy of each picture here. Memory with no write watch,
//! all of it with `VICTORY_FAULT_TRACKING=0`, is looked at in turn only
//! ([`super::texture::untracked_line`]), and a look reads 8 bytes of every
//! 256. Two things go wrong with strips of a few colours (13x1, 37x1, 129x1
//! of four bytes each), of which the title has thousands and writes the next
//! owner's colours into the memory of the last:
//!
//! - of 13 colours a look sees the first two: a change of the others is
//!   never found;
//! - a change that is seen waits for the texture's turn.
//!
//! Measured on 22 December 2026, 13 minutes on one spot in the world: 14,800
//! textures viewed with no write watch, each looked at every 232 frames (14
//! s). The looks found 3,837 changes in 1,008 such strips, old by 233 frames
//! at the median; in 384 of them the strip had been put to use since the
//! look before, and was drawn with another's colours for up to 126 frames at
//! the median, 680 at most.
//!
//! How: of a texture of at most [`MOST_BYTES`] every byte is compared
//! (`MetalTexture::small`). One that a slot takes again after a frame in
//! which none did ([`is_back`]) is compared before the next submission, with
//! the textures bound for the first time. All that slots view take turns
//! in one rotation with larger textures unless a separate size is set.
//! A slot that stays in the heap does not tell when its texture is drawn.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const NAME: &str = "VICTORY_METAL_SMALL_LOOKS";

/// The most bytes of a small picture: comparing one costs a copy of it (the
/// strips above have 256 to 8,448).
pub(crate) const MOST_BYTES: u64 = 16 << 10;

/// The most looked at in a frame, whatever is asked for.
const MOST: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Shared,
    Separate(usize),
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MODE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

fn said(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("shared") => Mode::Shared,
        other => Mode::Separate(other.and_then(|v| v.parse::<usize>().ok()).unwrap_or(0).min(MOST)),
    }
}

#[inline]
pub(crate) fn mode() -> Mode {
    #[cfg(test)]
    if let Some(mode) = TEST_MODE.get() {
        return mode;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = said(std::env::var(NAME).ok().as_deref());
        match mode {
            Mode::Shared => tracing::info!("{NAME}=shared: compare up to {MOST_BYTES} bytes in full in the ordinary rotation and on reuse"),
            Mode::Separate(0) => {}
            Mode::Separate(n) => tracing::info!("{NAME}={n}: pictures of at most {MOST_BYTES} bytes with no write watch are compared in full, when they come back into use and {n} a frame in turn"),
        }
        mode
    })
}

#[inline]
pub(crate) fn enabled() -> bool {
    mode() != Mode::Separate(0)
}

/// Whether a texture that lies in `bytes` of memory is one.
pub(crate) fn is_one(bytes: u64) -> bool {
    enabled() && bytes <= MOST_BYTES
}

/// Whether a texture that a slot takes in frame `now`, and one took last in
/// frame `before` (`u64::MAX`: none did), comes back into use.
pub(crate) fn is_back(before: u64, now: u64) -> bool {
    before == u64::MAX || now.saturating_sub(before) > 1
}

/// The places in a list of `len` whose turn it is, `n` of them at most, the
/// first of them `start` places on from the list's own first.
pub(crate) fn turn(start: usize, n: usize, len: usize) -> impl Iterator<Item = usize> {
    // Two contiguous ranges, without a division for every texture.
    let first = if start < len { start } else { start % len.max(1) };
    let count = n.min(len);
    let head = count.min(len - first);
    (first..first + head).chain(0..count - head)
}

/// Since the last line: compared on coming back into use, and uploaded again
/// (for whatever look).
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The small pictures viewed with no write watch at the last look.
static VIEWED: AtomicUsize = AtomicUsize::new(0);
static SHARED_TOTAL: AtomicUsize = AtomicUsize::new(0);

/// `n` came back into use and are compared.
pub(crate) fn back(n: u64) {
    COUNTS[0].fetch_add(n, Ordering::Relaxed);
}

/// One had changed and is uploaded again.
pub(crate) fn uploaded() {
    COUNTS[1].fetch_add(1, Ordering::Relaxed);
}

/// A look found `n` of them viewed.
pub(crate) fn viewed(n: usize, total: usize) {
    SHARED_TOTAL.store(total, Ordering::Relaxed);
    VIEWED.store(n, Ordering::Relaxed);
}

/// What became of them since the last line, over `frames`.
pub(crate) fn line(frames: f64) -> String {
    let [back, uploaded] = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let viewed = VIEWED.load(Ordering::Relaxed);
    let (rounds, note) = match mode() {
        Mode::Shared => {
            let total = SHARED_TOTAL.load(Ordering::Relaxed);
            (total.div_ceil(super::texture::CHECKS_PER_FRAME), format!("; {total} in the shared rotation"))
        }
        Mode::Separate(n) => (viewed.div_ceil(n.max(1)), String::new()),
    };
    format!("{viewed} viewed, each looked at every {rounds} looks; per frame {back:.1} compared on coming back into use, {uploaded:.2} uploaded again{note}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_checks_cover_the_same_small_textures_as_a_numeric_quota() {
        let before = TEST_MODE.get();
        for mode in [Mode::Shared, Mode::Separate(32)] {
            TEST_MODE.set(Some(mode));
            assert!(is_one(MOST_BYTES));
            assert!(!is_one(MOST_BYTES + 1));
        }
        TEST_MODE.set(Some(Mode::Separate(0)));
        assert!(!is_one(MOST_BYTES));
        TEST_MODE.set(before);
    }

    #[test]
    fn shared_and_numeric_quotas_stay_distinct() {
        assert_eq!(said(Some(" shared ")), Mode::Shared);
        assert_eq!([None, Some(""), Some("0"), Some("on"), Some("-3")].map(said), [Mode::Separate(0); 5]);
        assert_eq!([Some("1"), Some(" 512 "), Some("99999")].map(said), [1, 512, MOST].map(Mode::Separate));
    }

    #[test]
    fn a_picture_is_back_after_a_frame_without_a_slot() {
        assert!(is_back(u64::MAX, 7), "no slot took it before");
        assert!(!is_back(7, 7) && !is_back(6, 7), "in use from frame to frame");
        assert!(is_back(5, 7) && is_back(0, 1000));
        assert!(!is_back(8, 7), "a thread that is a frame ahead");
    }

    #[test]
    fn split_ranges_preserve_all_turns_after_growth_and_wrap() {
        for len in [0, 1, 17, 64, 69, 1024, 14601] {
            for start in [0, 1, 63, 64, len, len + 1, usize::MAX] {
                for quota in [0, 1, 32, 64, 4096, len, len + 1] {
                    let old = (0..quota.min(len)).map(|k| (start % len.max(1) + k) % len);
                    assert!(turn(start, quota, len).eq(old), "{len} {start} {quota}");
                }
            }
        }
    }

    #[test]
    fn everyone_has_a_turn_and_no_one_two_in_a_frame() {
        assert_eq!(turn(0, 4, 0).count(), 0);
        assert_eq!(turn(5, 4, 3).collect::<Vec<_>>(), [2, 0, 1], "more turns than pictures");
        let mut seen = [0; 10];
        for frame in 0..5 {
            turn(frame * 4, 4, 10).for_each(|at| seen[at] += 1);
        }
        assert_eq!(seen, [2; 10]);
    }
}
