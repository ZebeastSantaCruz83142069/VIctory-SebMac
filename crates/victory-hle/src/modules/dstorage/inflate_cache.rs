//! mac: `VICTORY_DSTORAGE_INFLATE_CACHE=<MiB>` (off by default): a short-lived
//! working set of inflated zlib requests, from vodka-macos e64c6ae
//! (`crates/larp-hle/src/modules/dstorage/inflate_cache.rs`, GPL-3.0 like
//! this crate): turning the camera can ask for the same compressed blocks
//! again, read and inflated anew each time.
//!
//! Only plain zlib requests from a file (no BCPack, no memory source: a
//! title's memory may change between reads, and vodka keys those by a hash
//! we do not carry), of 4 KiB to 4 MiB inflated. The key is the file's open
//! ([`super::File::generation`]: a file is read-only and shared for reading
//! while it is open), the offset, the source's and the destination's sizes.
//! Only a stream that inflated without error is kept, and a hit writes the
//! bytes it inflated to, no more: what the title sees is what a miss
//! writes. A stream that fails goes the usual way, so its partial bytes
//! and its error are as before.
//!
//! Sixteen shards, each with a sixteenth of the budget and at most 4,096
//! entries, evicted oldest first with a second chance for one used since
//! (vodka's clock). Hits are counted in a line every 1,024 requests.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MOST_ENTRIES: usize = 4096;
const SMALLEST: usize = 4096;
const LARGEST: usize = 4 * MIB;
/// The largest budget taken, in MiB.
const MOST_MIB: usize = 2048;

/// What a request reads and how much it inflates to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) generation: u64,
    pub(super) offset: u64,
    pub(super) source: u32,
    pub(super) size: u32,
}

impl Key {
    /// Whether a request inflating to `size` bytes may be kept at all.
    pub(super) fn fits(size: usize) -> bool {
        (SMALLEST..=LARGEST).contains(&size)
    }
}

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    /// The bytes, and whether they were used since they last came round.
    data: HashMap<Key, (Arc<Vec<u8>>, bool)>,
}

impl Shard {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    /// Keeps `value` under `key` within `budget` bytes: entries come round
    /// oldest first, one used since goes to the back once, the others go.
    fn insert(&mut self, key: Key, value: Arc<Vec<u8>>, budget: usize) {
        let cost = value.capacity();
        if cost > budget || self.data.contains_key(&key) {
            return;
        }
        while self.used + cost > budget || self.order.len() >= MOST_ENTRIES {
            let Some(old) = self.order.pop_front() else {
                return;
            };
            if let Some((_, used)) = self.data.get_mut(&old)
                && std::mem::take(used)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some((old, _)) = self.data.remove(&old) {
                self.used -= old.capacity();
            }
        }
        self.order.push_back(key);
        self.used += cost;
        self.data.insert(key, (value, false));
    }
}

/// The budget of one shard in bytes, from `VICTORY_DSTORAGE_INFLATE_CACHE`
/// (MiB): 0 (off) without it. Read once, said once.
pub(super) fn shard_budget() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mib = budget_mib(std::env::var("VICTORY_DSTORAGE_INFLATE_CACHE").ok().as_deref());
        if mib > 0 {
            tracing::info!(
                mib,
                "VICTORY_DSTORAGE_INFLATE_CACHE: inflated zlib requests from files kept in memory, a hit line every 1024 requests"
            );
        }
        mib * MIB / SHARDS
    })
}

/// The budget in MiB a value of the switch gives: a whole number up to
/// [`MOST_MIB`], else 0.
fn budget_mib(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(MOST_MIB)
}

fn shard(key: &Key) -> &'static Mutex<Shard> {
    static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    let seed = key.offset ^ key.generation.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    &shards[(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60) as usize]
}

/// The bytes kept under `key`, if any (counted).
pub(super) fn get(key: &Key) -> Option<Arc<Vec<u8>>> {
    let hit = shard(key).lock().unwrap_or_else(|e| e.into_inner()).get(key);
    count(hit.as_ref().map(|bytes| bytes.len()));
    hit
}

/// Keeps `bytes` under `key`, within `budget` (a shard's).
pub(super) fn keep(key: Key, bytes: Arc<Vec<u8>>, budget: usize) {
    shard(&key).lock().unwrap_or_else(|e| e.into_inner()).insert(key, bytes, budget);
}

/// Counts a request asked about: `hit` the bytes found. A line every 1,024.
fn count(hit: Option<usize>) {
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if let Some(bytes) = hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(bytes as u64, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests.is_multiple_of(1024) {
        tracing::info!(
            requests,
            hits = HITS.load(Relaxed),
            reused_mib = BYTES.load(Relaxed) >> 20,
            "dstorage: inflate cache (VICTORY_DSTORAGE_INFLATE_CACHE)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: u64) -> Key {
        Key { generation: i, offset: 0, source: 4, size: 8 }
    }

    #[test]
    fn the_budget_is_whole_mib_up_to_its_bound_and_off_otherwise() {
        assert_eq!(budget_mib(None), 0);
        assert_eq!(budget_mib(Some("")), 0);
        assert_eq!(budget_mib(Some("x")), 0);
        assert_eq!(budget_mib(Some(" 256 ")), 256);
        assert_eq!(budget_mib(Some("99999")), MOST_MIB);
    }

    #[test]
    fn only_requests_of_4_kib_to_4_mib_are_kept() {
        assert!(!Key::fits(4095));
        assert!(Key::fits(4096));
        assert!(Key::fits(4 * MIB));
        assert!(!Key::fits(4 * MIB + 1));
    }

    #[test]
    fn the_clock_keeps_entries_used_since_and_held_copies_outlive_eviction() {
        let mut cache = Shard::default();
        for i in 0..2 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16);
        }
        let held = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16);
        assert!(cache.get(&key(1)).is_none(), "the one not used since goes");
        assert!(cache.get(&key(0)).is_some(), "the one used since stays");
        for i in 3..9 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16);
        }
        assert_eq!(held.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }

    #[test]
    fn a_key_is_charged_once_and_too_large_a_value_is_not_kept() {
        let mut cache = Shard::default();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8);
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        assert!(cache.get(&Key { offset: 65536, ..key(1) }).is_none());
        assert!(cache.get(&Key { source: 5, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8);
        assert!(cache.get(&key(3)).is_none());
        assert!(cache.get(&key(1)).is_some());
    }
}
