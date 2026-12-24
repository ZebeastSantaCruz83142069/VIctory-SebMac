//! mac: `VICTORY_METAL_SMALL_LOOKS=<n>` (off by default): the small pictures
//! the title's processor writes are compared in full, at once when they come
//! back into use, and `n` a frame in turn.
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
//! the textures bound for the first time. All that slots view take turns of
//! their own, `n` a frame: a slot that stays in the heap does not tell when
//! its texture is drawn.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const NAME: &str = "VICTORY_METAL_SMALL_LOOKS";

/// The most bytes of a small picture: comparing one costs a copy of it (the
/// strips above have 256 to 8,448).
pub(crate) const MOST_BYTES: u64 = 16 << 10;

/// The most looked at in a frame, whatever is asked for.
const MOST: usize = 4096;

#[cfg(test)]
thread_local! {
    /// Tests: the pictures a frame on this thread.
    pub(crate) static TEST_A_FRAME: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// What the switch's value asks for: 0 for none, and for what is no number.
fn said(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(MOST)
}

/// The small pictures looked at in turn in a frame; 0 without the switch,
/// read once.
#[inline]
pub(crate) fn a_frame() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_A_FRAME.get() {
        return n;
    }
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = said(std::env::var(NAME).ok().as_deref());
        if n > 0 {
            tracing::info!("{NAME}={n}: pictures of at most {MOST_BYTES} bytes with no write watch are compared in full, when they come back into use and {n} a frame in turn");
        }
        n
    })
}

/// Whether a texture that lies in `bytes` of memory is one.
pub(crate) fn is_one(bytes: u64) -> bool {
    a_frame() > 0 && bytes <= MOST_BYTES
}

/// Whether a texture that a slot takes in frame `now`, and one took last in
/// frame `before` (`u64::MAX`: none did), comes back into use.
pub(crate) fn is_back(before: u64, now: u64) -> bool {
    before == u64::MAX || now.saturating_sub(before) > 1
}

/// The places in a list of `len` whose turn it is, `n` of them at most, the
/// first of them `start` places on from the list's own first.
pub(crate) fn turn(start: usize, n: usize, len: usize) -> impl Iterator<Item = usize> {
    (0..n.min(len)).map(move |k| (start % len.max(1) + k) % len)
}

/// Since the last line: compared on coming back into use, and uploaded again
/// (for whatever look).
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The small pictures viewed with no write watch at the last look.
static VIEWED: AtomicUsize = AtomicUsize::new(0);

/// `n` came back into use and are compared.
pub(crate) fn back(n: u64) {
    COUNTS[0].fetch_add(n, Ordering::Relaxed);
}

/// One had changed and is uploaded again.
pub(crate) fn uploaded() {
    COUNTS[1].fetch_add(1, Ordering::Relaxed);
}

/// A look found `n` of them viewed.
pub(crate) fn viewed(n: usize) {
    VIEWED.store(n, Ordering::Relaxed);
}

/// What became of them since the last line, over `frames`.
pub(crate) fn line(frames: f64) -> String {
    let [back, uploaded] = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let (viewed, n) = (VIEWED.load(Ordering::Relaxed), a_frame().max(1));
    format!("{viewed} viewed, each looked at every {} looks; per frame {back:.1} compared on coming back into use, {uploaded:.2} uploaded again", viewed.div_ceil(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_is_a_number_of_pictures() {
        assert_eq!([None, Some(""), Some("0"), Some("on"), Some("-3")].map(said), [0; 5]);
        assert_eq!([Some("1"), Some(" 512 "), Some("99999")].map(said), [1, 512, MOST]);
    }

    #[test]
    fn a_picture_is_back_after_a_frame_without_a_slot() {
        assert!(is_back(u64::MAX, 7), "no slot took it before");
        assert!(!is_back(7, 7) && !is_back(6, 7), "in use from frame to frame");
        assert!(is_back(5, 7) && is_back(0, 1000));
        assert!(!is_back(8, 7), "a thread that is a frame ahead");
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
