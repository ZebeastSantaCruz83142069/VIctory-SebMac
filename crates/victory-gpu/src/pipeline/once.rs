//! mac: draws the title makes once (`VICTORY_ONE_TIME_DRAWS=1`, off by default; from WinMac #718,
//! `crates/winmac-gpu/src/pipeline/once.rs`, GPL-3.0-or-later).
//!
//! A draw whose pipeline is not ready within the frame's wait is left out ([`super::make`]), which the next frame makes good,
//! unless the title makes it only once: its character decorations (skin, tattoos) while a character loads, and a few lookup
//! tables of its light at the world's first frame. Left out, their targets stay as they are until the title loads them
//! again: black skin, dark interiors.
//!
//! Passes over the screen have workers and a long wait of their own already ([`super::screen`]), but only those with no
//! vertex input and no depth, and only until one wait has run out: from then on they wait as the others do until all are
//! made. With the switch the programs listed here
//! - count as such passes whatever their state, and
//! - keep the long wait when another pipeline's has run out. Their own may run out twice; after that they wait as the others
//!   do, so that a compile that never ends costs two long frames and not every frame.
//!
//! The log names each such pipeline when the title makes it (`over_screen`: whether it had the long wait without the
//! switch too), and says of each long wait how long it was ("waited for a screen-pass pipeline").

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

use super::Shader;

/// The pixel programs of the title's one-time draws, by the first 16 hex digits of their container's BLAKE3.
const PROGRAMS: [&str; 12] = [
    // The baking of a character's decorations.
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // Their blending.
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // The tables of the environment's reflectance, area lights and hair.
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

/// The long waits of its own a pipeline may see run out.
const WAITS: u8 = 2;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_ONE_TIME_DRAWS");
        if on {
            tracing::info!("VICTORY_ONE_TIME_DRAWS=1: draws the title makes once wait for their pipelines (\"a pipeline of a draw the title makes once\" names each)");
        }
        on
    })
}

/// Whether a pipeline of `shaders` is one of the title's one-time draws.
pub(super) fn drawn_once(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| s.stage == "pixel" && PROGRAMS.contains(&s.hash.as_str()))
}

/// Of one pipeline: whether it is a one-time draw's with the switch on, and its long waits that ran out.
pub(super) struct Once {
    once: bool,
    ran_out: AtomicU8,
}

impl Once {
    pub(super) fn new(once: bool) -> Self {
        Self { once, ran_out: AtomicU8::new(0) }
    }

    /// Whether it waits long even while the other screen passes do not.
    pub(super) fn waits_long(&self) -> bool {
        self.once && self.ran_out.load(Ordering::Relaxed) < WAITS
    }

    /// Its long wait ended without it.
    pub(super) fn ran_out(&self) {
        // (Never past WAITS: it must not come round to 0.)
        let _ = self.ran_out.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < WAITS).then_some(n + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_twelve_programs() {
        for (n, hash) in PROGRAMS.iter().enumerate() {
            assert!(hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "{hash}");
            assert!(!PROGRAMS[..n].contains(hash), "{hash} twice");
        }
    }

    #[test]
    fn a_pipeline_waits_long_until_two_of_its_waits_ran_out() {
        let p = Once::new(true);
        assert!(p.waits_long());
        p.ran_out();
        assert!(p.waits_long());
        for _ in 0..300 {
            p.ran_out();
            assert!(!p.waits_long());
        }
        assert!(!Once::new(false).waits_long());
    }
}
