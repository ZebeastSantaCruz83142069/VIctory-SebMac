//! mac: the thresholds of `texture::evict_unused`, which evicts non-target
//! textures with no live slot that have not been used for a while. Without the
//! switches they are the constants it always had: evict when the unused ones
//! pass 256 MiB or all of them 3 GiB, down to 64 MiB unused, only those unused
//! for 30 frames. Off by default; each read once, the values said once.
//! - `VICTORY_TEX_EVICT_UNUSED_MB=<high>,<low>`: evict above `high` MiB
//!   unused, down to `low` (`low <= high`).
//! - `VICTORY_TEX_EVICT_TOTAL_GB=<n>`: evict above `n` GiB of textures with and
//!   without live slots (1-64).
//! - `VICTORY_TEX_EVICT_MIN_AGE=<frames>`: only textures unused that many
//!   frames (1-100000).
//!
//! A value that does not parse keeps that constant, with a warning.

use std::sync::OnceLock;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Bytes of unused textures above which eviction starts.
    pub(crate) unused_high: u64,
    /// Bytes of unused textures eviction stops at.
    pub(crate) unused_low: u64,
    /// Bytes of all non-target textures above which eviction starts.
    pub(crate) total_high: u64,
    /// Frames a texture must have been unused for.
    pub(crate) min_age: u64,
}

/// The constants `evict_unused` had before the switches.
pub(crate) const STOCK: Limits = Limits {
    unused_high: 256 * MIB,
    unused_low: 64 * MIB,
    total_high: 3 * GIB,
    min_age: 30,
};

fn unused_mb(v: &str) -> Option<(u64, u64)> {
    let (high, low) = v.split_once(',')?;
    let high: u64 = high.trim().parse().ok()?;
    let low: u64 = low.trim().parse().ok()?;
    (low <= high && high <= 1 << 20).then_some((high * MIB, low * MIB))
}

fn total_gb(v: &str) -> Option<u64> {
    let n: u64 = v.trim().parse().ok()?;
    (1..=64).contains(&n).then_some(n * GIB)
}

fn min_age(v: &str) -> Option<u64> {
    let n: u64 = v.trim().parse().ok()?;
    (1..=100_000).contains(&n).then_some(n)
}

/// The limits from the switches `var` gives (`None` or empty: not set), the
/// switches that were set, and those of them that did not parse.
fn from(var: impl Fn(&str) -> Option<String>) -> (Limits, Vec<String>, Vec<String>) {
    let mut l = STOCK;
    let (mut set, mut bad) = (Vec::new(), Vec::new());
    let mut take = |name: &str, apply: &mut dyn FnMut(&str) -> bool| {
        let Some(v) = var(name).filter(|v| !v.trim().is_empty()) else { return };
        if apply(&v) {
            set.push(format!("{name}={v}"));
        } else {
            bad.push(format!("{name}={v}"));
        }
    };
    take("VICTORY_TEX_EVICT_UNUSED_MB", &mut |v| {
        unused_mb(v).map(|(h, lo)| (l.unused_high, l.unused_low) = (h, lo)).is_some()
    });
    take("VICTORY_TEX_EVICT_TOTAL_GB", &mut |v| total_gb(v).map(|t| l.total_high = t).is_some());
    take("VICTORY_TEX_EVICT_MIN_AGE", &mut |v| min_age(v).map(|a| l.min_age = a).is_some());
    (l, set, bad)
}

/// The thresholds `evict_unused` uses (read once).
pub(crate) fn get() -> Limits {
    static LIMITS: OnceLock<Limits> = OnceLock::new();
    *LIMITS.get_or_init(|| {
        let (l, set, bad) = from(|name| std::env::var(name).ok());
        for b in &bad {
            tracing::warn!("{b}: not understood, the stock threshold is kept (see metal/evict_limits.rs)");
        }
        if !set.is_empty() {
            tracing::info!(
                "{}: texture eviction above {} MiB unused (down to {} MiB) or {} GiB in all, of textures unused {} frames (stock 256/64 MiB, 3 GiB, 30)",
                set.join(" "),
                l.unused_high / MIB,
                l.unused_low / MIB,
                l.total_high / GIB,
                l.min_age
            );
        }
        l
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> (Limits, Vec<String>, Vec<String>) {
        from(|name| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string()))
    }

    #[test]
    fn no_switches_give_the_stock_constants() {
        let (l, set, bad) = with(&[]);
        assert_eq!(l, STOCK);
        assert_eq!((l.unused_high, l.unused_low, l.total_high, l.min_age), (256 << 20, 64 << 20, 3 << 30, 30));
        assert!(set.is_empty() && bad.is_empty());
        // Empty values count as unset.
        assert_eq!(with(&[("VICTORY_TEX_EVICT_MIN_AGE", " ")]).0, STOCK);
    }

    #[test]
    fn good_values_are_taken() {
        let (l, set, bad) = with(&[
            ("VICTORY_TEX_EVICT_UNUSED_MB", "1024, 512"),
            ("VICTORY_TEX_EVICT_TOTAL_GB", "6"),
            ("VICTORY_TEX_EVICT_MIN_AGE", "300"),
        ]);
        assert_eq!(
            l,
            Limits {
                unused_high: 1024 << 20,
                unused_low: 512 << 20,
                total_high: 6 << 30,
                min_age: 300
            }
        );
        assert_eq!(set.len(), 3);
        assert!(bad.is_empty());
        // One switch alone changes only its own thresholds.
        let (l, _, _) = with(&[("VICTORY_TEX_EVICT_TOTAL_GB", "4")]);
        assert_eq!(l, Limits { total_high: 4 << 30, ..STOCK });
    }

    #[test]
    fn bad_values_keep_the_stock_constant_and_are_reported() {
        for (name, v) in [
            ("VICTORY_TEX_EVICT_UNUSED_MB", "1024"),
            ("VICTORY_TEX_EVICT_UNUSED_MB", "64,256"),
            ("VICTORY_TEX_EVICT_UNUSED_MB", "1,5,2"),
            ("VICTORY_TEX_EVICT_UNUSED_MB", "-1,0"),
            ("VICTORY_TEX_EVICT_UNUSED_MB", "99999999999,1"),
            ("VICTORY_TEX_EVICT_TOTAL_GB", "0"),
            ("VICTORY_TEX_EVICT_TOTAL_GB", "6,5"),
            ("VICTORY_TEX_EVICT_TOTAL_GB", "6.5"),
            ("VICTORY_TEX_EVICT_TOTAL_GB", "65"),
            ("VICTORY_TEX_EVICT_MIN_AGE", "0"),
            ("VICTORY_TEX_EVICT_MIN_AGE", "x"),
            ("VICTORY_TEX_EVICT_MIN_AGE", "100001"),
        ] {
            let (l, set, bad) = with(&[(name, v)]);
            assert_eq!(l, STOCK, "{name}={v}");
            assert!(set.is_empty(), "{name}={v}");
            assert_eq!(bad, [format!("{name}={v}")]);
        }
        // A bad one does not undo a good one beside it.
        let (l, set, bad) = with(&[("VICTORY_TEX_EVICT_TOTAL_GB", "x"), ("VICTORY_TEX_EVICT_MIN_AGE", "60")]);
        assert_eq!(l, Limits { min_age: 60, ..STOCK });
        assert_eq!((set.len(), bad.len()), (1, 1));
    }
}
