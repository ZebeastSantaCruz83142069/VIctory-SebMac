//! mac: `VICTORY_BLUR_LOG=1` (off by default), log only: how long the title's
//! motion blur is.
//!
//! `CS_MotionBlurDownSampleWithVBD` takes the motion vectors times a scale and
//! no longer than a limit, both from its constant buffer; the passes after it
//! smear each pixel that far. Every [`EVERY`] dispatches a line gives both,
//! with the time between the last two of its dispatches: whether the title
//! makes up for a frame that takes longer than on the console can be read off
//! them.

// Reached from the Metal lists, which only the Windows build has.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const NAME: &str = "VICTORY_BLUR_LOG";
/// `CS_MotionBlurDownSampleWithVBD`, as `shader translated` lines print it.
const PROGRAM: &str = "51e19585b4753814";
/// Its constant buffer: the root parameter, the place in the table in bytes,
/// and the bytes read.
pub(crate) const SLOT: usize = 1;
pub(crate) const AT: u64 = 48 * 4;
pub(crate) const BYTES: usize = 0x68;
/// Where in it the scale and the limit stand.
const SCALE: usize = 0x60;
const LIMIT: usize = 0x64;
/// Dispatches between two lines.
const EVERY: u32 = 16;

/// Whether the switch is on, read once.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on(NAME))
}

/// Whether the program with this hash is the one to log.
pub(crate) fn follows(hash: &str) -> bool {
    hash == PROGRAM && on()
}

/// The scale and the limit in the first bytes of the constant buffer.
fn values(bytes: &[u8; BYTES]) -> (f32, f32) {
    let at = |o: usize| f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    (at(SCALE), at(LIMIT))
}

/// The program is dispatched with these constants.
pub(crate) fn note(bytes: &[u8; BYTES]) {
    static LAST: Mutex<(Option<Instant>, u32)> = Mutex::new((None, 0));
    let now = Instant::now();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let frame_ms = last.0.replace(now).map_or(0.0, |t| (now - t).as_secs_f64() * 1e3);
    last.1 += 1;
    if last.1 % EVERY == 0 {
        let (scale, limit) = values(bytes);
        tracing::info!(scale, limit, frame_ms, "{NAME}: the motion blur's scale and limit");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_and_the_limit_are_read_where_they_stand() {
        let mut bytes = [0u8; BYTES];
        bytes[SCALE..SCALE + 4].copy_from_slice(&0.5f32.to_le_bytes());
        bytes[LIMIT..LIMIT + 4].copy_from_slice(&32.0f32.to_le_bytes());
        assert_eq!(values(&bytes), (0.5, 32.0));
    }

    #[test]
    fn nothing_is_followed_with_the_switch_off() {
        assert!(!follows("0000000000000000"));
        assert!(!follows(PROGRAM), "off by default");
    }
}
