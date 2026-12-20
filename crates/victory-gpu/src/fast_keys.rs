//! mac: quicker keys on the recording path (`VICTORY_FAST_KEYS=1`, off by
//! default; stage 1, items 2 and 3 of `frame_anatomy.md`).
//!
//! The profile of the recording threads (11 December) put 7.3 ms of thread
//! time a frame in the search of the placed views' shapes
//! (`descriptor::inline`: a `BTreeMap` whose key of 29 words is compared at
//! every level of the tree, behind a read lock), and 5 ms in SipHash, the
//! standard maps' hash, over keys of one word. With the switch:
//!
//! - a shape is looked up first in a one-entry cache of the thread's last
//!   shape (numbers are never given again, so it cannot be stale), then in
//!   a hash map of the shapes kept beside the tree ([`WordHash`]);
//! - the maps built with [`Keys`] hash with [`WordHash`], a multiply and
//!   rotate per word (as rustc's FxHash) and splitmix64's mix at the end,
//!   in place of SipHash. The maps (11 December profile, 3 ms a frame
//!   of SipHash in the top buckets): the pins of a recorded segment
//!   (`metal::memory`), the uses of wraps by heap chunks and the typed
//!   buffer views (`descriptor::metal`), the textures by memory
//!   (`metal::texture`).
//!
//! Without the switch both go as before: the tree, and SipHash (with fixed
//! keys in place of the standard maps' random ones; the hash's quality is
//! the same, and no map here takes keys from outside the process).

use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

/// Whether `VICTORY_FAST_KEYS=1` (read once; said once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_FAST_KEYS");
        if on {
            tracing::info!(
                "VICTORY_FAST_KEYS=1: placed view shapes looked up by a cache of the thread's last shape and a hash \
                 map, and the recording path's maps hash by multiply and rotate, not SipHash"
            );
        }
        on
    })
}

/// A multiply-and-rotate hash, word by word (rustc's FxHash), mixed at the
/// end: quick, and good enough for keys that are addresses, handles and
/// descriptor words.
#[derive(Clone, Copy, Default)]
pub(crate) struct WordHash(u64);

const SEED: u64 = 0x51_7cc1_b727_220a_95;

impl WordHash {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for WordHash {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            self.add(u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut last = [0u8; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last) ^ (rest.len() as u64) << 59);
        }
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(u64::from(n));
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    /// The product's high bits are the mixed ones, and the maps pick a
    /// bucket by the low bits: an aligned key (an address, a handle)
    /// multiplied keeps its low zero bits. The end is splitmix64's mix, two
    /// multiplies; a turn of the bits alone (rustc-hash 2) left keys 4 KiB
    /// apart in 484 of 1,024 buckets, a folded full multiply (foldhash)
    /// keys 64 KiB apart in 588 (about 647 for a random hash).
    #[inline]
    fn finish(&self) -> u64 {
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// The hasher of a map built with [`Keys`]: SipHash, or [`WordHash`] with
/// the switch.
#[derive(Clone)]
pub(crate) enum KeyHasher {
    Sip(std::hash::DefaultHasher),
    Word(WordHash),
}

impl Hasher for KeyHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        match self {
            KeyHasher::Sip(h) => h.write(bytes),
            KeyHasher::Word(h) => h.write(bytes),
        }
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        match self {
            KeyHasher::Sip(h) => h.write_u32(n),
            KeyHasher::Word(h) => h.write_u32(n),
        }
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        match self {
            KeyHasher::Sip(h) => h.write_u64(n),
            KeyHasher::Word(h) => h.write_u64(n),
        }
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        match self {
            KeyHasher::Sip(h) => h.write_usize(n),
            KeyHasher::Word(h) => h.write_usize(n),
        }
    }

    #[inline]
    fn finish(&self) -> u64 {
        match self {
            KeyHasher::Sip(h) => h.finish(),
            KeyHasher::Word(h) => h.finish(),
        }
    }
}

/// The hash of the recording path's maps: [`WordHash`] with
/// `VICTORY_FAST_KEYS=1`, else SipHash. One map keeps one hash for its
/// life: the switch is read once, before any map hashes.
#[derive(Clone, Copy, Default)]
pub(crate) struct Keys;

impl BuildHasher for Keys {
    type Hasher = KeyHasher;

    #[inline]
    fn build_hasher(&self) -> KeyHasher {
        if on() {
            KeyHasher::Word(WordHash::default())
        } else {
            KeyHasher::Sip(std::hash::DefaultHasher::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{BuildHasherDefault, Hash};

    fn hash_of<T: Hash>(t: &T) -> u64 {
        BuildHasherDefault::<WordHash>::default().hash_one(t)
    }

    #[test]
    fn word_hash_tells_words_apart() {
        let mut seen = std::collections::HashSet::new();
        for k in 0..100_000u64 {
            assert!(seen.insert(hash_of(&(k * 0x1_0000))), "addresses 64 KiB apart collide at {k}");
        }
        assert_ne!(hash_of(&(false, [1u32; 14], [2u32; 14])), hash_of(&(true, [1u32; 14], [2u32; 14])));
        assert_ne!(hash_of(&[1u32, 2, 3]), hash_of(&[1u32, 2, 3, 0]), "the length counts");
        assert_ne!(hash_of(&vec![1u8, 2, 3]), hash_of(&vec![1u8, 2, 3, 0]), "a tail's length counts");
    }

    #[test]
    fn aligned_keys_spread_over_the_low_bits() {
        for shift in [4u32, 12, 16, 24] {
            let buckets: std::collections::HashSet<u64> =
                (0..1024u64).map(|k| hash_of(&(k << shift)) & 1023).collect();
            assert!(buckets.len() > 600, "keys {shift} bits aligned fill {} of 1024 buckets", buckets.len());
        }
    }

    #[test]
    fn maps_with_keys_find_what_they_hold() {
        let mut map: std::collections::HashMap<u64, u64, Keys> = std::collections::HashMap::with_hasher(Keys);
        for k in 0..10_000u64 {
            map.insert(k << 16, k);
        }
        for k in 0..10_000u64 {
            assert_eq!(map.get(&(k << 16)), Some(&k));
        }
        assert_eq!(map.get(&1), None);
    }
}
