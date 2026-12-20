//! mac: `VICTORY_METAL_UPLOAD_REPEATS=1` (log only, off by default): of the
//! first uploads of textures' levels (`super::texture`), how many the run
//! had uploaded before: a level is its format, size and hash; the table
//! keeps where and in what frame each was first uploaded, a million at most.
//!
//! Every 5 s, levels and their bytes: new, seen at another address, seen at
//! the same one; and textures (a first upload's levels together): new (no
//! level seen), grown (its largest level new, the others seen), repeated
//! (all seen), mixed (the rest). Read with care: with `VICTORY_METAL_MIP_DROP`
//! the largest levels are not uploaded, so fewer grow; levels of one colour
//! in different textures are false repeats (hence bytes as well as counts).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Format, width, height, depth, hash.
type Key = (u64, u32, u32, u32, u64);

/// The most levels the table keeps; past them new levels are counted as new
/// and not kept (`FULL`).
const MOST: usize = 1 << 20;

static TABLE: Mutex<Option<HashMap<Key, (usize, u64)>>> = Mutex::new(None);

// Levels new, from another address, from the same one (counts, then bytes);
// textures new, grown, repeated, mixed; levels left out of a full table.
const L_NEW: usize = 0;
const L_OTHER: usize = 1;
const L_SAME: usize = 2;
const T_NEW: usize = 6;
const T_GROWN: usize = 7;
const T_REPEAT: usize = 8;
const T_MIXED: usize = 9;
const FULL: usize = 10;
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// Whether `VICTORY_METAL_UPLOAD_REPEATS=1` (read once; said once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_UPLOAD_REPEATS");
        if on {
            tracing::info!("VICTORY_METAL_UPLOAD_REPEATS=1: first uploads of texture levels checked against those before (log only)");
        }
        on
    })
}

/// A level's first upload (`bytes` of the texture at `address`): whether
/// one like it was uploaded before. Counted.
pub(crate) fn level(format: u64, size: [u32; 3], hash: u64, address: usize, bytes: u64) -> bool {
    let key = (format, size[0], size[1], size[2], hash);
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let table = table.get_or_insert_with(HashMap::new);
    let class = match table.get(&key) {
        Some(&(at, _)) if at == address => L_SAME,
        Some(_) => L_OTHER,
        None => {
            if table.len() < MOST {
                table.insert(key, (address, crate::frame::current()));
            } else {
                COUNTS[FULL].fetch_add(1, Relaxed);
            }
            L_NEW
        }
    };
    COUNTS[class].fetch_add(1, Relaxed);
    COUNTS[class + 3].fetch_add(bytes, Relaxed);
    class != L_NEW
}

/// A texture's first upload: whether each of its levels uploaded was seen
/// before, by mip (`seen`: (mip, seen)). Counted.
pub(crate) fn texture(seen: &[(u32, bool)]) {
    if seen.is_empty() {
        return;
    }
    let largest = seen.iter().map(|&(mip, _)| mip).min().unwrap_or(0);
    let class = if seen.iter().all(|&(_, s)| !s) {
        T_NEW
    } else if seen.iter().all(|&(_, s)| s) {
        T_REPEAT
    } else if seen.iter().all(|&(mip, s)| s != (mip == largest)) {
        T_GROWN
    } else {
        T_MIXED
    };
    COUNTS[class].fetch_add(1, Relaxed);
}

/// With the frame line (every 5 s), with the switch only.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let c: [u64; 11] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let kept = TABLE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len);
    let mb = |b: u64| b as f64 / 1e6;
    tracing::info!(
        "metal upload repeats (VICTORY_METAL_UPLOAD_REPEATS, {frames:.0} frames): levels new {} ({:.1} MB), seen at \
         another address {} ({:.1} MB), seen at the same address {} ({:.1} MB); textures new {}, grown {}, repeated {}, \
         mixed {}; table {kept} levels ({} left out, full)",
        c[L_NEW],
        mb(c[L_NEW + 3]),
        c[L_OTHER],
        mb(c[L_OTHER + 3]),
        c[L_SAME],
        mb(c[L_SAME + 3]),
        c[T_NEW],
        c[T_GROWN],
        c[T_REPEAT],
        c[T_MIXED],
        c[FULL],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Levels and textures by what was seen; the counts kept are the
    /// module's, so the test reads them as differences.
    #[test]
    fn repeats_are_told_from_new_and_grown_levels() {
        let before: [u64; 11] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
        let at = 0x7777_0000_0000;
        assert!(!level(28, [64, 64, 1], 0xabc_0001, at, 16384), "first: new");
        assert!(level(28, [64, 64, 1], 0xabc_0001, at, 16384), "again: same address");
        assert!(level(28, [64, 64, 1], 0xabc_0001, at + 0x10000, 16384), "another address");
        assert!(!level(28, [64, 32, 1], 0xabc_0001, at, 8192), "another size: new");
        let after: [u64; 11] = std::array::from_fn(|i| COUNTS[i].load(Relaxed) - before[i]);
        assert!(after[L_NEW] >= 2 && after[L_SAME] >= 1 && after[L_OTHER] >= 1);
        let classes = |seen: &[(u32, bool)]| {
            let before: [u64; 4] = std::array::from_fn(|i| COUNTS[T_NEW + i].load(Relaxed));
            texture(seen);
            (0..4).find(|&i| COUNTS[T_NEW + i].load(Relaxed) > before[i]).map(|i| T_NEW + i)
        };
        assert_eq!(classes(&[(0, false), (1, false)]), Some(T_NEW));
        assert_eq!(classes(&[(0, true), (1, true)]), Some(T_REPEAT));
        assert_eq!(classes(&[(2, false), (3, true), (4, true)]), Some(T_GROWN), "the largest uploaded is mip 2");
        assert_eq!(classes(&[(0, true), (1, false)]), Some(T_MIXED));
        assert_eq!(classes(&[]), None);
    }
}
