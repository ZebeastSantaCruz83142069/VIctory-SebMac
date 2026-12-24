//! mac: `VICTORY_METAL_CPU_PICTURES=1` (off by default): a small picture the
//! title's processor draws in rows of plain memory, and a compute program
//! reads, is brought up to date before each list that reads it.
//!
//! Why: the title tests what it is about to draw against a pyramid of depths.
//! `CS_InitDepthPyramidWithCpuOcclusion3x3` (42683eebec081520) and `…4x4`
//! (ec68a4e805ecba26) make it from the depth the GPU drew and from a picture
//! of what hides the rest, 128x72 with its levels, which the processor draws
//! anew for every frame into three pieces of memory in turn. The GPU has a
//! copy of it here. Memory with no write watch, all of it with
//! `VICTORY_FAULT_TRACKING=0`, is looked at in turn only
//! ([`super::texture::untracked_line`]): in the world that is each of about
//! 14,900 textures every 233 frames, 14 s. Until its turn came the pyramid
//! held walls of an earlier view, and what these would have hidden was left
//! out: trunks and fronds of palms, the posts of power lines.
//!
//! Measured on 22 December 2026, one route from a cold start: without the
//! switch the copy was behind the memory at 199 of the 202 readings in the
//! first 15 s of the route, by up to 287 frames, and again for 15 s from the
//! player's first step on; the culling kept 18,768 meshlets of 8,396 records.
//! With the picture brought up to date it kept 33,561 of 9,573.
//!
//! How: a slot that views such a texture (`MetalTexture::picture`) is marked in
//! its heap (`crate::descriptor::metal::MetalHeap::picture_at`). A dispatch
//! notes the marked slots of its tables, a list keeps their textures, and its
//! submission compares all their bytes with what was uploaded last and uploads
//! what differs in front of the list, after every wait of it is over: what the
//! GPU reads is what the memory held then, as on the console. The looks leave
//! such a texture alone while lists read it ([`Turn`]).
//!
//! Not covered: a program that takes the texture's place in the heap from
//! memory or a constant instead of its tables, and draws (the thousands of
//! little palettes their materials read stay with the looks).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_formats::texture::{Layout, Swizzle};

const NAME: &str = "VICTORY_METAL_CPU_PICTURES";

/// The most bytes of such a picture (the one above has 55,552): comparing one
/// costs a copy of it. Bigger ones, as the planes of a film, stay with the looks.
pub(crate) const MOST_BYTES: u64 = 256 << 10;

/// Whether a texture the CPU feeds that lies in memory as `layout` may be one.
pub(crate) fn is_one(layout: &Layout) -> bool {
    layout.desc.swizzle == Swizzle::LINEAR && layout.size <= MOST_BYTES
}

/// The frames a texture stays with the lists after the last that read it.
const FRAMES: u64 = 16;
/// The frames in which the uploads of looks begun before the lists took a
/// texture over may still come.
const SETTLING: u64 = 3;

/// Who brings a texture up to date: the looks, which take the textures in
/// turn, or the lists that read it. Not both: a look that read the memory
/// before a list did could have its older picture uploaded after the list's.
pub(crate) struct Turn {
    /// The frame a list last brought it up to date in (`u64::MAX`: none did).
    last: AtomicU64,
    /// The first such frame since the looks had it.
    since: AtomicU64,
}

impl Turn {
    pub(crate) const fn new() -> Self {
        Self { last: AtomicU64::new(u64::MAX), since: AtomicU64::new(0) }
    }

    /// Whether the texture is the lists' in frame `frame`.
    pub(crate) fn is_lists(&self, frame: u64) -> bool {
        let last = self.last.load(Ordering::Relaxed);
        last != u64::MAX && frame.saturating_sub(last) < FRAMES
    }

    /// A list brings it up to date in frame `frame`: it is the lists' from
    /// here. Whether a look's upload may still come.
    pub(crate) fn taken(&self, frame: u64) -> bool {
        if !self.is_lists(frame) {
            self.since.store(frame, Ordering::Relaxed);
        }
        self.last.store(frame, Ordering::Relaxed);
        frame.saturating_sub(self.since.load(Ordering::Relaxed)) < SETTLING
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: the switch on this thread.
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether the switch is on, read once.
#[inline]
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on(NAME);
        if on {
            tracing::info!("{NAME}=1: pictures the processor draws in rows for compute programs are brought up to date before the lists that read them");
        }
        on
    })
}

/// Since the last line: pictures compared, those with a difference uploaded,
/// the bytes compared and the time it took (ns).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A picture of `bytes` was compared for a list since `started`.
pub(crate) fn compared(bytes: u64, uploaded: bool, started: std::time::Instant) {
    let ns = started.elapsed().as_nanos() as u64;
    for (count, n) in COUNTS.iter().zip([1, u64::from(uploaded), bytes, ns]) {
        count.fetch_add(n, Ordering::Relaxed);
    }
}

/// What the lists' pictures cost a frame since the last line, over `frames`.
pub(crate) fn line(frames: f64) -> String {
    said(COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed)), frames)
}

fn said([compared, uploaded, bytes, ns]: [u64; 4], frames: f64) -> String {
    format!(
        "{:.1} compared before their lists, {:.1} of them uploaded, {:.2} MB, {:.3} ms",
        compared as f64 / frames,
        uploaded as f64 / frames,
        bytes as f64 / frames / 1e6,
        ns as f64 / frames / 1e6
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_texture_is_the_lists_while_they_read_it_and_the_looks_after() {
        let t = Turn::new();
        assert!(!t.is_lists(0) && !t.is_lists(1000));
        // The first frames: a look begun before may still upload.
        assert_eq!([1000, 1001, 1002, 1003, 1010].map(|frame| t.taken(frame)), [true, true, true, false, false]);
        assert!(t.is_lists(1010) && t.is_lists(1010 + FRAMES - 1));
        assert!(!t.is_lists(1010 + FRAMES), "no list read it since: the looks'");
        // Taken over again: as at first.
        assert!(t.taken(2000) && t.taken(2002) && !t.taken(2003));
    }

    #[test]
    fn the_line_says_what_a_frame_costs() {
        assert_eq!(said([40, 20, 2_000_000, 1_000_000], 20.0), "2.0 compared before their lists, 1.0 of them uploaded, 0.10 MB, 0.050 ms");
        assert_eq!(said([0; 4], 1.0), "0.0 compared before their lists, 0.0 of them uploaded, 0.00 MB, 0.000 ms");
    }
}
