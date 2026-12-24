//! mac: a shader-visible title heap's Metal twin (`VICTORY_GPU=metal`): an
//! array of Apple's shader-converter descriptor entries (24 bytes: GPU
//! address, texture view id, metadata) in the title's slot order, in memory
//! of ours wrapped for the GPU. Translated shaders index it at the title's
//! slot positions, as they index the D3D12 path's host heap.
//!
//! Entries come from the views the title's records name (`view_at`): a
//! buffer or constant buffer is its range's GPU address (through the wraps
//! of title memory, `crate::metal::memory`) and size; a sampler, a Metal
//! sampler state (one per distinct description); a texture, its Metal
//! view's id.
//!
//! A view heap's twin also serves shaders that read title memory at
//! addresses they compute: after the title's slots, a pair of entries per
//! wrap and a page table naming them (`crate::metal::pages`), and the view
//! addresses (`victory_shader::emit`, "View addresses"), four dwords per
//! slot as the D3D12 path's host heap keeps them. Draws and dispatches with
//! no view heap bound use a twin of our own with no title slots ([`own`]).
//!
//! As translated shaders expect of the host's heaps (`victory_shader::emit`,
//! "Heap indices" and "Buffer views at computed heap indices"): a view
//! heap's twin has at least `HEAP_VIEWS` entries and a sampler heap's
//! `HEAP_SAMPLERS`, those past the title's slots and the pairs null (the
//! null raw views at `NULL_BUFFER_VIEW` and the index below among them), and
//! a view heap's twin keeps the view-stride table (root SRV `t255`), a dword
//! per index: the stride and integer kind of the buffer view there, 0 for
//! none. Without them shaders indexing the heap read past its end (wild
//! descriptors) and found no buffer view at computed indices.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::{VIEW_TAG, View, view_at};
use crate::metal::pages::{self, Ours, Table};
use crate::metal::{Handle, SamplerArgs};
use crate::object::This;

/// One entry, as the converter's runtime lays it out.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) gpu: u64,
    pub(crate) view: u64,
    pub(crate) metadata: u64,
}

/// Writes a 24-byte converter descriptor entry without exposing a torn
/// `(gpu, metadata)` pair to a concurrently executing GPU shader: zeroes
/// `metadata` first (bounds = 0), updates `view` and `gpu`, then publishes
/// the new `metadata`.
///
/// # Safety
/// `dst` must point to a valid, 8-byte-aligned `Entry` in writable memory.
pub(crate) unsafe fn write_entry(dst: *mut Entry, entry: Entry) {
    // SAFETY: `Entry` is `#[repr(C)]` of three `u64`s (8-byte aligned).
    let words = unsafe { &*(dst.cast::<[AtomicU64; 3]>()) };
    words[2].store(0, Ordering::Release);
    words[1].store(entry.view, Ordering::Release);
    words[0].store(entry.gpu, Ordering::Release);
    words[2].store(entry.metadata, Ordering::Release);
}

/// Sentinel stored in `MetalHeap::keys` by [`forget_uses`] so `mirror` still
/// re-syncs a forgotten slot if the title later writes or clears it, while
/// clean unwritten null slots (`0`) can be skipped without locking.
const FORGOTTEN_KEY: u64 = u64::MAX;

/// A clear can leave the old index and generation behind. Collapse it to the
/// unwritten key so the scan and the fresh read under the stripe lock both
/// need just one comparison with the mirrored key.
#[inline]
fn slot_key(tag: u32, index: u32, generation: u32) -> u64 {
    if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(index) } else { 0 }
}

/// Stripes of per-slot locks on [`MetalHeap`]: concurrent `mirror` calls
/// cannot tear `entries[index]` against `keys[index]`.
const SLOT_LOCKS: usize = 256;
/// Chunk size (`1 << WRAP_CHUNK_SHIFT` = 1,024 slots) used by [`USES`] so
/// per-slot buffer rewrites stay lock-free once their wrap is registered in the
/// chunk, while `forget_uses` only scans chunks that touched the gone wrap.
const WRAP_CHUNK_SHIFT: usize = 10;

/// Metadata collected while building one Metal heap entry (avoids TLS traffic).
#[derive(Default)]
struct SlotMeta {
    wrap_id: u64,
    null_view: u64,
    missed_va: u64,
    texture: Option<Arc<crate::metal::texture::MetalTexture>>,
    depth: Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
    texback: Option<usize>,
    /// A texture view's title resource (0: no texture view), whatever the
    /// view's format, levels or twin: [`MetalHeap::slot_resource`].
    tex_root: u64,
    /// mac: what the slot was made, for the heap sync's counts
    /// (`crate::metal::upload_stats::kind`; log only).
    kind: u8,
    /// mac (`VICTORY_HEAP_SYNC_CACHE=1`, [`made`]): set where the entry may
    /// be kept by its view record: a raw or structured buffer view, or a
    /// constant buffer view, all of whose bytes one wrap holds; the memory
    /// named for the page table at its making (address, bytes).
    named: Option<(u64, u64)>,
    /// mac (`made`, log only): why a buffer or constant buffer view's entry
    /// may not be kept ([`unkept`]; 0: it may, or it is no such view).
    unkept: u8,
    /// `VICTORY_MIPS_ON_CARD`: the view is of a mip handle: which texture its
    /// levels are (`mipcard::shown_and_ident`), and whether the handle showed
    /// none yet (the entry made is null).
    mip: bool,
    mip_ident: u64,
    mip_null: bool,
}

/// Why a buffer or constant buffer view is not kept by its view record
/// (`crate::metal::upload_stats::add_unkept` counts them).
mod unkept {
    /// A typed view: its texture buffer has a life of its own.
    pub(super) const TYPED: u8 = 1;
    /// A wrap holds only the first part of it.
    pub(super) const PART: u8 = 2;
    /// No wrap holds it (yet).
    pub(super) const NO_WRAP: u8 = 3;
}

/// mac: `VICTORY_BUILDING_SHORT=1` (off by default; from arch/ds-queue
/// 53d5201c, its readers' part alone): a heap sync's batch
/// (`MetalHeap::sync_changed`, where it takes `BUILDING` itself) lets the
/// lock go and takes it again about every 256 slots, after
/// noting the uses of the slots made so far.
///
/// Why: an exclusive take (a mapped view entering or going, 197 a frame)
/// waits for the batch to end, and every shared take that comes meanwhile
/// queues behind it: 6.9 of the recording threads' 9.1 ms a frame of waiting
/// (runs p3_1 and p3_c, 14 Dec 2026). The batches held it 4.0 ms a frame in
/// 14.8 holds, 5 ms the longest of a typical window.
///
/// What stays: a slot is made whole under one hold (a release cannot fall
/// between finding its wrap, making the slot and noting the use). What
/// changes: a wrap may be released between two pieces of one batch; the
/// slots made from it earlier in the batch are then made null and listed to
/// be made again, as any slot of a wrap released is.
///
/// Not taken from 53d5201c: `wrap` making its Metal buffer before the lock
/// (0.1 takes a frame in those runs).
fn building_short() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if cfg!(test) && BUILDING_SHORT_TEST.load(Ordering::Relaxed) {
        return true;
    }
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_BUILDING_SHORT");
        if on {
            tracing::info!(
                "VICTORY_BUILDING_SHORT=1: a heap sync lets BUILDING go about every 256 slots (the \"building holds\" line \
                 counts the times)"
            );
        }
        on
    })
}

/// mac: slots made while mapped views enter and leave, many threads at once.
#[cfg(test)]
mod stress;
#[cfg(all(test, windows))]
mod release_bench;

/// Held by each test that turns `VICTORY_MIRROR_VIEW_NOLOCK` on or off for
/// the process (`crate::metal::memory::VIEW_NOLOCK_TEST`), that holds
/// `BUILDING` for long, or that needs it free, so that no two run at once.
/// Why: one of them enters a view from inside a slot's making, which holds
/// `BUILDING` shared; had another turned the switch off just then, the view
/// would take `BUILDING` alone on the thread that holds it, and wait for
/// ever (the descriptor tests hung so, 14 Dec 2026). And one holds it
/// shared with a view waiting to take it alone, for tens of milliseconds:
/// the tests of slots put off, which try to take it and must not fail to,
/// failed whenever they ran in that time.
#[cfg(test)]
static BUILDING_TESTS: Mutex<()> = Mutex::new(());

/// The stress test turns the stalls on ([`stall_point`]).
#[cfg(test)]
pub(crate) static STALLS_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A point between two steps of a slot's making, of a view's entering, or
/// of the forgotten slots' sync, where the stress test (`stress`) makes the
/// thread stand for a while now and then: the steps are nanoseconds apart,
/// and what another thread does between them shows only when one is held
/// there. Nothing outside tests, and nothing in a test that has not turned
/// [`STALLS_TEST`] on.
#[cfg(test)]
pub(crate) fn stall_point() {
    thread_local! {
        static TURN: std::cell::Cell<u64> = const { std::cell::Cell::new(0x9e37_79b9_7f4a_7c15) };
    }
    if !STALLS_TEST.load(Ordering::Relaxed) {
        return;
    }
    let turn = TURN.with(|t| {
        let mut x = t.get() ^ (t.as_ptr() as u64);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        t.set(x);
        x
    });
    // One time in 24 it stands for a while (a few thousand turns of a spin:
    // long enough for a view to enter and wake its slots).
    if turn.is_multiple_of(24) {
        for _ in 0..2_000 + turn % 6_000 {
            std::hint::spin_loop();
        }
    }
}

/// Tests turn the switch on and off for the process.
static BUILDING_SHORT_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// What a test does at each step of a slot that found no wrap
    /// (`MetalHeap::write_made_in_stripe`): called with the step's number on
    /// the thread that makes the slot.
    static MISSED_STOP: std::cell::RefCell<Option<Box<dyn Fn(u8)>>> = const { std::cell::RefCell::new(None) };
}

/// A step of a slot that found no wrap, for the test that lets a view enter
/// at each of them: 0 before the slot notes itself as waiting, 1 once it
/// has, 2 once its key is stored, 3 after its look at the wraps' count.
#[cfg(test)]
fn missed_stop(step: u8) {
    stall_point();
    // Taken out while it runs: what it does may make slots of its own.
    let stop = MISSED_STOP.with(|s| s.borrow_mut().take());
    if let Some(stop) = stop {
        stop(step);
        MISSED_STOP.with(|s| *s.borrow_mut() = Some(stop));
    }
}

/// What a slot is made: its entry and what is written with it
/// ([`MetalHeap::write_made_in_stripe`]).
struct MadeSlot {
    entry: Entry,
    meta: SlotMeta,
    /// The slot's address words, and its stride and kind word.
    words: [u32; 4],
    stride: u32,
    /// Whether the record named a current view (else the slot is unwritten).
    has_view: bool,
    /// `crate::metal::memory::wrap_epoch` before the entry was made.
    epoch_before: u64,
}

/// The CPU-fed texture each slot of a stripe views, by the slot's place
/// among the stripe's slots ([`SlotTextures::place`]): a pointer a slot, no
/// hashing. Grown to the highest slot that held one. Asked as the map it
/// replaces was: by slot index.
struct SlotTextures<T>(Vec<Option<T>>);

impl<T> SlotTextures<T> {
    const fn new() -> Self {
        Self(Vec::new())
    }

    /// Slot `index`'s place among its stripe's slots: the stripes take the
    /// heap's blocks of 256 slots in turn (`(index >> 8) & (SLOT_LOCKS - 1)`),
    /// so a stripe's blocks are every `SLOT_LOCKS`th.
    #[inline]
    fn place(index: u32) -> usize {
        ((index as usize >> 8) / SLOT_LOCKS) << 8 | (index as usize & 0xff)
    }

    #[inline]
    fn get(&self, index: &u32) -> Option<&T> {
        self.0.get(Self::place(*index))?.as_ref()
    }

    /// Slot `index` holds `value` from now on: what it held.
    #[inline]
    fn insert(&mut self, index: u32, value: T) -> Option<T> {
        let at = Self::place(index);
        if self.0.len() <= at {
            self.0.resize_with(at + 1, || None);
        }
        self.0[at].replace(value)
    }

    /// Slot `index` holds nothing from now on: what it held.
    #[inline]
    fn remove(&mut self, index: &u32) -> Option<T> {
        self.0.get_mut(Self::place(*index))?.take()
    }

    /// No slot holds anything from now on: what they held.
    fn take_all(&mut self) -> impl Iterator<Item = T> + use<T> {
        std::mem::take(&mut self.0).into_iter().flatten()
    }
}

#[cfg(test)]
mod slot_textures_tests {
    use super::{SLOT_LOCKS, SlotTextures};
    use std::collections::HashMap;

    /// The stripes' arrays answer as the maps by slot index they replace:
    /// the same answers to the same inserts, removals and lookups, each slot
    /// asked of its own stripe, over slots of every stripe and of several
    /// blocks of one stripe.
    #[test]
    fn the_array_by_slot_answers_as_the_map_by_slot_index_did() {
        let stripe_of = |index: u32| (index as usize >> 8) & (SLOT_LOCKS - 1);
        let mut arrays: Vec<SlotTextures<u64>> = (0..SLOT_LOCKS).map(|_| SlotTextures::new()).collect();
        let mut maps: Vec<HashMap<u32, u64>> = (0..SLOT_LOCKS).map(|_| HashMap::new()).collect();
        // Slots up to five blocks of every stripe, and the last slot of a heap of a million.
        let slots = (SLOT_LOCKS as u32 * 256 * 5).max(1 << 12);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for step in 0..200_000u64 {
            let r = next();
            let index = if r & 0xff == 0 { 999_999 } else { (r >> 8) as u32 % slots };
            let s = stripe_of(index);
            match (r >> 40) % 4 {
                0 | 1 => assert_eq!(arrays[s].insert(index, step), maps[s].insert(index, step), "insert at {index}"),
                2 => assert_eq!(arrays[s].remove(&index), maps[s].remove(&index), "remove at {index}"),
                _ => assert_eq!(arrays[s].get(&index), maps[s].get(&index), "get at {index}"),
            }
        }
        // What is left is the same, slot by slot, and nothing else is held.
        let mut held = 0usize;
        for index in (0..slots).chain([999_999]) {
            let s = stripe_of(index);
            assert_eq!(arrays[s].get(&index), maps[s].get(&index), "left at {index}");
            held += usize::from(arrays[s].get(&index).is_some());
        }
        assert_eq!(held, maps.iter().map(HashMap::len).sum::<usize>());
        assert_eq!(arrays.iter().map(|a| a.0.iter().flatten().count()).sum::<usize>(), held);
        assert!(held > 1000, "the test holds something: {held}");
        // Taken all at once (a heap's end), they are what the maps hold, and the arrays hold nothing more.
        let mut taken: Vec<u64> = arrays.iter_mut().flat_map(|a| a.take_all().collect::<Vec<_>>()).collect();
        let mut expected: Vec<u64> = maps.iter().flat_map(|m| m.values().copied()).collect();
        taken.sort_unstable();
        expected.sort_unstable();
        assert_eq!(taken, expected);
        assert!(arrays.iter().all(|a| a.0.is_empty()));
    }

    /// Two slots of one stripe never share a place, and a stripe's places
    /// are as many as its slots.
    #[test]
    fn a_slots_place_is_its_own_in_its_stripe() {
        let slots = SLOT_LOCKS as u32 * 256 * 3;
        let mut taken = vec![vec![false; 256 * 3]; SLOT_LOCKS];
        for index in 0..slots {
            let stripe = (index as usize >> 8) & (SLOT_LOCKS - 1);
            let place = SlotTextures::<u64>::place(index);
            assert!(place < 256 * 3, "slot {index} at {place}");
            assert!(!std::mem::replace(&mut taken[stripe][place], true), "slot {index} shares place {place}");
        }
    }
}

/// mac: `VICTORY_HEAP_SYNC_CACHE=1` (off by default): what a buffer or
/// constant buffer view was made is kept by its view record (index and
/// generation), and a heap sync that finds a changed slot naming a record
/// kept writes the slot from it: no view pinned, no buffer or wrap looked
/// up, no address words made again.
///
/// Why: the title writes its tables anew each frame from the same views:
/// 81 % of the records a heap sync made into a slot it had made within the
/// last 8 frames, and of 57,500 changed slots a frame 48,500 were buffers
/// and constants (run morn_1, 14 Dec 2026, 9586f6d4).
///
/// What is kept ([`Made`]): only an entry that depends on nothing but the
/// view and the wrap its memory lies in: a buffer or constant buffer view
/// whose whole range one wrap holds, raw or structured (the stand-in
/// texture buffer for typed accesses lives for the run). Not kept: texture
/// views (the texture may be remade, promoted or evicted, and a slot's
/// making marks and lists it), samplers, typed buffer views (their texture
/// buffers and shadows have a life of their own), a view no wrap holds yet
/// or holds in part, and null views.
///
/// When a kept one goes:
/// - its wrap is released ([`wrap_gone`]): the wrap's GPU addresses are
///   gone. Each kept entry carries the count of wraps released when it was
///   made or last found good; one found later is good only if its wrap is
///   not among those released since ([`made::RELEASED`] of them are
///   remembered: with more since, it goes);
/// - its view's resource is released (`super::forget`): the record's
///   generation is spent, and the entry is taken out by its key;
/// - another record takes its place in the table.
mod made {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    use super::Entry;

    /// Whether the switch is on (read once, said once).
    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        if cfg!(test) && TEST_ON.load(Ordering::Relaxed) {
            return true;
        }
        *ON.get_or_init(|| {
            let on = crate::switch::on("VICTORY_HEAP_SYNC_CACHE");
            if on {
                tracing::info!(
                    "VICTORY_HEAP_SYNC_CACHE=1: a heap sync writes a changed slot from what its buffer or constant buffer \
                     view was made before, kept by view record until its wrap or its resource is released (the frame \
                     line's \"metal heap sync split\")"
                );
            }
            on
        })
    }

    /// Tests turn the switch on for the process.
    pub(super) static TEST_ON: AtomicBool = AtomicBool::new(false);

    /// What a view record was made, to write a slot from.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Made {
        /// The view record: generation << 32 | index (never 0).
        pub(super) key: u64,
        /// [`released`] when it was made or last found good.
        pub(super) seq: u64,
        pub(super) entry: Entry,
        /// The slot's address words and its stride and kind word.
        pub(super) words: [u32; 4],
        pub(super) stride: u32,
        /// The wrap its memory lies in (never 0) and the stand-in the slot
        /// takes when the wrap goes.
        pub(super) wrap_id: u64,
        pub(super) null_view: u64,
        /// The memory named for the page table at each making: address, bytes.
        pub(super) named: (u64, u64),
        /// `crate::metal::upload_stats::kind`.
        pub(super) kind: u8,
    }

    const SLOTS: usize = 1 << 17;

    fn table() -> &'static [Mutex<Option<Made>>] {
        static TABLE: OnceLock<Box<[Mutex<Option<Made>>]>> = OnceLock::new();
        TABLE.get_or_init(|| (0..SLOTS).map(|_| Mutex::new(None)).collect())
    }

    fn place(key: u64) -> &'static Mutex<Option<Made>> {
        &table()[(key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & (SLOTS - 1)]
    }

    /// The wraps released last, by their turn ([`released`] modulo this).
    pub(super) const RELEASED: usize = 256;
    static RING: [AtomicU64; RELEASED] = [const { AtomicU64::new(0) }; RELEASED];
    static SEQ: AtomicU64 = AtomicU64::new(0);
    static RELEASING: Mutex<()> = Mutex::new(());

    /// Wraps released so far.
    pub(super) fn released() -> u64 {
        SEQ.load(Ordering::Acquire)
    }

    /// Wrap `wrap_id` is released: an entry made from it is no longer good.
    pub(super) fn wrap_gone(wrap_id: u64) {
        let _one = RELEASING.lock().unwrap_or_else(|e| e.into_inner());
        let seq = SEQ.load(Ordering::Acquire);
        RING[seq as usize % RELEASED].store(wrap_id, Ordering::Release);
        SEQ.store(seq + 1, Ordering::Release);
    }

    /// Whether wrap `wrap_id`, there when [`released`] was `since`, is still
    /// there as far as is remembered: not among the wraps released from then
    /// on, all of which are still remembered; and the count now.
    fn wrap_there(wrap_id: u64, since: u64) -> (bool, u64) {
        let now = released();
        if now.wrapping_sub(since) > RELEASED as u64 {
            return (false, now);
        }
        let gone = (since..now).any(|seq| RING[seq as usize % RELEASED].load(Ordering::Acquire) == wrap_id);
        // More released meanwhile may have taken the places just read.
        (!gone && released().wrapping_sub(since) <= RELEASED as u64, now)
    }

    /// What the view record `key` was made, if it is kept and still good;
    /// one no longer good is taken out (`stale` then counts it).
    pub(super) fn get(key: u64, stale: &mut u64) -> Option<Made> {
        let mut kept = place(key).lock().unwrap_or_else(|e| e.into_inner());
        let made = kept.as_mut().filter(|m| m.key == key)?;
        if made.seq != released() {
            let (there, now) = wrap_there(made.wrap_id, made.seq);
            if !there {
                *kept = None;
                *stale += 1;
                return None;
            }
            made.seq = now;
        }
        Some(*made)
    }

    /// Keeps `made` (in the place of whatever record was there).
    pub(super) fn put(made: Made) {
        *place(made.key).lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
    }

    /// The view record `key` is spent (its resource released): not kept.
    pub(super) fn forget(key: u64) {
        let mut kept = place(key).lock().unwrap_or_else(|e| e.into_inner());
        if kept.as_ref().is_some_and(|m| m.key == key) {
            *kept = None;
        }
    }

    /// Held by each test that keeps a record and then looks for it: one of
    /// them releases more wraps than are remembered ([`RELEASED`]), after
    /// which a record another has just kept cannot be told good and is taken
    /// out (`a_record_kept_is_found_…` failed so in two runs of five of the
    /// tests under "metal::", 14 Dec 2026).
    #[cfg(test)]
    pub(super) static RING_TESTS: Mutex<()> = Mutex::new(());

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Records and wraps of these tests' own (other tests make slots and release wraps meanwhile).
        fn made(key: u64, wrap_id: u64) -> Made {
            Made {
                key,
                seq: released(),
                entry: Entry { gpu: key ^ 0x55, view: 7, metadata: 64 },
                words: [1, 2, 3, 4],
                stride: 16,
                wrap_id,
                null_view: 9,
                named: (0x1000, 64),
                kind: crate::metal::upload_stats::kind::BUFFER,
            }
        }

        #[test]
        fn a_record_kept_is_found_until_its_resource_or_its_wrap_is_released() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            let (a, b, c) = (0xfff1_0000_0000_0011u64, 0xfff1_0000_0000_0012u64, 0xfff1_0000_0000_0013u64);
            let (wrap_a, wrap_b) = (0xfff1_0000_0000_00a0u64, 0xfff1_0000_0000_00b0u64);
            let mut stale = 0;
            assert_eq!(get(a, &mut stale), None, "never made");
            put(made(a, wrap_a));
            put(made(b, wrap_b));
            put(made(c, wrap_a));
            assert_eq!(get(a, &mut stale).map(|m| (m.key, m.entry.gpu, m.wrap_id)), Some((a, a ^ 0x55, wrap_a)));
            // Its resource released: that record alone goes.
            forget(a);
            assert_eq!(get(a, &mut stale), None);
            assert!(get(b, &mut stale).is_some() && get(c, &mut stale).is_some());
            forget(0xfff1_0000_0000_0099);
            assert_eq!(stale, 0);
            // Another wrap released: both stay, found good as of now.
            wrap_gone(0xfff1_0000_0000_00c0);
            assert!(get(b, &mut stale).is_some() && get(c, &mut stale).is_some(), "their wraps are there");
            assert_eq!(stale, 0);
            // Its wrap released: every record made from it goes, the others stay.
            put(made(a, wrap_a));
            wrap_gone(wrap_a);
            assert_eq!(get(a, &mut stale), None);
            assert_eq!(get(c, &mut stale), None);
            assert_eq!(stale, 2);
            assert!(get(b, &mut stale).is_some());
            // Made again from the wrap that came in its place, it is found again.
            put(made(a, 0xfff1_0000_0000_00a1));
            assert!(get(a, &mut stale).is_some());
            forget(a);
            forget(b);
        }

        #[test]
        fn a_record_not_looked_at_while_more_wraps_went_than_are_remembered_goes() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            let (d, wrap_d) = (0xfff2_0000_0000_0021u64, 0xfff2_0000_0000_00d0u64);
            let mut stale = 0;
            put(made(d, wrap_d));
            // (Half of what is remembered: other tests may release wraps of theirs meanwhile.)
            for i in 0..RELEASED as u64 / 2 {
                wrap_gone(0xfff2_0000_0001_0000 + i);
            }
            assert!(get(d, &mut stale).is_some(), "fewer than are remembered, none of them its own");
            for i in 0..=RELEASED as u64 {
                wrap_gone(0xfff2_0000_0002_0000 + i);
            }
            assert_eq!(get(d, &mut stale), None, "one more than is remembered: it cannot be told");
            assert_eq!(stale, 1);
            assert_eq!(get(d, &mut stale), None, "taken out");
            assert_eq!(stale, 1);
        }

        #[test]
        fn a_wrap_released_before_a_record_was_made_from_its_successor_does_not_take_it() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            let (e, wrap_e) = (0xfff3_0000_0000_0031u64, 0xfff3_0000_0000_00e0u64);
            let mut stale = 0;
            // The count is read before the entry is made (`MetalHeap::write_view_in_stripe`): a wrap
            // released between the two is looked for at the next finding.
            let before = released();
            wrap_gone(wrap_e);
            put(Made { seq: before, ..made(e, wrap_e) });
            assert_eq!(get(e, &mut stale), None, "its wrap went after the count was read");
            put(made(e, wrap_e));
            assert!(get(e, &mut stale).is_some(), "made after it went: another wrap of that id is not the one released");
            forget(e);
        }

        #[test]
        fn another_record_at_the_same_place_takes_it() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            let f = 0xfff4_0000_0000_0041u64;
            let other = (1u64..).map(|i| 0xfff4_0001_0000_0000 + i).find(|&k| std::ptr::eq(place(k), place(f))).unwrap();
            let mut stale = 0;
            put(made(f, 0xfff4_0000_0000_00f0));
            put(made(other, 0xfff4_0000_0000_00f0));
            assert_eq!(get(f, &mut stale), None);
            assert!(get(other, &mut stale).is_some());
            assert_eq!(stale, 0);
            forget(other);
        }
    }
}

/// What a view heap's slot names, for the dry run of compute waves
/// (`crate::metal::barrier_stats`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotResource {
    /// A null or unwritten slot: reads give zeros, writes go nowhere.
    Null,
    /// A buffer view: its GPU address and bytes.
    Buffer(u64, u64),
    /// A texture view: its title resource.
    Texture(u64),
    /// Not known (past the heap, a slot whose wrap was forgotten).
    Unknown,
}

/// A title heap's Metal twin.
pub(crate) struct MetalHeap {
    sampler: bool,
    count: u32,
    entries: *mut Entry,
    bytes: usize,
    handle: Handle,
    /// The record key each slot was made from (generation << 32 | index;
    /// 0: null or never made).
    keys: Box<[AtomicU64]>,
    /// The wrap instance id currently referenced by each slot (0 if none),
    /// and the stand-in texture buffer id used if that wrap is forgotten.
    slot_wraps: Box<[AtomicU64]>,
    slot_nulls: Box<[AtomicU64]>,
    /// Per-chunk 8-entry lock-free cache of `wrap_id`s already registered in
    /// [`USES`] for `(self, chunk)` (`Release`-stored only after `USES` insert).
    chunk_seen: Box<[[AtomicU64; 8]]>,
    /// Per-slot stripe locks guarding `entries`/`addresses`/`strides`/`keys`
    /// and the currently-bound CPU-fed texture per slot (for `live_slots`).
    ///
    /// mac: the textures in an array by slot ([`SlotTextures`]), where a
    /// map by slot index was hashed into for every slot that gains, loses
    /// or changes its texture (a heap sync's changed texture slots).
    slot_locks: Box<[Mutex<SlotTextures<Arc<crate::metal::texture::MetalTexture>>>]>,
    /// Lock-free bitset mirroring the slots held in `slot_locks` so non-texture slots skip the lookup.
    tex_bits: Box<[AtomicU64]>,
    /// mac (`crate::metal::cpu_pictures`): of those, the slots whose texture
    /// the lists that read it bring up to date ([`MetalHeap::picture_at`]).
    picture_bits: Box<[AtomicU64]>,
    /// The frame of the last whole scan.
    scanned: AtomicU64,
    /// Slots made null by [`forget_uses`] waiting to be re-mirrored once new
    /// wraps arrive, and the wrap epoch when we last checked them.
    forgotten: Mutex<Vec<u32>>,
    forgotten_epoch: AtomicU64,
    /// A view heap's page table, view addresses and view marks.
    memory: Option<(Arc<Table>, Ours, Ours)>,
    /// A view heap's view-stride table.
    strides: Option<Ours>,
    /// Slots currently viewing a depth/stencil texture: `(texture, unordered)`.
    depth_slots: RwLock<HashMap<u32, (Arc<crate::metal::texture::MetalTexture>, bool)>>,
    /// Lock-free bitset mirroring keys in `depth_slots` so non-depth slots skip locking.
    depth_bits: Box<[AtomicU64]>,
    /// Slots holding an unordered view of a texture kind named by `crate::texback`.
    texback_slots: RwLock<HashMap<u32, usize>>,
    /// Lock-free bitset mirroring keys in `texback_slots`.
    texback_bits: Box<[AtomicU64]>,
    /// Log only, with `VICTORY_METAL_WAVE_DRY_RUN=1` (none otherwise): per
    /// slot, the title resource of the texture it views (`SlotMeta::tex_root`).
    slot_tex_root: Option<Box<[AtomicU64]>>,
    /// mac (`VICTORY_MIRROR_PUT_OFF=1`, `crate::put_off`): changed slots a
    /// recording thread put off, `(index, record address)`, for the next heap
    /// sync ([`MetalHeap::sync_put_off`]).
    put_off: Mutex<Vec<(u32, u64)>>,
    /// mac (`crate::put_off`): held from taking the slots put off to having
    /// made them, so that a heap sync never finds the list empty while
    /// another thread still makes the slots it took (and its submission
    /// goes ahead of them).
    draining: Mutex<()>,
    /// Slots with an entry the GPU has yet to write ([`MetalHeap::set`]), a
    /// bit each: every later entry of such a slot goes the same way.
    late_bits: Box<[AtomicU64]>,
    /// Its late entries no submission wrote, which the CPU did ([`written`]).
    late_missed: AtomicU64,
    /// `VICTORY_MIPS_ON_CARD`: the [`SlotMeta::mip_ident`] of the mip handle's
    /// texture each slot shows (0: none, or another view); empty for samplers
    /// and without the switch.
    slot_mip_idents: Box<[AtomicU64]>,
}

/// mac (`crate::put_off`): what a draw needs at once of a slot put off: the
/// depth texture it views `(texture, unordered)` ([`MetalHeap::depth_at`]),
/// the copy-back texture it writes ([`MetalHeap::texback_at`]) and the
/// picture of the CPU's it reads ([`MetalHeap::picture_at`]).
#[derive(Default)]
pub(crate) struct PutOffUse {
    pub(crate) depth: Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
    pub(crate) texback: Option<This>,
    pub(crate) picture: Option<Arc<crate::metal::texture::MetalTexture>>,
}

// SAFETY: the entries are plain memory written slot by slot; the handle is a
// retained Metal object.
unsafe impl Send for MetalHeap {}
// SAFETY: as above.
unsafe impl Sync for MetalHeap {}

impl MetalHeap {
    /// A twin of `count` slots, all null. Returned in `Arc` so its address is
    /// fixed in memory before any slot registers itself in [`USES`].
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Arc<MetalHeap>> {
        let m = crate::metal::metal()?;
        // A view heap's pairs after its slots (`crate::metal::pages`), below
        // the null views; at least as many entries as shaders may index.
        let (views, samplers) = (victory_shader::emit::HEAP_VIEWS as usize, victory_shader::emit::HEAP_SAMPLERS as usize);
        let entries_count = if sampler {
            (count as usize).max(samplers)
        } else {
            let pairs_end = count as usize + pages::PAIR_ENTRIES as usize;
            if pairs_end > victory_shader::emit::NULL_BUFFER_VIEW as usize - 1 {
                tracing::warn!(count, "metal: a view heap too large for its pairs below the null views");
            }
            pairs_end.max(views)
        };
        let bytes = (entries_count * size_of::<Entry>()).next_multiple_of(1 << 16);
        // SAFETY: a fresh, zeroed allocation of ours.
        let entries = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<Entry>();
        if entries.is_null() {
            return None;
        }
        let Some(w) = m.wrap(entries.cast(), bytes) else {
            // SAFETY: ours, unused.
            unsafe { VirtualFree(entries.cast(), 0, MEM_RELEASE) };
            return None;
        };
        let keys = (0..count).map(|_| AtomicU64::new(0)).collect();
        let slot_wraps = (0..count).map(|_| AtomicU64::new(0)).collect();
        let slot_nulls = (0..count).map(|_| AtomicU64::new(0)).collect();
        let chunks = (count as usize).div_ceil(1 << WRAP_CHUNK_SHIFT);
        let chunk_seen = (0..chunks).map(|_| [const { AtomicU64::new(0) }; 8]).collect();
        // Every entry a null one to begin with: the title's unwritten slots
        // and indices past them read as the console reads zeroed
        // descriptors (nothing, of any type), where an entry of zeros names
        // texture or sampler id 0, which faults the GPU.
        let null = unwritten(sampler);
        for i in 0..entries_count {
            // SAFETY: inside the entries.
            unsafe { entries.add(i).write(null) };
        }
        let mut heap = MetalHeap {
            sampler,
            count,
            entries,
            bytes,
            handle: w.handle,
            keys,
            slot_wraps,
            slot_nulls,
            chunk_seen,
            slot_locks: (0..SLOT_LOCKS).map(|_| Mutex::new(SlotTextures::new())).collect(),
            tex_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            picture_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            scanned: AtomicU64::new(u64::MAX),
            forgotten: Mutex::new(Vec::new()),
            forgotten_epoch: AtomicU64::new(0),
            memory: None,
            strides: None,
            depth_slots: RwLock::new(HashMap::new()),
            depth_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            texback_slots: RwLock::new(HashMap::new()),
            texback_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            slot_tex_root: (!sampler && crate::metal::barrier_stats::wave_dry()).then(|| (0..count).map(|_| AtomicU64::new(0)).collect()),
            put_off: Mutex::new(Vec::new()),
            draining: Mutex::new(()),
            late_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            late_missed: AtomicU64::new(0),
            slot_mip_idents: if sampler || !crate::mips::on() { Box::default() } else { (0..count).map(|_| AtomicU64::new(0)).collect() },
        };
        if !sampler {
            // The null views shaders read where a slot holds no buffer view:
            // null raw views with a stand-in for typed accesses (a texture
            // buffer id 0 faults the GPU).
            // (mac: with `pages::null_guard` over memory of ours, the
            // unordered one's scratch: address 0 faults without bounds checks.)
            for (i, unordered) in [(victory_shader::emit::NULL_BUFFER_VIEW - 1, true), (victory_shader::emit::NULL_BUFFER_VIEW, false)] {
                let null = Entry { gpu: pages::null_gpu(unordered), view: stand_in(0).unwrap_or(0), metadata: 0 };
                if (i as usize) < entries_count {
                    // SAFETY: inside the entries.
                    unsafe { entries.add(i as usize).write(null) };
                }
            }
            // Pairs are raw buffer views: stride 4.
            heap.strides = Ours::new((entries_count * 4).next_multiple_of(1 << 16));
            if let Some(strides) = &heap.strides {
                for i in count as usize..(count as usize + pages::PAIR_ENTRIES as usize).min(entries_count) {
                    // SAFETY: inside the table, a dword per entry.
                    unsafe { strides.at.cast::<u32>().add(i).write(4) };
                }
            }
            let addresses = Ours::new((entries_count * 16).next_multiple_of(1 << 16));
            let marks = pages::unmarked(entries_count);
            heap.memory = pages::table(entries, count).zip(addresses).zip(marks).map(|((t, a), m)| (t, a, m));
            if heap.memory.is_none() {
                tracing::warn!(count, "metal: no page table for a view heap: its title memory reads read 0");
            }
        }
        let heap = Arc::new(heap);
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(Arc::as_ptr(&heap) as usize, Arc::downgrade(&heap));
        Some(heap)
    }

    /// A view heap's page table and view addresses (GPU addresses, the
    /// root SRVs `t0` and `t1` in the memory space).
    pub(crate) fn memory(&self) -> Option<(u64, u64)> {
        self.memory.as_ref().map(|(t, a, _)| (t.gpu(), a.gpu))
    }

    /// A view heap's view-stride table (GPU address, the root SRV `t255`).
    pub(crate) fn strides(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.gpu)
    }

    /// A view heap's view marks (GPU address, the root SRV `VIEW_MARKS` in
    /// the memory space): none marks anything on Metal.
    pub(crate) fn marks(&self) -> Option<u64> {
        self.memory.as_ref().map(|(_, _, m)| m.gpu)
    }

    /// A view heap's index of wrap `id`'s raw SRV (its UAV is next), else
    /// of the null pair (`crate::metal::pages`).
    pub(crate) fn pair_index(&self, id: Option<u32>) -> Option<u32> {
        self.memory.as_ref().map(|(t, _, _)| t.pair_index(id))
    }

    /// Where a view heap's pairs start among its entries.
    pub(crate) fn pair_first(&self) -> Option<u32> {
        self.memory.as_ref().map(|(t, _, _)| t.first())
    }

    /// The Metal buffer of its entries, to bind at buffer 0 or 1.
    pub(crate) fn handle(&self) -> Handle {
        self.handle
    }

    /// Log only (`VICTORY_METAL_WAVE_DRY_RUN=1`, `crate::metal::barrier_stats`):
    /// what slot `index` names now, read without its lock (a slot being
    /// written while a list that binds it is recorded is the title's race).
    pub(crate) fn slot_resource(&self, index: u32) -> SlotResource {
        let idx = index as usize;
        let Some(roots) = self.slot_tex_root.as_ref().filter(|_| idx < self.count as usize) else {
            return SlotResource::Unknown;
        };
        match self.keys[idx].load(Ordering::Acquire) {
            0 => return SlotResource::Null,
            FORGOTTEN_KEY => return SlotResource::Unknown,
            _ => {}
        }
        let root = roots[idx].load(Ordering::Relaxed);
        if root != 0 {
            return SlotResource::Texture(root);
        }
        // SAFETY: inside our entries, which live as long as `self`; plain words.
        let e = unsafe { self.entries.add(idx).read_volatile() };
        // A null view (of a null resource, or of a texture that is not there): memory of ours.
        if e.gpu != 0 && (e.gpu == pages::null_gpu(false) || e.gpu == pages::null_gpu(true)) {
            return SlotResource::Null;
        }
        // A buffer view's entry: its GPU address, and its bytes in the low half of the metadata.
        let bytes = e.metadata & 0xffff_ffff;
        if e.gpu != 0 && bytes != 0 { SlotResource::Buffer(e.gpu, bytes) } else { SlotResource::Unknown }
    }

    /// If slot `index` views a depth/stencil texture, returns `(texture, unordered)`.
    pub(crate) fn depth_at(&self, index: u32) -> Option<(Arc<crate::metal::texture::MetalTexture>, bool)> {
        let idx = index as usize;
        if idx >= self.count as usize || (self.depth_bits[idx >> 6].load(Ordering::Acquire) & (1u64 << (idx & 63))) == 0 {
            return None;
        }
        self.depth_slots.read().unwrap_or_else(|e| e.into_inner()).get(&index).cloned()
    }

    /// mac (`crate::metal::cpu_pictures`): if slot `index` views a picture the
    /// title's processor draws, that one.
    #[inline]
    pub(crate) fn picture_at(&self, index: u32) -> Option<Arc<crate::metal::texture::MetalTexture>> {
        let i = index as usize;
        if i >= self.count as usize || (self.picture_bits[i >> 6].load(Ordering::Acquire) & (1u64 << (i & 63))) == 0 {
            return None;
        }
        self.slot_locks[(i >> 8) & (SLOT_LOCKS - 1)].lock().unwrap_or_else(|e| e.into_inner()).get(&index).cloned()
    }

    /// Notes for [`MetalHeap::picture_at`] what slot `i` shows from here
    /// (`None`: no texture). The caller holds the slot's stripe.
    fn note_picture(&self, i: usize, shows: Option<&Arc<crate::metal::texture::MetalTexture>>) {
        let (bits, bit) = (&self.picture_bits[i >> 6], 1u64 << (i & 63));
        if shows.is_some_and(|t| t.picture) {
            bits.fetch_or(bit, Ordering::Release);
        } else if bits.load(Ordering::Relaxed) & bit != 0 {
            bits.fetch_and(!bit, Ordering::Release);
        }
    }

    /// If slot `index` holds an unordered view of a `crate::texback` texture, returns its title resource.
    pub(crate) fn texback_at(&self, index: u32) -> Option<This> {
        let idx = index as usize;
        if idx >= self.count as usize || (self.texback_bits[idx >> 6].load(Ordering::Acquire) & (1u64 << (idx & 63))) == 0 {
            return None;
        }
        self.texback_slots.read().unwrap_or_else(|e| e.into_inner()).get(&index).map(|&r| r as This)
    }

    /// Makes every slot's entry again where its record changed: slot `i`'s
    /// record at `start + i * step`.
    pub(crate) fn scan(&self, start: u64, step: u64) {
        // Check region readability with `source_region` (one `VirtualQuery` per
        // committed region instead of a `ReadProcessMemory` syscall per 64 KiB page).
        let mut reg_end = 0u64;
        let mut reg_ok = false;
        for i in 0..self.count {
            let at = start + u64::from(i) * step;
            if at >= reg_end {
                let (end, ok) = crate::host::source_region(at as usize);
                reg_end = end as u64;
                reg_ok = ok;
            }
            if reg_ok {
                self.mirror(i, at);
            }
        }
    }

    /// Re-mirrors any slots forgotten by [`forget_uses`] once new wraps have
    /// arrived since the last check.
    pub(crate) fn sync_forgotten(&self, start: u64, step: u64) {
        let epoch = crate::metal::memory::wrap_epoch();
        if self.forgotten_epoch.load(Ordering::Acquire) == epoch {
            return;
        }
        #[cfg(test)]
        stall_point();
        let mut slots = {
            let mut list = self.forgotten.lock().unwrap_or_else(|e| e.into_inner());
            if list.is_empty() {
                self.forgotten_epoch.store(epoch, Ordering::Release);
                return;
            }
            self.forgotten_epoch.store(epoch, Ordering::Release);
            std::mem::take(&mut *list)
        };
        slots.sort_unstable();
        slots.dedup();
        #[cfg(test)]
        stall_point();
        let mut reg_end = 0u64;
        let mut reg_ok = false;
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for i in slots {
            if i >= self.count {
                continue;
            }
            let at = start + u64::from(i) * step;
            if at >= reg_end {
                let (end, ok) = crate::host::source_region(at as usize);
                reg_end = end as u64;
                reg_ok = ok;
            }
            if reg_ok {
                match ranges.last_mut() {
                    Some((_, last)) if *last == i => *last = i + 1,
                    _ => ranges.push((i, i + 1)),
                }
            }
        }
        if !ranges.is_empty() {
            self.sync_ranges(&ranges, start, step);
        }
    }

    /// Whether frame `frame` has not had its whole scan yet (and takes it).
    pub(crate) fn scan_due(&self, frame: u64) -> bool {
        self.scanned.swap(frame, Ordering::Relaxed) != frame
    }

    /// Lock-free check whether slot `index` at `handle` differs from its mirrored key.
    #[inline]
    pub(crate) fn needs_mirror(&self, index: u32, handle: u64) -> bool {
        if index >= self.count {
            return false;
        }
        // SAFETY: the caller passes a mapped descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        slot_key(tag, i, generation) != self.keys[index as usize].load(Ordering::Acquire)
    }

    /// Mirrors a batch of changed `(index, handle)` slots, sorting by slot index
    /// so adjacent slots in the same stripe share one stripe lock, one `VIEWS`
    /// read lock, one `WrapCacheGuard`, and one sharded `USES` update.
    ///
    /// mac: with `VICTORY_MIRROR_PUT_OFF=1` (`crate::put_off`), when
    /// `BUILDING` is busy the batch is put off to the next heap sync instead,
    /// and what the draw needs of its slots at once is returned, one per
    /// distinct slot; `None`: the slots were made, so [`Self::depth_at`] and
    /// [`Self::texback_at`] tell.
    pub(crate) fn sync_indices(&self, slots: &mut [(u32, u64)]) -> Option<Vec<PutOffUse>> {
        self.sync_indices_with(slots, crate::put_off::on())
    }

    /// [`Self::sync_indices`], putting off or not as `put_off` says.
    fn sync_indices_with(&self, slots: &mut [(u32, u64)], put_off: bool) -> Option<Vec<PutOffUse>> {
        if slots.is_empty() {
            return None;
        }
        // mac: a recording thread's mirroring (`VICTORY_MIRROR_COVER=1`, counts only).
        let _recording = crate::mirror_cover::Recording::enter();
        let mut w = slots.len();
        if slots.len() > 1 {
            slots.sort_unstable_by_key(|&(idx, _)| idx);
            w = 1usize;
            for r in 1..slots.len() {
                if slots[r].0 != slots[w - 1].0 {
                    slots[w] = slots[r];
                    w += 1;
                }
            }
        }
        let slots = &slots[..w];
        crate::mirror_cover::found(self as *const Self as usize, slots);
        if put_off {
            crate::put_off::tried();
            match crate::metal::memory::BUILDING.try_read() {
                Ok(building) => {
                    crate::mirror_cover::tried(true, slots.len(), false);
                    self.sync_changed(slots, Some(building));
                    return None;
                }
                Err(std::sync::TryLockError::Poisoned(e)) => {
                    crate::mirror_cover::tried(true, slots.len(), false);
                    self.sync_changed(slots, Some(e.into_inner()));
                    return None;
                }
                Err(std::sync::TryLockError::WouldBlock) => match self.put_off_uses(slots) {
                    Ok(uses) => {
                        crate::mirror_cover::tried(false, slots.len(), true);
                        crate::put_off::put(slots.len());
                        self.put_off.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(slots);
                        return Some(uses);
                    }
                    Err(why) => {
                        crate::mirror_cover::tried(false, slots.len(), false);
                        crate::put_off::after(why);
                    }
                },
            }
        }
        self.sync_changed(slots, None);
        None
    }

    /// mac (`crate::put_off`): what a draw needs at once of `slots` (distinct,
    /// changed) were they made now, from their view records, without
    /// `BUILDING` and without making anything; `Err` where that would need a
    /// texture made or promoted, or a title resource made at placed memory.
    ///
    /// As [`entry`] and `texture_entry` set `SlotMeta::depth` and
    /// `SlotMeta::texback`, but where `texture_entry` then fails to make a
    /// view (no depth twin plane, a cube without six slices) the slot would be
    /// null and need neither: here it still has them, which costs a sync or a
    /// copy-back, nothing wrong.
    fn put_off_uses(&self, slots: &[(u32, u64)]) -> Result<Vec<PutOffUse>, crate::put_off::After> {
        use crate::put_off::After;
        let mut out = Vec::with_capacity(slots.len());
        for &(_, handle) in slots {
            // SAFETY: the caller passes mapped descriptor slots in title memory.
            let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
            // Cleared, or a record no longer current: the slot is made unwritten.
            let view = if slot_key(tag, i, generation) == 0 { None } else { view_at(i, generation) };
            let Some(view) = view else {
                out.push(PutOffUse::default());
                continue;
            };
            let (resource, dxgi, unordered) = match &*view {
                View::Shader(resource, desc) => (*resource as This, desc.map_or(0, |d| d[0]), false),
                View::Unordered(resource, _, desc) => (*resource as This, desc.map_or(0, |d| d[0]), true),
                // As `entry`: a buffer's range, a null view, or the view of
                // the title texture at that memory (`host::placed_texture`).
                View::Placed(unordered, resource, desc) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    // (A mip handle's texture is no depth one, and has no copy back.)
                    if resource[0] == 1 || address == 0 || crate::mips::is_handle(address) {
                        out.push(PutOffUse::default());
                        continue;
                    }
                    let Some(found) = crate::resource::texture_found_at(address, resource) else {
                        return Err(After::Placed);
                    };
                    let Some(texture) = found else {
                        out.push(PutOffUse::default());
                        continue;
                    };
                    (texture, desc[0], *unordered)
                }
                _ => {
                    out.push(PutOffUse::default());
                    continue;
                }
            };
            out.push(Self::texture_uses(resource, dxgi, unordered)?);
        }
        Ok(out)
    }

    /// [`Self::put_off_uses`] of a view of title resource `resource` in
    /// format `dxgi`, as `texture_entry` gives them.
    fn texture_uses(resource: This, dxgi: u32, unordered: bool) -> Result<PutOffUse, crate::put_off::After> {
        use crate::metal::format;
        if crate::resource::buffer_bytes(resource).is_some() {
            return Ok(PutOffUse::default());
        }
        let Some(made) = crate::metal::texture::texture_made(resource, dxgi) else {
            return Err(crate::put_off::After::Texture);
        };
        let Some(mut t) = made else { return Ok(PutOffUse::default()) };
        if unordered {
            if crate::metal::texture::would_promote(&t) {
                return Err(crate::put_off::After::Texture);
            }
            if let Some(n) = t.promoted() {
                t = n;
            }
        }
        let depth = (format::has_depth(t.format) || format::has_stencil(t.format)).then(|| (t.clone(), unordered));
        let texback = (unordered && crate::texback::wanted(resource)).then_some(resource);
        let picture = t.picture.then_some(t);
        Ok(PutOffUse { depth, texback, picture })
    }

    /// mac (`crate::put_off`): at a list's Close, the recording thread makes
    /// the slots put off itself when nothing holds them up: `BUILDING` free
    /// and no other thread making them. Else it leaves them to the heap sync
    /// before the submission ([`Self::sync_put_off`]). Never waits.
    pub(crate) fn sync_put_off_now(&self) {
        if self.put_off.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return;
        }
        let _draining = match self.draining.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                crate::put_off::left_at_close(crate::put_off::Left::Making);
                return;
            }
        };
        let building = match crate::metal::memory::BUILDING.try_read() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                crate::put_off::left_at_close(crate::put_off::Left::Building);
                return;
            }
        };
        let mut slots = std::mem::take(&mut *self.put_off.lock().unwrap_or_else(|e| e.into_inner()));
        if slots.is_empty() {
            return;
        }
        let making = std::time::Instant::now();
        crate::put_off::distinct(&mut slots);
        // mac: built before the submission, as the heap sync would (`VICTORY_MIRROR_COVER=1`, counts only).
        crate::mirror_cover::visited(self as *const Self as usize, &crate::put_off::ranges(&slots));
        self.sync_changed(&slots, Some(building));
        crate::put_off::made_at_close(slots.len(), making);
    }

    /// mac (`crate::put_off`): makes the slots recording threads put off and
    /// Close left, before the submission, on the submitting thread. A slot made since
    /// (by a later draw, or by this sync's other work) is passed over as any
    /// unchanged one.
    ///
    /// `ExecuteCommandLists` may come from several threads at once
    /// (`metal::queue::execute` takes no lock before its heap sync). Here a
    /// sync that finds another thread making the slots it took waits for it
    /// to finish (counted), so it never goes on to its submission while
    /// slots its lists read are still being made.
    pub(crate) fn sync_put_off(&self) {
        let _draining = match self.draining.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                crate::put_off::met_drain();
                self.draining.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        let mut slots = std::mem::take(&mut *self.put_off.lock().unwrap_or_else(|e| e.into_inner()));
        if slots.is_empty() {
            return;
        }
        let making = std::time::Instant::now();
        crate::put_off::distinct(&mut slots);
        // mac: they are this sync's (`VICTORY_MIRROR_COVER=1`, counts only).
        crate::mirror_cover::visited(self as *const Self as usize, &crate::put_off::ranges(&slots));
        // On this thread alone: rayon's workers waited for BUILDING here and
        // took cores from the streaming threads (series pa, 12 Dec).
        self.sync_changed(&slots, None);
        crate::put_off::made(slots.len(), making);
    }

    /// Mirrors changed slots across mapped slot ranges `ranges` (each `[first, last)`
    /// in ascending order), fast-skipping unchanged/clean-null slots inline and
    /// hoisting `BUILDING.read()`, `WrapCacheGuard`, per-stripe locks, `VIEWS.read()`,
    /// and sharded `USES` updates across all ranges.
    pub(crate) fn sync_ranges(&self, ranges: &[(u32, u32)], start: u64, step: u64) {
        // mac: what a heap sync visits (`VICTORY_MIRROR_COVER=1`, counts only).
        crate::mirror_cover::visited(self as *const Self as usize, ranges);
        // mac: the changed slots by what they become, and their writing's time
        // (`crate::metal::upload_stats`, log only).
        use crate::metal::upload_stats::{self as stats, C as Stat};
        let mut cleared = 0u64;
        let mut changed = Vec::new();
        // mac (`VICTORY_HEAP_SYNC_REPORT=1`, log only): of the slots made a view,
        // those whose view record was made into a slot before.
        let report = stats::report();
        let mut seen = 0u64;
        // mac (log only): of the slots made a view, those of the view records
        // sampled (every 8th index), and of those the ones made into a slot in
        // the last 8 frames: what a table of made entries by view record
        // would answer.
        let frame = crate::frame::current();
        let (mut sampled, mut recent) = (0u64, 0u64);
        for &(first, last) in ranges {
            let end = last.min(self.count);
            for idx in first..end {
                let handle = start + u64::from(idx) * step;
                // SAFETY: caller verified the region containing `handle` is mapped.
                let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
                let key = slot_key(tag, i, generation);
                let cur = self.keys[idx as usize].load(Ordering::Acquire);
                if cur == key {
                    continue;
                }
                let clears = key == 0;
                cleared += u64::from(clears);
                if report && !clears {
                    seen += u64::from(stats::seen_before(key));
                }
                if !clears && stats::recent_sampled(key) {
                    sampled += 1;
                    recent += u64::from(stats::seen_recently(key, frame));
                }
                changed.push((idx, handle));
            }
        }
        if changed.is_empty() {
            return;
        }
        if sampled != 0 {
            stats::add(Stat::RecentSampled, sampled);
            stats::add(Stat::RecentSeen, recent);
        }
        if seen != 0 {
            stats::add(Stat::SeenBefore, seen);
        }
        stats::add(Stat::Changed, changed.len() as u64);
        stats::add(Stat::Cleared, cleared);
        stats::add(Stat::Written, changed.len() as u64 - cleared);
        let writing = std::time::Instant::now();
        self.sync_changed(&changed, None);
        stats::since(Stat::ChangedNs, writing);
    }

    /// Makes `changed` slots (sorted, distinct) under `BUILDING.read()`:
    /// `held` where the caller took it (mac: `crate::put_off`), else taken here.
    fn sync_changed(&self, changed: &[(u32, u64)], held: Option<std::sync::RwLockReadGuard<'static, ()>>) {
        // mac: the slots made, by what (`crate::metal::upload_stats::kind`; log
        // only), added once when the sync is done.
        use crate::metal::upload_stats::{self as stats, kind};
        let mut kinds = [0u64; kind::COUNT];
        // mac (`VICTORY_HEAP_SYNC_CACHE=1`, `made`): a slot whose view record
        // was made before and kept is written from that; asked, found, and
        // found no longer good (its wrap released), counted for the line.
        let keeping = self.keeps_made();
        let (mut asked, mut found, mut stale) = (0u64, 0u64, 0u64);
        if changed.len() == 1 {
            let (idx, handle) = changed[0];
            let mut drop_item = None;
            {
                // mac: tried first and timed with `VICTORY_MIRROR_COVER=1`; else the plain take.
                let _building = held.unwrap_or_else(|| crate::mirror_cover::read(&crate::metal::memory::BUILDING, 1));
                let _wrap_cache = crate::metal::memory::WrapCacheGuard::enter();
                let sid = (idx as usize >> 8) & (SLOT_LOCKS - 1);
                let mut stripe = self.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: the caller verified the page containing `handle` is mapped.
                let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
                let key = slot_key(tag, i, generation);
                let cur = self.keys[idx as usize].load(Ordering::Acquire);
                let noted = if cur == key {
                    None
                } else if key == 0 {
                    drop_item = self.clear_in_stripe(&mut stripe, idx);
                    kinds[usize::from(kind::EMPTY)] += 1;
                    None
                } else {
                    // mac: every 64th asking of a thread is timed (log only).
                    let timer = if keeping { stats::kind_timer() } else { None };
                    let kept = if keeping {
                        asked += 1;
                        made::get(key, &mut stale)
                    } else {
                        None
                    };
                    let (d, n) = match kept {
                        Some(kept) => {
                            found += 1;
                            let written = self.write_kept_in_stripe(&mut stripe, idx, key, &kept, &mut kinds);
                            if let Some(started) = timer {
                                stats::kept_timed(started);
                            }
                            written
                        }
                        None => {
                            let view = view_at(i, generation);
                            self.write_view_in_stripe(&mut stripe, idx, key, view, &mut kinds)
                        }
                    };
                    drop_item = d;
                    n
                };
                drop(stripe);
                if let Some((wrap_id, chunk)) = noted {
                    self.note_use_chunk(wrap_id, chunk);
                }
            }
            drop(drop_item);
            stats::add_kinds(&kinds);
            stats::add_made(asked, found, stale);
            return;
        }
        let mut drops = Vec::new();
        // A caller-supplied guard must cover the entire batch.
        let short = held.is_none() && building_short();
        let mut held = held;
        let mut noted: Vec<(u64, u32)> = Vec::new();
        let mut stripe_live: Vec<(u32, u64)> = Vec::new();
        let mut batch_keys: Vec<(u32, u32)> = Vec::new();
        for (part, slots) in super::metal_sync_pieces(changed, short).enumerate() {
            if part > 0 {
                crate::mirror_cover::let_go();
            }
            let piece = slots.len();
            // mac: tried first and timed with `VICTORY_MIRROR_COVER=1`; else the plain take.
            let _building = held.take().unwrap_or_else(|| crate::mirror_cover::read(&crate::metal::memory::BUILDING, piece));
            // mac: how long a batch holds it shared (`crate::mirror_cover`, log only).
            let _held = (piece >= crate::mirror_cover::LONG_BATCH)
                .then(|| crate::mirror_cover::SharedHold::begin(crate::mirror_cover::Shared::HeapSync));
            let _wrap_cache = crate::metal::memory::WrapCacheGuard::enter();
            let mut pos = 0usize;
            while pos < slots.len() {
                let sid = (slots[pos].0 as usize >> 8) & (SLOT_LOCKS - 1);
                let mut end_pos = pos + 1;
                while end_pos < slots.len() && ((slots[end_pos].0 as usize >> 8) & (SLOT_LOCKS - 1)) == sid {
                    end_pos += 1;
                }
                let mut stripe = self.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
                stripe_live.clear();
                batch_keys.clear();
                for &(idx, handle) in &slots[pos..end_pos] {
                    // Re-read under the stripe lock so a slower thread cannot overwrite a newer record.
                    // SAFETY: the caller verified the page containing `handle` is mapped.
                    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
                    let key = slot_key(tag, i, generation);
                    let cur = self.keys[idx as usize].load(Ordering::Acquire);
                    if cur == key {
                        continue;
                    }
                    if key == 0 {
                        if let Some(d) = self.clear_in_stripe(&mut stripe, idx) {
                            drops.push(d);
                        }
                        kinds[usize::from(kind::EMPTY)] += 1;
                    } else {
                        if keeping {
                            asked += 1;
                            // mac: every 64th asking of a thread is timed (log only).
                            let timer = stats::kind_timer();
                            if let Some(kept) = made::get(key, &mut stale) {
                                found += 1;
                                let (drop_item, use_item) = self.write_kept_in_stripe(&mut stripe, idx, key, &kept, &mut kinds);
                                if let Some(started) = timer {
                                    stats::kept_timed(started);
                                }
                                if let Some(d) = drop_item {
                                    drops.push(d);
                                }
                                if let Some(u) = use_item {
                                    noted.push(u);
                                }
                                continue;
                            }
                        }
                        stripe_live.push((idx, key));
                        batch_keys.push((i, generation));
                    }
                }
                if !batch_keys.is_empty() {
                    let pins = super::views_at_batch(&batch_keys);
                    for ((idx, key), pin) in stripe_live.iter().copied().zip(pins) {
                        let (drop_item, use_item) = self.write_view_in_stripe(&mut stripe, idx, key, pin, &mut kinds);
                        if let Some(d) = drop_item {
                            drops.push(d);
                        }
                        if let Some(u) = use_item {
                            noted.push(u);
                        }
                    }
                }
                pos = end_pos;
            }
            #[cfg(test)]
            stall_point();
            // Before the lock is let go: a release finds the slots made from its wrap.
            if !noted.is_empty() {
                self.note_uses_batch(&mut noted);
                noted.clear();
            }
        }
        drop(drops);
        stats::add_kinds(&kinds);
        stats::add_made(asked, found, stale);
    }

    #[inline]
    fn chunk_has_wrap(&self, chunk: u32, wrap_id: u64) -> bool {
        for s in &self.chunk_seen[chunk as usize] {
            if s.load(Ordering::Acquire) == wrap_id {
                return true;
            }
        }
        false
    }

    #[inline]
    fn chunk_mark_wrap(&self, chunk: u32, wrap_id: u64) {
        let row = &self.chunk_seen[chunk as usize];
        for s in row {
            let cur = s.load(Ordering::Relaxed);
            if cur == wrap_id {
                return;
            }
            if cur == 0 && s.compare_exchange(0, wrap_id, Ordering::Release, Ordering::Relaxed).is_ok() {
                return;
            }
        }
        let slot = ((wrap_id ^ (wrap_id >> 17)) as usize) & 7;
        row[slot].store(wrap_id, Ordering::Release);
    }

    /// Clears slot `index` to unwritten while holding `BUILDING.read()` and its stripe lock.
    #[allow(clippy::type_complexity)]
    fn clear_in_stripe(
        &self,
        stripe: &mut SlotTextures<Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
    ) -> Option<(
        Option<super::ViewPin>,
        Option<Arc<crate::metal::texture::MetalTexture>>,
        Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
    )> {
        let idx_u = index as usize;
        let bit = 1u64 << (idx_u & 63);
        let mut old_tex = None;
        let mut old_depth = None;
        if (self.tex_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.tex_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
            self.note_picture(idx_u, None);
            old_tex = stripe.remove(&index);
            if let Some(old) = &old_tex {
                crate::metal::texture::remove_slot(old);
            }
        }
        if (self.depth_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.depth_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        if (self.texback_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.texback_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        self.slot_wraps[idx_u].store(0, Ordering::Relaxed);
        self.slot_nulls[idx_u].store(0, Ordering::Relaxed);
        if let Some(roots) = &self.slot_tex_root {
            roots[idx_u].store(0, Ordering::Relaxed);
        }
        self.set(index, unwritten(self.sampler), false, old_tex.as_ref());
        if let Some((_, addresses, _)) = &self.memory {
            // SAFETY: the view addresses hold 16 bytes per slot.
            unsafe { addresses.at.cast::<[u32; 4]>().add(idx_u).write([0; 4]) };
        }
        if let Some(strides) = &self.strides {
            // SAFETY: the stride table holds a dword per slot.
            unsafe { strides.at.cast::<u32>().add(idx_u).write_volatile(0) };
        }
        self.keys[idx_u].store(0, Ordering::Release);
        (old_tex.is_some() || old_depth.is_some()).then_some((None, old_tex, old_depth))
    }

    /// Writes slot `index`'s entry, every entry of a title slot's: at once,
    /// or, when it is `late` or the slot has a late entry still to write, by
    /// the GPU, after what was submitted before ([`take_late`]). Work
    /// submitted already reads the old entry until then, and `old`, the
    /// texture that one views, is kept. The caller holds the slot's stripe
    /// (or, in [`forget_uses`], `BUILDING.write()`).
    ///
    /// From the WinMac port (GPL-3.0), where a general switch sends every
    /// entry of a texture waiting for its upload this way; that switch is
    /// not here.
    fn set(&self, index: u32, entry: Entry, late: bool, old: Option<&Arc<crate::metal::texture::MetalTexture>>) {
        let i = index as usize;
        if let Some(s) = self.slot_mip_idents.get(i) {
            s.store(0, Ordering::Relaxed);
        }
        let bit = 1u64 << (i & 63);
        if !late && self.late_bits[i >> 6].load(Ordering::Acquire) & bit == 0 {
            // SAFETY: inside our entries.
            unsafe { write_entry(self.entries.add(i), entry) };
            return;
        }
        let me = self as *const MetalHeap as usize;
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        let turn = LATE_TURN.fetch_add(1, Ordering::Relaxed);
        let waits = slots.get_or_insert_with(HashMap::new).entry((me, index)).or_default();
        waits.waiting.push(Waiting { turn, entry, staged: 0 });
        waits.last = (turn, entry);
        self.late_bits[i >> 6].fetch_or(bit, Ordering::Release);
        LATE_PENDING.fetch_add(1, Ordering::Release);
        LATE.lock().unwrap_or_else(|e| e.into_inner()).push(Late { heap: me, index, turn, _old: old.cloned() });
        LATE_WRITES.fetch_add(1, Ordering::Relaxed);
    }

    /// `VICTORY_MIPS_ON_CARD`, [`remake_mip`]: slot `index`, if it is still made
    /// from record `key`, takes the entry of `view` (a view of a mip handle
    /// whose texture changed) late: written by the GPU after the uploads
    /// recorded before the next [`take_late`]. The slot holds the new texture
    /// from here; the old one is held by the late entry until the GPU has run
    /// it. False: the slot was written since.
    fn remake(&self, index: u32, key: u64, view: &View) -> bool {
        if index >= self.count {
            return false;
        }
        let i = index as usize;
        let bit = 1u64 << (i & 63);
        let old = {
            let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
            let mut stripe = self.slot_locks[(i >> 8) & (SLOT_LOCKS - 1)].lock().unwrap_or_else(|e| e.into_inner());
            if self.keys[i].load(Ordering::Acquire) != key {
                return false;
            }
            let mut meta = SlotMeta::default();
            let entry = entry(view, self.sampler, &mut meta);
            let ident = if meta.mip_null { 0 } else { meta.mip_ident };
            self.note_picture(i, meta.texture.as_ref());
            let old = match meta.texture {
                Some(t) => {
                    self.tex_bits[i >> 6].fetch_or(bit, Ordering::Release);
                    stripe.insert(index, t)
                }
                None => {
                    self.tex_bits[i >> 6].fetch_and(!bit, Ordering::Release);
                    stripe.remove(&index)
                }
            };
            if let Some(old) = &old {
                crate::metal::texture::remove_slot(old);
            }
            self.set(index, entry, true, old.as_ref());
            if let Some(s) = self.slot_mip_idents.get(i) {
                s.store(ident, Ordering::Relaxed);
            }
            old
        };
        drop(old);
        true
    }

    /// The entries slot `index` still waits for, given to `look` under their
    /// lock; nothing for a slot written at once. Read it before the slot's
    /// own entry: one the GPU wrote meanwhile is there.
    fn waiting(&self, index: usize, look: impl FnOnce(&mut SlotWaits)) {
        if self.late_bits[index >> 6].load(Ordering::Acquire) & 1u64 << (index & 63) == 0 {
            return;
        }
        let me = self as *const MetalHeap as usize;
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = slots.as_mut().and_then(|m| m.get_mut(&(me, index as u32))) {
            look(w);
        }
    }

    /// Writes resolved `view` for `key` into slot `index` while holding
    /// `BUILDING.read()` and its stripe lock.
    #[allow(clippy::type_complexity)]
    fn write_view_in_stripe(
        &self,
        stripe: &mut SlotTextures<Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        view: Option<super::ViewPin>,
        kinds: &mut [u64; crate::metal::upload_stats::kind::COUNT],
    ) -> (
        Option<(
            Option<super::ViewPin>,
            Option<Arc<crate::metal::texture::MetalTexture>>,
            Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
        )>,
        Option<(u64, u32)>,
    ) {
        // mac: every 64th making of a thread is timed, by what the slot is
        // made (`crate::metal::upload_stats`, the heap sync split's line).
        let timer = crate::metal::upload_stats::kind_timer();
        let mut meta = SlotMeta::default();
        let epoch_before = crate::metal::memory::wrap_epoch();
        // mac (`VICTORY_HEAP_SYNC_CACHE=1`): the wraps released so far, read
        // before the entry is made from one.
        let keeping = self.keeps_made();
        let released = if keeping { made::released() } else { 0 };
        // `VICTORY_MIPS_ON_CARD`: a view of a mip handle is noted before its
        // entry is made, under the stripe's lock: an exchange of the handle's
        // texture that runs meanwhile finds the slot and writes it again when
        // this is done ([`remake_mip`]).
        if let Some(View::Placed(_, resource, desc)) = view.as_deref()
            && resource[0] != 1
            && crate::mips::is_handle(u64::from(desc[11]) << 32)
        {
            let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::metal::mipcard::slot_made(handle, self as *const MetalHeap as usize, index, key, resource, desc);
        }
        let entry = match view.as_deref() {
            Some(v) => entry(v, self.sampler, &mut meta),
            None => unwritten(self.sampler),
        };
        #[cfg(test)]
        stall_point();
        // mac: a timed making's parts (log only): the entry made, then its words, then its writing.
        let entry_made = timer.map(|_| std::time::Instant::now());
        let mut words = if self.memory.is_some() {
            super::host::address_words(view.as_deref(), crate::shader_cache::descriptor_as_data())
        } else {
            [0; 4]
        };
        // What programs that set bits in a picture ask of it (`VICTORY_METAL_NARROW_OR=1`).
        if crate::mac_switches::narrow_or() && let Some(v) = view.as_deref() {
            words[0] |= super::host::narrow_picture(v);
        }
        let stride = if self.strides.is_some() {
            view.as_deref().map_or(0, |v| super::host::view_stride(v) | super::host::view_kind(v))
        } else {
            0
        };
        let has_view = view.is_some();
        let words_made = timer.map(|_| std::time::Instant::now());
        if keeping
            && has_view
            && let Some(named) = meta.named
            && meta.wrap_id != 0
            && meta.missed_va == 0
            && meta.texture.is_none()
            && meta.depth.is_none()
            && meta.texback.is_none()
        {
            made::put(made::Made {
                key,
                seq: released,
                entry,
                words,
                stride,
                wrap_id: meta.wrap_id,
                null_view: meta.null_view,
                named,
                kind: meta.kind,
            });
        } else if keeping && has_view && meta.unkept != 0 {
            // mac (log only): why a buffer view is not kept.
            crate::metal::upload_stats::add_unkept(meta.unkept);
        }
        let kind = meta.kind;
        let written = self.write_made_in_stripe(stripe, index, key, view, MadeSlot { entry, meta, words, stride, has_view, epoch_before }, kinds);
        if let (Some(started), Some(entry_made), Some(words_made)) = (timer, entry_made, words_made) {
            crate::metal::upload_stats::kind_timed(started, kind);
            crate::metal::upload_stats::parts_timed(entry_made - started, words_made - entry_made, words_made.elapsed());
        }
        written
    }

    /// mac (`VICTORY_HEAP_SYNC_CACHE=1`, [`made`]): whether this heap's slots
    /// are written from what view records were made before: a view heap with
    /// its address and stride tables (what is kept holds their words).
    fn keeps_made(&self) -> bool {
        !self.sampler && self.memory.is_some() && self.strides.is_some() && made::on()
    }

    /// mac (`VICTORY_HEAP_SYNC_CACHE=1`): writes slot `index` from `kept`,
    /// what its view record `key` was made before ([`made::get`]), while
    /// holding `BUILDING.read()` and its stripe lock: as
    /// [`Self::write_view_in_stripe`] writes a buffer view just made, the
    /// view's memory named for the page table again.
    #[allow(clippy::type_complexity)]
    fn write_kept_in_stripe(
        &self,
        stripe: &mut SlotTextures<Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        kept: &made::Made,
        kinds: &mut [u64; crate::metal::upload_stats::kind::COUNT],
    ) -> (
        Option<(
            Option<super::ViewPin>,
            Option<Arc<crate::metal::texture::MetalTexture>>,
            Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
        )>,
        Option<(u64, u32)>,
    ) {
        pages::name_holding(kept.named.0, kept.named.1);
        let meta = SlotMeta { wrap_id: kept.wrap_id, null_view: kept.null_view, kind: kept.kind, ..SlotMeta::default() };
        let slot = MadeSlot { entry: kept.entry, meta, words: kept.words, stride: kept.stride, has_view: true, epoch_before: 0 };
        self.write_made_in_stripe(stripe, index, key, None, slot, kinds)
    }

    /// Writes what slot `index` was made (`made`, from the view `view` of
    /// record `key`, or from what was kept of it) while holding
    /// `BUILDING.read()` and its stripe lock.
    #[allow(clippy::type_complexity)]
    fn write_made_in_stripe(
        &self,
        stripe: &mut SlotTextures<Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        view: Option<super::ViewPin>,
        slot: MadeSlot,
        kinds: &mut [u64; crate::metal::upload_stats::kind::COUNT],
    ) -> (
        Option<(
            Option<super::ViewPin>,
            Option<Arc<crate::metal::texture::MetalTexture>>,
            Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
        )>,
        Option<(u64, u32)>,
    ) {
        let idx_u = index as usize;
        let bit = 1u64 << (idx_u & 63);
        let had_tex = (self.tex_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0;
        let mut old_tex = None;
        let mut old_depth = None;
        let MadeSlot { entry, mut meta, words, stride: stride_val, has_view, epoch_before } = slot;
        // A view of a mip handle that shows no texture yet, in a slot showing
        // another level set of the same texture, keeps that one until the
        // handle's exchange writes the slot again ([`remake_mip`]) instead of
        // reading zeros meanwhile ([`mip_keep_on`]).
        let keep = meta.mip_null
            && mip_keep_on()
            && keeps_level_set(
                meta.mip_null,
                meta.mip_ident,
                had_tex,
                self.slot_mip_idents.get(idx_u).map_or(0, |s| s.load(Ordering::Relaxed)),
                self.late_bits[idx_u >> 6].load(Ordering::Acquire) & bit != 0,
            )
            && match stripe.get(&index) {
                Some(old) => {
                    meta.texture = Some(old.clone());
                    true
                }
                None => false,
            };
        // Even adding zero makes all heap workers write the same counter
        // for every buffer slot, including hits in the made cache.
        if keep {
            MIP_KEPT.fetch_add(1, Ordering::Relaxed);
        }
        let mip_ident = if keep || !meta.mip_null { meta.mip_ident } else { 0 };
        let late = meta.mip;
        // mac: by what it was made, for the heap sync split's line (log only).
        kinds[usize::from(meta.kind)] += 1;
        let new_tex = meta.texture;
        let new_depth = meta.depth;
        let new_texback = meta.texback;
        let wrap_id = meta.wrap_id;
        let null_view = meta.null_view;
        let defer_view = view.as_ref().is_some_and(|v| v.has_held());
        self.slot_nulls[idx_u].store(null_view, Ordering::Relaxed);
        self.slot_wraps[idx_u].store(wrap_id, Ordering::Relaxed);
        if let Some(roots) = &self.slot_tex_root {
            roots[idx_u].store(meta.tex_root, Ordering::Relaxed);
        }
        let chunk = index >> WRAP_CHUNK_SHIFT;
        let wrap_noted = (wrap_id != 0 && !self.chunk_has_wrap(chunk, wrap_id)).then_some((wrap_id, chunk));
        if new_tex.is_some() || had_tex {
            let same_tex = match (if had_tex { stripe.get(&index) } else { None }, new_tex.as_ref()) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same_tex {
                self.note_picture(idx_u, new_tex.as_ref());
                old_tex = match new_tex {
                    Some(t) => {
                        crate::metal::texture::add_slot(&t);
                        self.tex_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
                        stripe.insert(index, t)
                    }
                    None => {
                        self.tex_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
                        stripe.remove(&index)
                    }
                };
                if let Some(old) = &old_tex {
                    crate::metal::texture::remove_slot(old);
                }
            }
        }
        if let Some(dt) = new_depth {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).insert(index, dt);
            self.depth_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
        } else if (self.depth_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.depth_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        if let Some(tb) = new_texback {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).insert(index, tb);
            self.texback_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
        } else if (self.texback_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.texback_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        // (A kept slot's entry is the one it holds: not written again.)
        // A view of a mip handle is written late whenever it is made: the
        // title writes its views again, in the same slots, once the reads
        // have landed, when the handle shows a texture whose uploads may be
        // queued behind work that still reads the slot. (WinMac writes it at
        // once.) The lists that read it are submitted after the next
        // [`take_late`].
        if !keep {
            self.set(index, entry, late, old_tex.as_ref());
            if let Some(s) = self.slot_mip_idents.get(idx_u) {
                s.store(mip_ident, Ordering::Relaxed);
            }
        }
        #[cfg(test)]
        stall_point();
        if let Some((_, addresses, _)) = &self.memory {
            // SAFETY: the view addresses hold 16 bytes per slot.
            unsafe { addresses.at.cast::<[u32; 4]>().add(idx_u).write(words) };
        }
        if let Some(strides) = &self.strides {
            // SAFETY: the stride table holds a dword per slot.
            unsafe { strides.at.cast::<u32>().add(idx_u).write_volatile(stride_val) };
        }
        if meta.missed_va != 0 {
            let heap_addr = self as *const MetalHeap as usize;
            let page = meta.missed_va >> 16;
            // The slot notes itself as waiting, stores its key, and only
            // then looks whether a wrap came meanwhile. In that order a wrap
            // that enters at any point is not lost: one counted before the
            // look sends the slot to be made again here; one counted after
            // it runs `wraps_arrived` after the key is stored, and its mark
            // stays. (mac: the key was stored after the look, which held
            // while `BUILDING` kept a slot's making and a wrap's entering
            // apart; with `VICTORY_MIRROR_VIEW_NOLOCK=1` a view entered
            // between the two, `wraps_arrived` marked the slot, the slot's
            // key went over the mark, and the slot stayed null: run bd_w of
            // 14 Dec 2026, characters without faces.)
            #[cfg(test)]
            missed_stop(0);
            note_missed_slot(page, heap_addr, index);
            #[cfg(test)]
            missed_stop(1);
            self.keys[idx_u].store(if has_view { key } else { 0 }, Ordering::Release);
            #[cfg(test)]
            missed_stop(2);
            let retry_now = crate::metal::memory::wrap_epoch() != epoch_before
                && crate::metal::memory::translate(meta.missed_va, 1).is_some();
            #[cfg(test)]
            stall_point();
            if retry_now {
                self.keys[idx_u].store(FORGOTTEN_KEY, Ordering::Release);
                self.forgotten.lock().unwrap_or_else(|e| e.into_inner()).push(index);
                self.forgotten_epoch.store(u64::MAX, Ordering::Release);
            }
            #[cfg(test)]
            missed_stop(3);
        } else {
            self.keys[idx_u].store(if has_view { key } else { 0 }, Ordering::Release);
        }
        let drop_item = (defer_view || old_tex.is_some() || old_depth.is_some()).then_some((
            if defer_view { view } else { None },
            old_tex,
            old_depth,
        ));
        (drop_item, wrap_noted)
    }

    /// Makes slot `index`'s entry from the title's record at `handle`.
    pub(crate) fn mirror(&self, index: u32, handle: u64) {
        if index >= self.count {
            return;
        }
        // SAFETY: the caller passes a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = slot_key(tag, i, generation);
        let slot = &self.keys[index as usize];
        let cur = slot.load(Ordering::Acquire);
        if cur == key {
            return;
        }
        let drop_item = {
            let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
            let mut stripe = self.slot_locks[(index as usize >> 8) & (SLOT_LOCKS - 1)].lock().unwrap_or_else(|e| e.into_inner());
            // Re-read under the stripe lock so a slower thread cannot overwrite a newer record.
            // SAFETY: the caller passes a descriptor slot in title memory.
            let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
            let key = slot_key(tag, i, generation);
            let cur = slot.load(Ordering::Acquire);
            let (drop_item, noted) = if cur == key {
                (None, None)
            } else if key == 0 {
                (self.clear_in_stripe(&mut stripe, index), None)
            } else {
                let view = view_at(i, generation);
                // (mac: a slot made outside a heap sync is not in its counts by kind.)
                self.write_view_in_stripe(&mut stripe, index, key, view, &mut [0; crate::metal::upload_stats::kind::COUNT])
            };
            drop(stripe);
            if let Some((wrap, chunk)) = noted {
                self.note_use_chunk(wrap, chunk);
            }
            drop_item
        };
        drop(drop_item);
    }

    /// Records that chunk `chunk` of this heap references wrap `wrap_id`, then
    /// publishes `wrap_id` in `chunk_seen[chunk]` so subsequent slots in this
    /// chunk referencing the same wrap skip `USES` completely.
    fn note_use_chunk(&self, wrap_id: u64, chunk: u32) {
        let me = self as *const MetalHeap as usize;
        {
            let mut uses = use_shard(wrap_id).lock().unwrap_or_else(|e| e.into_inner());
            uses.get_or_insert_with(UseMap::default).entry(wrap_id).or_default().insert((me, chunk));
        }
        self.chunk_mark_wrap(chunk, wrap_id);
    }

    /// Records a batch of `(wrap_id, chunk)` uses grouped by shard so each
    /// shard lock is acquired at most once per batch.
    fn note_uses_batch(&self, items: &mut [(u64, u32)]) {
        let me = self as *const MetalHeap as usize;
        if items.len() == 1 {
            let (wrap_id, chunk) = items[0];
            self.note_use_chunk(wrap_id, chunk);
            return;
        }
        items.sort_unstable_by_key(|&(wrap_id, chunk)| ((wrap_id as usize) & (USE_SHARDS - 1), wrap_id, chunk));
        let mut i = 0;
        while i < items.len() {
            let shard = (items[i].0 as usize) & (USE_SHARDS - 1);
            let mut j = i + 1;
            while j < items.len() && ((items[j].0 as usize) & (USE_SHARDS - 1)) == shard {
                j += 1;
            }
            {
                let mut uses = USES[shard].lock().unwrap_or_else(|e| e.into_inner());
                let map = uses.get_or_insert_with(UseMap::default);
                let mut prev = (0u64, u32::MAX);
                for &(wrap_id, chunk) in &items[i..j] {
                    if (wrap_id, chunk) == prev {
                        continue;
                    }
                    prev = (wrap_id, chunk);
                    map.entry(wrap_id).or_default().insert((me, chunk));
                }
            }
            let mut prev = (0u64, u32::MAX);
            for &(wrap_id, chunk) in &items[i..j] {
                if (wrap_id, chunk) == prev {
                    continue;
                }
                prev = (wrap_id, chunk);
                self.chunk_mark_wrap(chunk, wrap_id);
            }
            i = j;
        }
    }
}

/// A view heap twin of our own with no title slots, for draws and
/// dispatches that bind none (title memory through its page table only).
pub(crate) fn own() -> Option<&'static MetalHeap> {
    static OWN: std::sync::OnceLock<Option<Arc<MetalHeap>>> = std::sync::OnceLock::new();
    OWN.get_or_init(|| MetalHeap::new(false, 0)).as_deref()
}

/// Live heap twins by pinned `Arc::as_ptr` address (`Weak` so upgrading is
/// memory-safe and a moved stack value can never be registered).
static LIVE: Mutex<Option<HashMap<usize, Weak<MetalHeap>>>> = Mutex::new(None);

/// mac (`VICTORY_METAL_RT_LAZY_USAGE`, `crate::metal::texture::repoint_promoted`):
/// every title slot of every live view heap that names one of `ids`' old
/// texture ids (a promoted texture's own and its views') names the new one
/// instead; the slots rewritten. Each slot is looked at under its stripe
/// lock, which a slot's writer holds from looking its texture up until its
/// entry is written: a writer that found the old texture before the
/// promotion has written it by then, and one after it finds the new one.
/// Only the view word changes (one atomic store): a shader reading the
/// entry meanwhile reads the old id or the new one, never a torn entry.
///
/// A slot whose late entry ([`MetalHeap::set`]) names an old id would take it
/// back when the GPU writes it: the entry is changed where it waits, in the
/// staging memory too if a stream copies it from there already; and as the
/// GPU may have read that before, the slot gets one more late entry, with
/// the new id.
pub(crate) fn repoint(ids: &HashMap<u64, u64>) -> u64 {
    let heaps: Vec<Arc<MetalHeap>> = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.iter().flat_map(|m| m.values()).filter_map(Weak::upgrade).collect()
    };
    let mut rewritten = 0;
    for heap in heaps.iter().filter(|h| !h.sampler) {
        let count = heap.count as usize;
        let mut first = 0;
        while first < count {
            let end = (first + 256).min(count);
            let _stripe = heap.slot_locks[(first >> 8) & (SLOT_LOCKS - 1)].lock().unwrap_or_else(|e| e.into_inner());
            for idx in first..end {
                let mut again = None;
                heap.waiting(idx, |waits| {
                    let last = &mut waits.last;
                    if let Some(&new) = ids.get(&last.1.view) {
                        last.1.view = new;
                    }
                    for w in waits.waiting.iter_mut() {
                        let Some(&new) = ids.get(&w.entry.view) else { continue };
                        w.entry.view = new;
                        rewritten += 1;
                        if w.staged != 0 {
                            // SAFETY: an entry in staging memory of ours, kept (with this record of it,
                            // which goes first) until the GPU has copied it; 8-byte aligned.
                            unsafe { &*((w.staged + std::mem::offset_of!(Entry, view)) as *const AtomicU64) }.store(new, Ordering::Release);
                            // (Not for one before the slot's last: that one is to stay, also where it is written already.)
                            if w.turn == last.0 {
                                again = Some(w.entry);
                            }
                        }
                    }
                });
                if let Some(entry) = again {
                    heap.set(idx as u32, entry, true, None);
                }
                // SAFETY: inside the entries; `Entry` is three `u64`s, 8-byte aligned.
                let words = unsafe { &*(heap.entries.add(idx).cast::<[AtomicU64; 3]>()) };
                if let Some(&new) = ids.get(&words[1].load(Ordering::Acquire)) {
                    words[1].store(new, Ordering::Release);
                    rewritten += 1;
                }
            }
            first = end;
        }
    }
    rewritten
}
/// Sharded by wrap instance id: the `(twin, chunk)` 1,024-slot chunks that
/// contain slots made from that wrap (`forget_uses` scans each chunk's
/// `slot_wraps` under `BUILDING.write()`).
const USE_SHARDS: usize = 64;
type UseMap = HashMap<u64, std::collections::HashSet<(usize, u32), crate::fast_keys::Keys>, crate::fast_keys::Keys>;
static USES: [Mutex<Option<UseMap>>; USE_SHARDS] = [const { Mutex::new(None) }; USE_SHARDS];

#[inline]
fn use_shard(wrap_id: u64) -> &'static Mutex<Option<UseMap>> {
    &USES[(wrap_id as usize) & (USE_SHARDS - 1)]
}

/// Slots forgotten because the wrap they named went.
static FORGOTTEN: AtomicU64 = AtomicU64::new(0);

/// Slots made null because their wrap went, so far.
#[cfg(test)]
pub(crate) fn forgotten() -> u64 {
    FORGOTTEN.load(Ordering::Relaxed)
}

/// Wrap instance `wrap_id` is gone: every slot still made from it is null
/// until made again (a typed view's texture buffer and the wrap's GPU
/// addresses are gone).
fn forget_uses(wrap_id: u64) {
    let Some(list) = use_shard(wrap_id).lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|u| u.remove(&wrap_id)) else {
        return;
    };
    // Only the heaps it names: this runs once a released view, under `BUILDING` taken alone.
    let mut heaps: Vec<(usize, Arc<MetalHeap>)> = Vec::new();
    {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        for &(heap, _) in &list {
            if heaps.iter().all(|&(have, _)| have != heap)
                && let Some(h) = live.as_ref().and_then(|l| l.get(&heap)).and_then(Weak::upgrade)
            {
                heaps.push((heap, h));
            }
        }
    }
    let default_stand = stand_in(0).unwrap_or(0);
    for (heap, chunk) in list {
        let Some((_, h)) = heaps.iter().find(|&&(have, _)| have == heap) else {
            continue;
        };
        let first = (chunk as usize) << WRAP_CHUNK_SHIFT;
        let last = ((chunk as usize + 1) << WRAP_CHUNK_SHIFT).min(h.count as usize);
        let mut added = Vec::new();
        for slot in first..last {
            if h.slot_wraps[slot].load(Ordering::Relaxed) == wrap_id {
                h.slot_wraps[slot].store(0, Ordering::Relaxed);
                h.keys[slot].store(FORGOTTEN_KEY, Ordering::Release);
                let null_view = h.slot_nulls[slot].load(Ordering::Relaxed);
                let view = if null_view != 0 { null_view } else { default_stand };
                // (Under `BUILDING.write()`: no slot's making runs beside it.)
                h.set(slot as u32, Entry { gpu: pages::null_gpu(false), view, metadata: 0 }, false, None);
                added.push(slot as u32);
            }
        }
        if !added.is_empty() {
            FORGOTTEN.fetch_add(added.len() as u64, Ordering::Relaxed);
            h.forgotten.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&added);
        }
    }
}

/// Slots whose buffer lookup missed a wrap, keyed by 64 KiB page (`va >> 16`),
/// so only newly arriving wraps covering that exact page re-queue those slots.
static MISSED_WAITS: Mutex<Option<HashMap<u64, Vec<(usize, u32)>>>> = Mutex::new(None);
static MISSED_WAITS_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn note_missed_slot(page: u64, heap: usize, slot: u32) {
    let mut map = MISSED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let list = map.get_or_insert_with(HashMap::new).entry(page).or_default();
    if !list.contains(&(heap, slot)) {
        list.push((heap, slot));
        MISSED_WAITS_COUNT.fetch_add(1, Ordering::Release);
    }
}

/// Wakes any descriptor slots waiting on pages inside `[at .. at + len)`.
pub(crate) fn wraps_arrived(at: u64, len: u64) {
    if len == 0 || MISSED_WAITS_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let first_page = at >> 16;
    let last_page = at.saturating_add(len - 1) >> 16;
    let woken: Vec<(usize, u32)> = {
        let mut guard = MISSED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(map) = guard.as_mut() else { return };
        let pages: Vec<u64> = if (last_page - first_page) < map.len() as u64 {
            (first_page..=last_page).filter(|p| map.contains_key(p)).collect()
        } else {
            map.keys().copied().filter(|&p| p >= first_page && p <= last_page).collect()
        };
        if pages.is_empty() {
            return;
        }
        let mut out = Vec::new();
        for p in pages {
            if let Some(list) = map.remove(&p) {
                MISSED_WAITS_COUNT.fetch_sub(list.len(), Ordering::Release);
                out.extend(list);
            }
        }
        out
    };
    if woken.is_empty() {
        return;
    }
    #[cfg(test)]
    stall_point();
    let mut by_heap: HashMap<usize, Vec<u32>> = HashMap::new();
    for (heap, slot) in woken {
        by_heap.entry(heap).or_default().push(slot);
    }
    // Only the heaps named, as [`forget_uses`].
    let named: Vec<(Arc<MetalHeap>, Vec<u32>)> = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        by_heap.into_iter().filter_map(|(heap, slots)| Some((live.as_ref()?.get(&heap)?.upgrade()?, slots))).collect()
    };
    for (h, slots) in named {
        for &slot in &slots {
            if (slot as usize) < h.keys.len() {
                h.keys[slot as usize].store(FORGOTTEN_KEY, Ordering::Release);
            }
        }
        h.forgotten.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&slots);
        h.forgotten_epoch.store(u64::MAX, Ordering::Release);
    }
}

fn forget_missed_heap(heap: usize) {
    if MISSED_WAITS_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut guard = MISSED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = guard.as_mut() else { return };
    let mut removed = 0usize;
    map.retain(|_, list| {
        let before = list.len();
        list.retain(|&(h, _)| h != heap);
        removed += before - list.len();
        !list.is_empty()
    });
    if removed > 0 {
        MISSED_WAITS_COUNT.fetch_sub(removed, Ordering::Release);
    }
}

/// `VICTORY_MIPS_ON_CARD`: slot `index` of the heap at `heap`, made from
/// record `key` as the view `(resource, desc)` of a mip handle, is written
/// again for the texture the handle shows now, late ([`MetalHeap::remake`]).
/// False: the heap is gone or the slot was written since, and the handle
/// forgets it.
pub(crate) fn remake_mip(heap: usize, index: u32, key: u64, resource: &[u32; 14], desc: &[u32; 16]) -> bool {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|l| l.get(&heap)?.upgrade());
    live.is_some_and(|h| h.remake(index, key, &View::Placed(false, *resource, *desc)))
}

/// An entry for the GPU to write ([`MetalHeap::set`]): its slot, its turn
/// (what it is, is in [`LATE_SLOTS`]) and the texture the slot viewed.
struct Late {
    heap: usize,
    index: u32,
    turn: u64,
    _old: Option<Arc<crate::metal::texture::MetalTexture>>,
}

/// An entry a slot waits for.
#[derive(Clone, Copy, Debug)]
struct Waiting {
    turn: u64,
    entry: Entry,
    /// Where a stream copies it from (0: in none yet, or a later entry of the
    /// slot is copied in its place).
    staged: usize,
}

/// What a slot waits for.
#[derive(Default, Debug)]
struct SlotWaits {
    /// The entries the GPU has yet to write, oldest first.
    waiting: Vec<Waiting>,
    /// The last one made (its turn), also once it is no longer among those:
    /// submissions are not settled in their order, and one may fail.
    last: (u64, Entry),
}

/// The late entries no stream has yet, in their order.
static LATE: Mutex<Vec<Late>> = Mutex::new(Vec::new());
/// Per (heap, slot) with an entry the GPU has yet to write. Taken after a
/// slot's stripe and before [`LATE`].
static LATE_SLOTS: Mutex<Option<HashMap<(usize, u32), SlotWaits>>> = Mutex::new(None);
static LATE_TURN: AtomicU64 = AtomicU64::new(0);
/// Late entries whose stream is not queued for submission yet
/// ([`late_queued`]).
static LATE_PENDING: AtomicU64 = AtomicU64::new(0);
/// Entries made late so far, and those found not written once their
/// submission was over, which the CPU wrote then (none, unless a stream
/// stopped).
static LATE_WRITES: AtomicU64 = AtomicU64::new(0);
static LATE_MISSED: AtomicU64 = AtomicU64::new(0);

/// (entries made late, those the GPU did not write) so far.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn late_writes() -> (u64, u64) {
    (LATE_WRITES.load(Ordering::Relaxed), LATE_MISSED.load(Ordering::Relaxed))
}

/// Whether a submission must take the late entries before its lists, or wait
/// for another thread's that has taken them and not queued them yet
/// (`crate::metal::queue`): its lists may read the slots.
pub(crate) fn late_pending() -> bool {
    LATE_PENDING.load(Ordering::Acquire) != 0
}

/// Late entries whose stream is recorded: the `.0` of them are over, as far
/// as [`late_pending`] goes, once the stream is queued ([`late_queued`]).
#[must_use]
pub(crate) struct Taken(u64);

/// The stream that holds what [`take_late`] recorded is queued.
pub(crate) fn late_queued(taken: Taken) {
    LATE_PENDING.fetch_sub(taken.0, Ordering::Release);
}

/// Entries a submission writes: their slots take entries at once again
/// when it is dropped, once the GPU ran it.
pub(crate) struct Published(Vec<(Arc<MetalHeap>, Late)>);

impl Drop for Published {
    fn drop(&mut self) {
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        for (h, late) in &self.0 {
            written(&mut slots, late, Some(h));
        }
        // (The heaps and textures go after the lock: a heap's end takes it.)
        drop(slots);
    }
}

/// A late entry was written (or its heap went: no `h`). Once a slot waits for
/// none its entry is the last one made, or the CPU makes it so: that one's
/// stream stopped. (The last made, not the last to be settled: several
/// threads pay submissions, and a later one may be paid first.)
fn written(slots: &mut Option<HashMap<(usize, u32), SlotWaits>>, late: &Late, h: Option<&MetalHeap>) {
    let Some(map) = slots.as_mut() else { return };
    let key = (late.heap, late.index);
    let Some(waits) = map.get_mut(&key) else { return };
    waits.waiting.retain(|w| w.turn != late.turn);
    if !waits.waiting.is_empty() {
        return;
    }
    let (_, last) = waits.last;
    map.remove(&key);
    if let Some(h) = h {
        let i = late.index as usize;
        // SAFETY: inside a live heap's entries.
        unsafe {
            if h.entries.add(i).read_volatile() != last {
                h.late_missed.fetch_add(1, Ordering::Relaxed);
                LATE_MISSED.fetch_add(1, Ordering::Relaxed);
                write_entry(h.entries.add(i), last);
            }
        }
        h.late_bits[i >> 6].fetch_and(!(1u64 << (i & 63)), Ordering::Release);
    }
}

/// Heap `heap` went: its entries are not written, nor into a heap made at
/// its address.
fn forget_late(heap: usize) {
    if !late_pending() {
        return;
    }
    let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<Late> = LATE.lock().unwrap_or_else(|e| e.into_inner()).extract_if(.., |e| e.heap == heap).collect();
    for late in &gone {
        written(&mut slots, late, None);
    }
    drop(slots);
    LATE_PENDING.fetch_sub(gone.len() as u64, Ordering::Release);
}

/// Records into `stream`, after the uploads it holds, the GPU's writes of
/// the late entries: each slot's last. The staging memory to keep until the
/// GPU ran it, and what to hand to [`late_queued`] once the stream is
/// queued. One at a time, from here until then (`crate::metal::queue`): two
/// streams' entries for a slot are written in the order they were made.
///
/// From the WinMac port (GPL-3.0).
pub(crate) fn take_late(stream: &mut crate::metal::Stream) -> (Option<crate::metal::texture::Staging>, Taken) {
    let (late, heaps) = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let late = std::mem::take(&mut *LATE.lock().unwrap_or_else(|e| e.into_inner()));
        let heaps: HashMap<usize, Arc<MetalHeap>> =
            late.iter().filter_map(|l| Some((l.heap, live.as_ref()?.get(&l.heap)?.upgrade()?))).collect();
        (late, heaps)
    };
    let taken = Taken(late.len() as u64);
    if late.is_empty() {
        return (None, taken);
    }
    // Each slot's last, in slot order.
    let last: std::collections::BTreeMap<(usize, u32), u64> =
        late.iter().filter(|l| heaps.contains_key(&l.heap)).map(|l| ((l.heap, l.index), l.turn)).collect();
    let size = size_of::<Entry>();
    let staged = (!last.is_empty()).then(|| crate::metal::texture::stage(last.len() * size)).flatten();
    let mut runs: Vec<(usize, u32, usize, u32)> = Vec::new();
    let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, at, _)) = &staged {
        for (k, (&(heap, index), &turn)) in last.iter().enumerate() {
            let waiting = slots.as_mut().and_then(|m| m.get_mut(&(heap, index))).and_then(|w| w.waiting.iter_mut().find(|w| w.turn == turn));
            let Some(w) = waiting else { unreachable!("a late entry without its slot's record") };
            // SAFETY: inside the staging memory, page-aligned.
            let to = unsafe { at.cast::<Entry>().add(k) };
            // SAFETY: as above; the GPU reads it once the stream runs.
            unsafe { to.write(w.entry) };
            w.staged = to as usize;
            match runs.last_mut() {
                Some((h, first, _, n)) if *h == heap && *first + *n == index => *n += 1,
                _ => runs.push((heap, index, k, 1)),
            }
        }
    }
    let mut kept = Vec::with_capacity(late.len());
    for l in late {
        match heaps.get(&l.heap) {
            Some(h) => kept.push((h.clone(), l)),
            None => written(&mut slots, &l, None),
        }
    }
    drop(slots);
    // Without staging memory the CPU writes them, as this goes ([`written`]).
    let published = Published(kept);
    let Some((buffer, _, mut staging)) = staged else { return (None, taken) };
    for (heap, first, k, n) in runs {
        let to = u64::from(first) * size as u64;
        stream.copy((buffer, (k * size) as u64), (heaps[&heap].handle, to), u64::from(n) * size as u64);
    }
    staging.keep(published);
    (Some(staging), taken)
}

impl Drop for MetalHeap {
    fn drop(&mut self) {
        let self_addr = self as *const MetalHeap as usize;
        forget_missed_heap(self_addr);
        forget_late(self_addr);
        for stripe in self.slot_locks.iter() {
            let textures = stripe.lock().unwrap_or_else(|e| e.into_inner()).take_all();
            for t in textures {
                crate::metal::texture::remove_slot(&t);
            }
        }
        if let Some(live) = LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            live.remove(&self_addr);
        }
        // The page table writes pairs into the entries: no longer.
        if let Some((table, _, _)) = &self.memory {
            pages::forget(table);
        }
        // Lists recorded or running may still read it: released and freed
        // frames on (`metal::memory::bury`).
        crate::metal::memory::bury(self.handle);
        crate::metal::memory::bury_memory(self.entries.cast());
        let _ = self.bytes;
    }
}

/// A buffer view's range from its description words: (offset, size) in
/// bytes, given the buffer's size. SRV and UAV descriptions differ in where
/// the buffer fields are.
pub(crate) fn buffer_range(desc: &[u32; 10], unordered: bool, len: u64) -> (u64, u64) {
    let (format, dimension) = (desc[0], desc[1]);
    const BUFFER: u32 = 1;
    const RAW: u32 = 1;
    if dimension != BUFFER {
        return (0, len);
    }
    // SRV: union at word 4; UAV: at word 2 (no component mapping).
    let at = if unordered { 2 } else { 4 };
    let first = u64::from(desc[at]) | u64::from(desc[at + 1]) << 32;
    let (elements, stride) = (u64::from(desc[at + 2]), u64::from(desc[at + 3]));
    // The flags are word 8 in both.
    let flags = desc[8];
    let size = if flags & RAW != 0 {
        4
    } else if stride != 0 {
        stride
    } else {
        crate::resource::element(format).map_or(4, |(bytes, _)| bytes)
    };
    let offset = (first * size).min(len);
    (offset, (elements * size).min(len - offset))
}

fn entry(view: &View, sampler: bool, meta: &mut SlotMeta) -> Entry {
    // mac: what the slot is made, for the heap sync's counts (log only): a
    // null view, and a view nothing is made for, stay `kind::EMPTY`.
    use crate::metal::upload_stats::kind;
    match view {
        View::Constant(address, size) => {
            pages::name_holding(*address, u64::from(*size));
            let e = buffer(*address, u64::from(*size), meta);
            meta.kind = kind::CONSTANTS;
            e
        }
        View::Shader(resource, desc) | View::Unordered(resource, _, desc) => {
            let unordered = matches!(view, View::Unordered(..));
            match crate::resource::buffer_bytes(*resource as This) {
                Some((at, len)) => {
                    let e = buffer_view(at as u64, len, desc.as_ref(), unordered, meta);
                    meta.kind = kind::BUFFER;
                    e
                }
                None => match texture_entry(*resource as This, desc.as_ref(), unordered, meta) {
                    Some(e) => {
                        meta.kind = kind::TEXTURE;
                        e
                    }
                    None => {
                        meta.depth = None;
                        meta.texback = None;
                        meta.tex_root = 0;
                        null_view(desc.as_ref(), unordered)
                    }
                },
            }
        }
        // Views of memory the title placed itself, as the D3D12 path makes
        // them: a texture's as a view of the title texture made at that
        // memory, a buffer's as a view of the memory's range.
        View::Placed(unordered, resource, desc) => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            if resource[0] == 1 {
                let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
                let words: Option<[u32; 10]> = desc[..10].try_into().ok();
                let e = buffer_view(address, len, words.as_ref(), *unordered, meta);
                meta.kind = kind::BUFFER;
                e
            } else if address == 0 {
                null_view(desc[..10].try_into().ok(), *unordered)
            } else if crate::mips::is_handle(address) {
                // `VICTORY_MIPS_ON_CARD`: a view of a mip handle is a view of
                // the texture the handle shows now (`crate::metal::mipcard`),
                // the view's levels the title's (`MetalTexture::view` takes the
                // texture's first level off); null while it shows none, and
                // written again when its texture changes ([`remake_mip`]).
                let words: Option<&[u32; 10]> = desc[..10].try_into().ok();
                let srv = (!*unordered).then_some((resource, desc));
                let (shown, ident, stood) = crate::metal::mipcard::shown_and_ident(address, mip_keep_on(), srv);
                meta.mip = true;
                meta.mip_ident = ident;
                if stood {
                    MIP_STOOD_IN.fetch_add(1, Ordering::Relaxed);
                }
                let made = shown.and_then(|t| texture_entry_of(t, std::ptr::null(), words, *unordered, meta));
                match made {
                    Some(e) => {
                        meta.kind = kind::TEXTURE;
                        e
                    }
                    None => {
                        MIP_NULLS.fetch_add(1, Ordering::Relaxed);
                        meta.mip_null = true;
                        crate::metal::mipcard::note_null(address);
                        meta.texture = None;
                        meta.depth = None;
                        null_view(words, *unordered)
                    }
                }
            } else {
                match super::host::placed_texture(view) {
                    Some(v) => entry(&v, sampler, meta),
                    None => {
                        note_placed_miss(resource, desc);
                        null_view(desc[..10].try_into().ok(), *unordered)
                    }
                }
            }
        }
        View::Sampler(words) if sampler => {
            meta.kind = kind::SAMPLER;
            sampler_entry(*words)
        }
        View::ConsoleSampler(words) if sampler => {
            meta.kind = kind::SAMPLER;
            let d = crate::sampler::console(words, true);
            let b = d.BorderColor;
            sampler_entry([
                d.Filter.0 as u32,
                d.AddressU.0 as u32,
                d.AddressV.0 as u32,
                d.AddressW.0 as u32,
                d.MipLODBias.to_bits(),
                d.MaxAnisotropy,
                d.ComparisonFunc.0 as u32,
                b[0].to_bits(),
                b[1].to_bits(),
                b[2].to_bits(),
                b[3].to_bits(),
                d.MinLOD.to_bits(),
                d.MaxLOD.to_bits(),
            ])
        }
        _ => unwritten(sampler),
    }
}

/// The entry of a slot the title has not written (or holds no view of
/// ours): for views, a 2D null texture over zeros (its type unknown; a
/// mismatch reads nothing, id 0 faults); for samplers, a linear, clamped
/// sampler.
fn unwritten(sampler: bool) -> Entry {
    static ENTRIES: std::sync::OnceLock<[Entry; 2]> = std::sync::OnceLock::new();
    let e = ENTRIES.get_or_init(|| {
        // (mac: what kind of view a shader takes it for is not known, so
        // with `pages::null_guard` it is the zeros, which a write through it
        // as an unordered buffer view would change for every reader.)
        let view = Entry { gpu: pages::null_gpu(false), view: null_texture(2, 0, false).unwrap_or(0), metadata: 0 };
        // D3D12_SAMPLER_DESC: linear, clamp, no bias, anisotropy 1, never,
        // border 0, LOD 0 to max.
        let sampler = sampler_entry([0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0, 0, 0, f32::MAX.to_bits()]);
        [view, sampler]
    });
    e[usize::from(sampler)]
}

/// The entry of a view Metal has nothing for (D3D12's null views, made
/// with no resource, and views of textures not made): reads give 0 and
/// writes are dropped, as through D3D12's null view of that dimension, the
/// D3D12 path's `null_like`. A typed access must still find a texture of
/// the view's type and kind: through id 0 it faults or hangs the GPU.
fn null_view(desc: Option<&[u32; 10]>, unordered: bool) -> Entry {
    let (dxgi, dimension) = desc.map_or((0, 4), |d| (d[0], d[1]));
    // A buffer: no range, and a texture buffer for typed accesses.
    if dimension == 1 {
        return Entry { gpu: pages::null_gpu(unordered), view: stand_in(dxgi).unwrap_or(0), metadata: 0 };
    }
    // Metal texture types by D3D12 view dimension, as `texture_entry`, but
    // 1D as 2D: the title fills empty slots with null 1D views its shaders
    // read as 2D textures; D3D12's null views (and the console's) have no
    // type, Metal's textures do (shader validation: "Invalid texture type
    // MTLTextureType1D bound to shader, expected MTLTextureType2D").
    let kind = match dimension {
        2 => 2,
        3 => 3,
        5 => 3,
        6 => 4,
        7 => 8,
        8 => 7,
        9 => 5,
        10 => 6,
        _ => 2,
    };
    Entry { gpu: pages::null_gpu(unordered), view: null_texture(kind, dxgi, unordered).unwrap_or(0), metadata: 0 }
}

/// A 1×1 texture of Metal type `kind` over zeros of ours, of DXGI format
/// `dxgi`'s kind (float, unsigned or signed): what null views of that type
/// name. Made once per type and kind; shaders may write the ones not
/// multisampled.
fn null_texture(kind: u64, dxgi: u32, _unordered: bool) -> Option<u64> {
    use crate::metal::format::mtl;
    static FAST_NULLS: [[AtomicU64; 3]; 9] = [const { [const { AtomicU64::new(0) }; 3] }; 9];
    static MADE_NULLS: Mutex<Option<HashMap<(u64, u64), u64>>> = Mutex::new(None);
    let (fk, format) = match super::host::integer_format(crate::resource::pc_format(dxgi)) {
        Some(false) => (1usize, mtl::RGBA32_UINT),
        Some(true) => (2usize, mtl::RGBA32_SINT),
        None => (0usize, mtl::RGBA32_FLOAT),
    };
    if let Some(cell) = FAST_NULLS.get(kind as usize).and_then(|row| row.get(fk)) {
        let id = cell.load(Ordering::Acquire);
        if id != 0 {
            return Some(id);
        }
    }
    let mut made = MADE_NULLS.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(HashMap::new);
    if let Some(&id) = made.get(&(kind, format)) {
        if let Some(cell) = FAST_NULLS.get(kind as usize).and_then(|row| row.get(fk)) {
            cell.store(id, Ordering::Release);
        }
        return Some(id);
    }
    let multisampled = kind == 4 || kind == 8;
    let t = crate::metal::metal()?.texture(crate::metal::TextureArgs {
        kind,
        format,
        width: 1,
        height: 1,
        depth: 1,
        layers: 1,
        levels: 1,
        samples: if multisampled { 4 } else { 1 },
        // Shader read and write (not multisampled), pixel-format views.
        usage: 1 | 0x10 | if multisampled { 0 } else { 2 },
        // Shared: fresh pages of zeros.
        storage: 0,
        ..Default::default()
    })?;
    made.insert((kind, format), t.resource_id);
    if let Some(cell) = FAST_NULLS.get(kind as usize).and_then(|row| row.get(fk)) {
        cell.store(t.resource_id, Ordering::Release);
    }
    Some(t.resource_id)
}

/// Views of memory the title placed itself with no title texture there
/// (`host::placed_texture`): counted, the first few logged.
static PLACED_MISSES: AtomicU64 = AtomicU64::new(0);

/// Slots made null because the mip handle they view showed no texture yet
/// (they read zeros, black, until the handle's first change completes and
/// [`remake_mip`] writes them again); of them, those that kept the other
/// level set of the same texture they showed instead; and views that took the
/// texture another handle of the same texture shows (both
/// `VICTORY_METAL_MIP_KEEP`).
static MIP_NULLS: AtomicU64 = AtomicU64::new(0);
static MIP_KEPT: AtomicU64 = AtomicU64::new(0);
static MIP_STOOD_IN: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_METAL_MIP_KEEP` (on; `0` off): a slot made at a mip handle with no
/// texture yet shows another level set of the same texture, the one another
/// handle shows or the one the slot showed.
fn mip_keep_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_METAL_MIP_KEEP").map_or(true, |v| v.trim() != "0"))
}

/// Whether a slot keeps the texture it shows for a view of a mip handle
/// ([`mip_keep_on`]): the view's handle shows none yet (`null`), its texture
/// is known (`ident`, 0: not), the slot shows a texture, the texture of the
/// same `ident` (`slot_ident`), and has no late entry still to write (whose
/// order a kept entry would break).
fn keeps_level_set(null: bool, ident: u64, had_tex: bool, slot_ident: u64, late: bool) -> bool {
    null && ident != 0 && had_tex && slot_ident == ident && !late
}

/// `VICTORY_MIPS_ON_CARD`: for the handles' line, since the last call: slots
/// made null at a handle showing nothing, those that kept another level set,
/// and views another handle's texture stood in for.
pub(crate) fn take_mip_slots() -> [u64; 3] {
    [&MIP_NULLS, &MIP_KEPT, &MIP_STOOD_IN].map(|n| n.swap(0, Ordering::Relaxed))
}

fn note_placed_miss(resource: &[u32; 14], desc: &[u32; 16]) {
    if PLACED_MISSES.fetch_add(1, Ordering::Relaxed) < 6 {
        tracing::warn!(?resource, ?desc, "metal: a placed texture view with no title texture at its memory");
    }
}

/// D3D12 `Shader4ComponentMapping` plus format channel-order differences as
/// Metal's packed `ViewArgs.swizzle` (0 for identity; bit 32 marks a non-identity
/// swizzle so an all-zero channel map is not mistaken for identity).
fn srv_swizzle(format: u64, mapping: u32) -> u64 {
    use crate::metal::format::mtl;
    // MTLTextureSwizzle: Zero=0, One=1, Red=2, Green=3, Blue=4, Alpha=5.
    let base: [u8; 4] = match format {
        // D3D12 X32_TYPELESS_G8X24_UINT / X24_TYPELESS_G8_UINT places stencil in G;
        // Metal X32_Stencil8 places stencil in R.
        mtl::X32_STENCIL8 => [0, 2, 0, 1],
        // D3D12 B4G4R4A4_UNORM [B,G,R,A] vs Metal ABGR4Unorm [A,B,G,R].
        mtl::ABGR4_UNORM => [3, 4, 5, 2],
        _ => [2, 3, 4, 5],
    };
    let m = if mapping == 0 { 0x1688 } else { mapping };
    let mut ch = [0u8; 4];
    for (c, out) in ch.iter_mut().enumerate() {
        *out = match (m >> (3 * c)) & 7 {
            s @ 0..=3 => base[s as usize],
            4 => 0,
            5 => 1,
            _ => base[c],
        };
    }
    if ch == [2, 3, 4, 5] {
        0
    } else {
        u64::from(ch[0])
            | (u64::from(ch[1]) << 8)
            | (u64::from(ch[2]) << 16)
            | (u64::from(ch[3]) << 24)
            | (1u64 << 32)
    }
}

/// A texture entry for a shader-resource (or unordered-access) view of title
/// texture `resource` with D3D12 view description `desc` (none: all of it
/// in its own format): its Metal view's id. The texture is listed for the
/// uploads before submissions (`crate::metal::texture::refresh_viewed`).
fn texture_entry(resource: This, desc: Option<&[u32; 10]>, unordered: bool, meta: &mut SlotMeta) -> Option<Entry> {
    // In the view's format where Metal views the texture's so, else the
    // memory's texture in that format.
    let t = match desc.map(|d| d[0]) {
        Some(dxgi) if dxgi != 0 => crate::metal::texture::texture_as(resource, dxgi)?,
        _ => crate::metal::texture::texture(resource)?,
    };
    meta.tex_root = resource as u64;
    texture_entry_of(t, resource, desc, unordered, meta)
}

/// [`texture_entry`] of the texture `t` found for `resource` (null: a mip
/// handle's texture, which has no resource object).
fn texture_entry_of(
    mut t: Arc<crate::metal::texture::MetalTexture>,
    resource: This,
    desc: Option<&[u32; 10]>,
    unordered: bool,
    meta: &mut SlotMeta,
) -> Option<Entry> {
    use crate::metal::format;
    // mac: an unordered view of a render target made without shader write
    // promotes it first (`VICTORY_METAL_RT_LAZY_USAGE`); the entry names the
    // promoted texture.
    if unordered {
        crate::metal::texture::note_unordered(&t);
        if let Some(n) = t.promoted() {
            t = n;
        }
    }
    if !t.target {
        meta.texture = Some(t.clone());
    }
    if format::has_depth(t.format) || format::has_stencil(t.format) {
        meta.depth = Some((t.clone(), unordered));
    }
    let all = |n: u32, of: u32| if n == u32::MAX || n == 0 { of } else { n };
    if unordered {
        if !resource.is_null() && crate::texback::wanted(resource) {
            meta.texback = Some(resource as usize);
        }
        // Depth/stencil textures written via compute UAV route to their writable
        // colour twin (matching `crate::twin` on D3D12, e.g. 16-bit material depth
        // and shadow-map copies).
        if format::has_depth(t.format) || format::has_stencil(t.format) {
            let twin = t.depth_twin()?;
            let (dxgi, dimension, level, slice, slices, plane) = match desc {
                Some(d) => {
                    let w = &d[2..];
                    let plane = match d[1] {
                        4 => w[1] as usize,
                        5 => w[3] as usize,
                        _ => 0,
                    };
                    let (lvl, sl, sls) = match d[1] {
                        3 | 5 => (w[0], w[1], all(w[2], t.depth_or_layers.saturating_sub(w[1]))),
                        _ => (w[0], 0, 1),
                    };
                    (d[0], d[1], lvl, sl, sls, plane)
                }
                None => (0, 4, 0, 0, 1, 0),
            };
            let pt = twin.planes.get(plane)?;
            let kind = match dimension {
                2 => 2,
                3 => 3,
                4 => 2,
                5 => 3,
                _ => pt.kind,
            };
            let level = level.min(pt.mips.saturating_sub(1));
            let max_slices = pt.depth_or_layers.max(1);
            let slice = slice.min(max_slices.saturating_sub(1));
            let slices = if matches!(kind, 0 | 2) { 1 } else { slices.min(max_slices.saturating_sub(slice)).max(1) };
            let pc = if dxgi == 0 { 0 } else { crate::resource::pc_format(dxgi) };
            let is_int = super::host::integer_format(pc).is_some() || matches!(pc, 22 | 47);
            let view_format = if plane == 1 {
                format::mtl::R8_UINT
            } else if twin.is_u16 {
                if pc == 0 || is_int { format::mtl::R16_UINT } else { format::mtl::R16_UNORM }
            } else if pc == 0 || is_int {
                format::mtl::R32_UINT
            } else {
                format::mtl::R32_FLOAT
            };
            let view = pt.view((view_format, kind, level, 1, slice, slices, 0))?;
            return Some(Entry { gpu: 0, view: view.resource_id, metadata: 0 });
        }
    }
    // Single-sample RGB9E5_FLOAT textures are backed by R32_UINT so aliased
    // UAVs can write them without remaking; default/format-0 SRVs view as RGB9E5.
    let rgb9e5_default = |res: This| -> bool {
        !unordered
            && t.format == format::mtl::R32_UINT
            && !res.is_null()
            && crate::resource::texture_memory(res).is_some_and(|(_, rd)| crate::resource::pc_format(rd.format) == 67)
    };
    let Some(d) = desc else {
        crate::metal::texture::note_viewed_mip(&t, 0);
        let format = if rgb9e5_default(resource) { format::mtl::RGB9E5_FLOAT } else { t.format };
        let swizzle = if unordered { 0 } else { srv_swizzle(format, 0x1688) };
        if format != t.format || swizzle != 0 {
            let slices = if t.kind == 7 { 1 } else { t.depth_or_layers.max(1) };
            let view = t.view((format, t.kind, 0, t.mips, 0, slices, swizzle))?;
            return Some(Entry { gpu: 0, view: view.resource_id, metadata: 0 });
        }
        return Some(Entry { gpu: 0, view: t.resource_id, metadata: 0 });
    };
    let (dxgi, dimension) = (d[0], d[1]);
    // Metal texture types by D3D12 view dimension (SRV and UAV numbering
    // agree for these): 1D/1D array are backed by 2D/2D array of height 1
    // because Apple's Metal Shader Converter lowers DXIL Texture1D/1DArray
    // accesses to texture2d / texture2d_array; 2D, 2D array, 2D MS, 2D MS
    // array, 3D, cube, cube array.
    let raw_kind = match dimension {
        2 => 2,
        3 => 3,
        4 => 2,
        5 => 3,
        6 => 4,
        7 => 8,
        8 => 7,
        9 => 5,
        10 => 6,
        _ => t.kind,
    };
    let kind = if t.kind == 7 { 7 } else { raw_kind };
    // The view's mips and slices: SRVs (most detailed mip, mip count, then
    // first slice and count for arrays) from word 4; UAVs (one mip, then
    // first slice and count) from word 2.
    let (level, levels, slice, slices) = if unordered {
        let w = &d[2..];
        match dimension {
            3 | 5 => (w[0], 1, w[1], all(w[2], t.depth_or_layers.saturating_sub(w[1]))),
            _ => (w[0], 1, 0, 1),
        }
    } else {
        let w = &d[4..];
        let levels = |first: u32, n: u32| all(n, t.mips.saturating_sub(first)).min(t.mips.saturating_sub(first)).max(1);
        match dimension {
            3 | 5 => (w[0], levels(w[0], w[1]), w[2], all(w[3], t.depth_or_layers.saturating_sub(w[2]))),
            7 => (0, 1, w[0], all(w[1], t.depth_or_layers.saturating_sub(w[0]))),
            6 => (0, 1, 0, 1),
            10 => (w[0], levels(w[0], w[1]), w[2], all(w[3].saturating_mul(6), t.depth_or_layers.saturating_sub(w[2]))),
            9 => (w[0], levels(w[0], w[1]), 0, 6.min(t.depth_or_layers)),
            _ => (w[0], levels(w[0], w[1]), 0, 1),
        }
    };
    // Clamp level/levels and slice/slices to the texture's actual extents:
    // console/D3D12 descriptors frequently pass 15 / 4095 for "all remaining".
    let level = level.min(t.mips.saturating_sub(1));
    let levels = levels.min(t.mips.saturating_sub(level)).max(1);
    crate::metal::texture::note_viewed_mip(&t, level);
    let max_slices = if t.kind == 7 { 1 } else { t.depth_or_layers.max(1) };
    let slice = if t.kind == 7 { 0 } else { slice.min(max_slices.saturating_sub(1)) };
    let avail = max_slices.saturating_sub(slice).max(1);
    let mut slices = if t.kind == 7 || matches!(kind, 0 | 2 | 4) { 1 } else { slices.min(avail).max(1) };
    if kind == 5 {
        if avail < 6 {
            return None;
        }
        slices = 6;
    } else if kind == 6 {
        if avail < 6 {
            return None;
        }
        slices = (slices / 6).max(1) * 6;
    }
    let requested = if dxgi == 0 { format::mtl::INVALID } else { format::pixel(crate::resource::pc_format(dxgi)) };
    let format = if t.format == format::mtl::DEPTH32_FLOAT_STENCIL8 && requested == format::mtl::X32_STENCIL8 {
        format::mtl::X32_STENCIL8
    } else if dxgi == 0 {
        if rgb9e5_default(resource) { format::mtl::RGB9E5_FLOAT } else { t.format }
    } else if format::has_depth(t.format) || format::has_stencil(t.format) || requested == format::mtl::INVALID {
        t.format
    } else {
        requested
    };
    let swizzle = if unordered { 0 } else { srv_swizzle(format, d[2]) };
    let Some(view) = t.view((format, kind, level, levels, slice, slices, swizzle)) else {
        static VIEW_FAILS: AtomicU64 = AtomicU64::new(0);
        if VIEW_FAILS.fetch_add(1, Ordering::Relaxed) < 12 {
            tracing::warn!(
                t_fmt = t.format, t_kind = t.kind, t_mips = t.mips, t_layers = t.depth_or_layers,
                format, kind, level, levels, slice, slices, swizzle = format_args!("{swizzle:#x}"),
                unordered, ?d, "metal: texture_entry view failed"
            );
        }
        return None;
    };
    let min_lod_bits = if unordered {
        0u32
    } else {
        let w = &d[4..];
        let raw = match dimension {
            2 | 8 | 9 => w[2],
            4 => w[3],
            3 | 10 => w[4],
            5 => w[5],
            _ => 0,
        };
        let clamp = f32::from_bits(raw);
        // (A handle's texture starts at a title level of its own, which the view's first may lie below.)
        let level = if t.card { level.max(t.drop) } else { level };
        if clamp.is_finite() && clamp > 0.0 {
            (clamp - level as f32).max(0.0).to_bits()
        } else {
            0
        }
    };
    Some(Entry { gpu: 0, view: view.resource_id, metadata: u64::from(min_lod_bits) })
}

/// A buffer view's entry: `len` bytes of title memory at `at`, as view
/// description `desc` (none: all of it) of a shader-resource or unordered
/// view says. Typed views are counted: made as raw ones for now.
fn buffer_view(at: u64, len: u64, desc: Option<&[u32; 10]>, unordered: bool, meta: &mut SlotMeta) -> Entry {
    let (offset, size) = desc.map_or((0, len), |d| buffer_range(d, unordered, len));
    // Shaders may reach it at computed addresses too (`crate::metal::pages`).
    pages::name_holding(at + offset, size);
    // A typed view (a format, neither raw nor structured): a texture buffer
    // in its format, starting where the view does.
    let typed = desc.filter(|d| {
        let words = if unordered { 2 } else { 4 };
        d[1] == 1 && d[0] != 0 && d[8] & 1 == 0 && d[words + 3] == 0
    });
    let place = crate::metal::memory::translate(at + offset, size);
    let entry = match place {
        Some(p) => {
            meta.wrap_id = p.wrap_id;
            // mac (`made`): kept by its view record if one wrap holds all of
            // it and it is no typed view (those have texture buffers of
            // their own, made and swept apart).
            if typed.is_none() && p.wrap_id != 0 && size <= p.left as u64 {
                meta.named = Some((at + offset, size));
            } else {
                meta.unkept = if typed.is_some() { unkept::TYPED } else { unkept::PART };
            }
            Entry { gpu: p.gpu, view: 0, metadata: size.min(p.left as u64) & 0xffff_ffff }
        }
        None => {
            if at + offset != 0 {
                meta.missed_va = at + offset;
            }
            meta.unkept = if typed.is_some() { unkept::TYPED } else { unkept::NO_WRAP };
            Entry { gpu: pages::null_gpu(unordered), ..Entry::default() }
        }
    };
    // What the slot takes when its wrap goes: a stand-in, typed or not.
    let stand = stand_in(desc.map_or(0, |d| d[0])).unwrap_or(0);
    meta.null_view = stand;
    if let Some(d) = typed {
        match typed_view(place, at + offset, size, d[0], unordered, meta) {
            Ok(id) => return Entry { view: id, ..entry },
            // A typed access must find a texture buffer: id 0 faults the GPU
            // where D3D12's null view takes it. A stand-in of the format's
            // kind reads 0 and takes the writes.
            Err(why) => {
                if why == 3 && at + offset != 0 {
                    meta.missed_va = at + offset;
                }
                return Entry { view: stand, ..entry };
            }
        }
    }
    // A raw or structured view: the console keeps a format in every buffer
    // descriptor, and shaders may issue typed accesses through views described
    // as raw or structured. A stand-in texture buffer prevents a GPU fault.
    Entry { view: stand, ..entry }
}

/// The default float stand-in texture buffer resource id (0 if unavailable).
pub(crate) fn stand_in_default() -> u64 {
    stand_in(0).unwrap_or(0)
}

/// A texture buffer typed accesses may go through where a view has none of
/// its own, for DXGI format `dxgi`'s kind (float, unsigned or signed
/// integer): 64K texels of four 32-bit channels over zeros of ours, made
/// once per kind.
fn stand_in(dxgi: u32) -> Option<u64> {
    use crate::metal::format::mtl;
    static STAND_INS: [std::sync::OnceLock<Option<(crate::metal::pages::Ours, u64)>>; 3] =
        [const { std::sync::OnceLock::new() }; 3];
    let (kind, format) = match super::host::integer_format(crate::resource::pc_format(dxgi)) {
        Some(false) => (1, mtl::RGBA32_UINT),
        Some(true) => (2, mtl::RGBA32_SINT),
        None => (0, mtl::RGBA32_FLOAT),
    };
    STAND_INS[kind]
        .get_or_init(|| {
            const TEXELS: u64 = 1 << 16;
            let zeros = crate::metal::pages::Ours::new((TEXELS * 16) as usize)?;
            let v = crate::metal::metal()?.buffer_view(zeros.handle(), 0, TEXELS, format, 16)?;
            Some((zeros, v.resource_id))
        })
        .as_ref()
        .map(|(_, id)| *id)
}

/// Sharded by wrap instance id: typed buffer views keyed by `wrap_id` ->
/// `(buffer handle, offset in it, texels, Metal format) -> (view handle, resource id)`.
/// Keying by `wrap_id` makes [`wrap_gone`] O(1) instead of scanning the shard.
const TYPED_SHARDS: usize = 16;
type TypedKey = (Handle, u64, u64, u64);
type TypedMap = HashMap<u64, HashMap<TypedKey, (Handle, u64), crate::fast_keys::Keys>, crate::fast_keys::Keys>;
static TYPED: [RwLock<Option<TypedMap>>; TYPED_SHARDS] = [const { RwLock::new(None) }; TYPED_SHARDS];

#[inline]
fn typed_shard(wrap_id: u64) -> &'static RwLock<Option<TypedMap>> {
    &TYPED[(wrap_id as usize) & (TYPED_SHARDS - 1)]
}

/// Shadow typed SRV buffers for formats Metal lacks natively (`RGB32` `dxgi=6/7/8`,
/// widened 12->16 B/element to `RGBA32`) and for unaligned (`offset % 16 != 0`)
/// typed SRVs. Keyed by `wrap_id` so [`wrap_gone`] releases them in O(1).
struct ShadowTyped {
    view_handle: Handle,
    buf_handle: Handle,
    resource_id: u64,
    /// mac: [`SHADOW_EPOCH`] when last looked up ([`sweep_shadows`]).
    stamp: AtomicU64,
    /// mac: its buffer's CPU address, bytes and widening, to fill it again
    /// (`VICTORY_SHADOW_TYPED_REFILL=1`).
    buf_cpu: usize,
    alloc_len: u64,
    widen_w: Option<u32>,
}

/// mac: the typed shadows' sweep count; a shadow looked up takes the current
/// one, so a sweep leaves alone any looked up since it began.
static SHADOW_EPOCH: AtomicU64 = AtomicU64::new(1);

/// mac: `VICTORY_SHADOW_TYPED_EVICT=<frames>`: every that many frames, the
/// typed shadows no slot of any live view heap names any more go (0, the
/// default: never, a shadow lives as long as its wrap).
fn shadow_evict_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_SHADOW_TYPED_EVICT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// mac: `VICTORY_SHADOW_TYPED_REFILL=1`: a typed shadow found again is copied
/// again from title memory (it is filled once when made otherwise, and reads
/// stale data where the title rewrote it).
fn shadow_refill() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SHADOW_TYPED_REFILL").is_ok_and(|v| v.trim() == "1"))
}

/// mac (`VICTORY_SHADOW_TYPED_EVICT`, called once a frame from
/// `crate::metal::memory::reap`): every N frames, on a thread of its own,
/// the typed shadows no slot names go ([`sweep_shadows`]).
pub(crate) fn maybe_sweep_shadows(frame: u64) {
    static SWEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let n = shadow_evict_frames();
    if n == 0 || frame == 0 || !frame.is_multiple_of(n) || SHADOW_TYPED_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    if SWEEPING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("shadow-sweep".into()).spawn(|| {
        sweep_shadows();
        SWEEPING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        SWEEPING.store(false, Ordering::Release);
    }
}

/// Reject non-shadow IDs before probing the much smaller exact set. The
/// snapshot is immutable for a sweep. A bucket collision can only cause
/// another exact lookup. In particular, never clear a bit on removal.
struct ShadowBuckets([u64; 128]);

impl ShadowBuckets {
    #[inline]
    fn bit(id: u64) -> (usize, u64) {
        let bucket = id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 51;
        ((bucket >> 6) as usize, 1 << (bucket & 63))
    }

    fn from_ids(ids: impl Iterator<Item = u64>) -> Self {
        let mut bits = Self([0; 128]);
        for id in ids {
            let (word, mask) = Self::bit(id);
            bits.0[word] |= mask;
        }
        bits
    }

    #[inline]
    fn possible(&self, id: u64) -> bool {
        let (word, mask) = Self::bit(id);
        self.0[word] & mask != 0
    }
}

/// mac: the typed shadows that no slot of any live view heap names, and that
/// nobody looked up since this sweep began, go (their view and buffer
/// buried, so work in flight keeps them till it is done); the number gone.
/// Each slot is read under its stripe lock, which a slot's writer holds from
/// looking its shadow up until its entry is written ([`repoint`]): a writer
/// that found a shadow before the sweep began has written the slot by the
/// time the sweep reads it, and one after stamps the shadow with this
/// sweep's epoch, which keeps it.
fn sweep_shadows() -> usize {
    let started = std::time::Instant::now();
    let epoch = SHADOW_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
    let mut unnamed: std::collections::HashSet<u64, crate::fast_keys::Keys> = {
        let guard = SHADOW_TYPED.read().unwrap_or_else(|e| e.into_inner());
        guard.iter().flat_map(|m| m.values()).flat_map(|w| w.values()).map(|s| s.resource_id).collect()
    };
    if unnamed.is_empty() {
        return 0;
    }
    let candidates = ShadowBuckets::from_ids(unnamed.iter().copied());
    let heaps: Vec<Arc<MetalHeap>> = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.iter().flat_map(|m| m.values()).filter_map(Weak::upgrade).collect()
    };
    let mut slots = 0usize;
    for heap in heaps.iter().filter(|h| !h.sampler) {
        let count = heap.count as usize;
        let mut first = 0;
        while first < count && !unnamed.is_empty() {
            let end = (first + 256).min(count);
            let _stripe = heap.slot_locks[(first >> 8) & (SLOT_LOCKS - 1)].lock().unwrap_or_else(|e| e.into_inner());
            for idx in first..end {
                // (And what the GPU is yet to write there, every entry of it: work submitted between
                // two of them reads the first.)
                heap.waiting(idx, |waits| {
                    unnamed.remove(&waits.last.1.view);
                    for w in waits.waiting.iter() {
                        unnamed.remove(&w.entry.view);
                    }
                });
                // SAFETY: inside the entries; `Entry` is three `u64`s, 8-byte aligned.
                let words = unsafe { &*(heap.entries.add(idx).cast::<[AtomicU64; 3]>()) };
                let view = words[1].load(Ordering::Acquire);
                if candidates.possible(view) {
                    unnamed.remove(&view);
                }
            }
            slots += end - first;
            first = end;
        }
    }
    let (mut gone, mut gone_bytes, mut kept) = (0usize, 0u64, 0usize);
    {
        let mut guard = SHADOW_TYPED.write().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = guard.as_mut() {
            for by_wrap in map.values_mut() {
                by_wrap.retain(|_, s| {
                    if unnamed.contains(&s.resource_id) && s.stamp.load(Ordering::Acquire) < epoch {
                        crate::metal::memory::bury_view(s.view_handle);
                        crate::metal::memory::bury(s.buf_handle);
                        gone += 1;
                        gone_bytes += s.alloc_len;
                        false
                    } else {
                        kept += 1;
                        true
                    }
                });
            }
            map.retain(|_, w| !w.is_empty());
        }
        SHADOW_TYPED_COUNT.fetch_sub(gone, Ordering::Relaxed);
    }
    SHADOWS_SWEPT.fetch_add(gone as u64, Ordering::Relaxed);
    tracing::info!(
        "typed shadows swept (VICTORY_SHADOW_TYPED_EVICT): {gone} gone ({:.1} MiB), {kept} kept, {} gone since the start; {slots} slots of {} heaps read in {:.1} ms",
        gone_bytes as f64 / 1048576.0,
        SHADOWS_SWEPT.load(Ordering::Relaxed),
        heaps.len(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    gone
}

/// mac: typed shadows swept since the start.
static SHADOWS_SWEPT: AtomicU64 = AtomicU64::new(0);

type ShadowKey = (u64, u64, u32);
type ShadowMap = HashMap<u64, HashMap<ShadowKey, ShadowTyped>>;
static SHADOW_TYPED: RwLock<Option<ShadowMap>> = RwLock::new(None);
static SHADOW_TYPED_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// mac: the typed-view shadows now in the cache (the "buffer sources" line).
pub(crate) fn shadow_typed_count() -> usize {
    SHADOW_TYPED_COUNT.load(Ordering::Relaxed)
}

/// Copies (or widens 12->16 B/element when `widen_w` is `Some`) `src_bytes`
/// from title memory `address` into shared Metal buffer memory `dst_cpu`.
fn fill_shadow_typed(address: u64, src_bytes: usize, dst_cpu: usize, widen_w: Option<u32>, tmp: &mut Vec<u8>) -> bool {
    tmp.resize(src_bytes, 0);
    if !crate::host::read_into(address as *const u8, &mut tmp[..src_bytes]) {
        return false;
    }
    if let Some(w) = widen_w {
        let count = src_bytes / 12;
        // SAFETY: `dst_cpu` is a live Metal shared buffer of at least `count * 16` bytes.
        let dst = unsafe { std::slice::from_raw_parts_mut(dst_cpu as *mut u32, count * 4) };
        for i in 0..count {
            let s = i * 12;
            dst[i * 4] = u32::from_le_bytes(tmp[s..s + 4].try_into().unwrap());
            dst[i * 4 + 1] = u32::from_le_bytes(tmp[s + 4..s + 8].try_into().unwrap());
            dst[i * 4 + 2] = u32::from_le_bytes(tmp[s + 8..s + 12].try_into().unwrap());
            dst[i * 4 + 3] = w;
        }
    } else {
        // SAFETY: `dst_cpu` is a live Metal shared buffer of at least `src_bytes` bytes.
        let dst = unsafe { std::slice::from_raw_parts_mut(dst_cpu as *mut u8, src_bytes) };
        dst.copy_from_slice(&tmp[..src_bytes]);
    }
    true
}

fn shadow_typed_view(
    wrap_id: u64,
    address: u64,
    src_bytes: u64,
    dxgi: u32,
    mtl_format: u64,
    texels: u64,
    dst_elem_bytes: u64,
    widen_w: Option<u32>,
) -> Result<u64, usize> {
    const MAX_SHADOW_BYTES: u64 = 16 << 20;
    let dst_bytes = texels.checked_mul(dst_elem_bytes).ok_or(0usize)?;
    if src_bytes == 0 || dst_bytes == 0 || dst_bytes > MAX_SHADOW_BYTES {
        return Err(0);
    }
    let key = (address, src_bytes, dxgi);
    {
        let guard = SHADOW_TYPED.read().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = guard.as_ref().and_then(|m| m.get(&wrap_id)).and_then(|w| w.get(&key)) {
            s.stamp.store(SHADOW_EPOCH.load(Ordering::Acquire), Ordering::Release);
            if shadow_refill() {
                // The buffer lives while its entry does, and a sweep takes it
                // out only under the write lock.
                let _ = fill_shadow_typed(address, src_bytes as usize, s.buf_cpu, s.widen_w, &mut Vec::new());
            }
            return Ok(s.resource_id);
        }
    }
    let m = crate::metal::metal().ok_or(4usize)?;
    // 64 KiB multiple so `make_buffer` suballocates from `buf_heaps` with no residency churn.
    let alloc_len = (dst_bytes as usize).next_multiple_of(65536);
    let buf = m.new_buffer_from(alloc_len, crate::metal::buffer_sources::Source::Shadow).ok_or(4usize)?;
    let mut tmp = Vec::new();
    let _ = fill_shadow_typed(address, src_bytes as usize, buf.cpu, widen_w, &mut tmp);
    let Some(v) = m.buffer_view(buf.handle, 0, texels, mtl_format, dst_elem_bytes) else {
        crate::metal::memory::bury(buf.handle);
        return Err(4);
    };
    let mut guard = SHADOW_TYPED.write().unwrap_or_else(|e| e.into_inner());
    let entry = guard.get_or_insert_with(HashMap::new).entry(wrap_id).or_default();
    if let Some(existing) = entry.get(&key) {
        existing.stamp.store(SHADOW_EPOCH.load(Ordering::Acquire), Ordering::Release);
        crate::metal::memory::bury_view(v.handle);
        crate::metal::memory::bury(buf.handle);
        return Ok(existing.resource_id);
    }
    let id = v.resource_id;
    entry.insert(
        key,
        ShadowTyped {
            view_handle: v.handle,
            buf_handle: buf.handle,
            resource_id: id,
            stamp: AtomicU64::new(SHADOW_EPOCH.load(Ordering::Acquire)),
            buf_cpu: buf.cpu,
            alloc_len: alloc_len as u64,
            widen_w,
        },
    );
    SHADOW_TYPED_COUNT.fetch_add(1, Ordering::Relaxed);
    Ok(id)
}

/// A texture buffer for a typed view of `size` bytes of title memory at
/// `address` in DXGI format `dxgi`: its resource id. Widens `RGB32` SRVs
/// (`dxgi=6/7/8`) to `RGBA32`, clamps to the available contiguous wrap prefix,
/// and shadows unaligned (`offset % 16 != 0`) typed SRVs so shaders read real
/// data instead of zeros.
fn typed_view(
    place: Option<crate::metal::memory::Place>,
    address: u64,
    size: u64,
    dxgi: u32,
    unordered: bool,
    meta: &mut SlotMeta,
) -> Result<u64, usize> {
    use crate::metal::format;
    let pc = crate::resource::pc_format(dxgi);
    let (bytes, block) = crate::resource::element(dxgi).ok_or(0usize)?;
    if bytes == 0 || size < bytes {
        return Err(0);
    }
    if block != 1 {
        return Err(1);
    }
    let Some(place) = place else {
        if address >= 0x10000 {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 12 {
                tracing::warn!(address = format_args!("{address:#x}"), size, dxgi, "metal: a typed view outside any wrap");
            }
        }
        return Err(3);
    };
    let avail = place.left as u64;
    if avail < size {
        // Re-mirror this slot if tail pages arrive later, while reading the valid prefix now.
        if address != 0 {
            meta.missed_va = address.saturating_add(avail);
        }
        if avail < bytes {
            return Err(3);
        }
    }
    let effective = size.min(avail);
    // 3-channel 32-bit typed SRVs (`R32G32B32_FLOAT/UINT/SINT`, dxgi=6/7/8):
    // Metal has no 96-bit texture buffer format, so widen to RGBA32 (matching D3D12).
    if matches!(pc, 6..=8) {
        if unordered {
            return Err(0);
        }
        let (mtl_fmt, w) = match pc {
            6 => (format::mtl::RGBA32_FLOAT, 1.0f32.to_bits()),
            7 => (format::mtl::RGBA32_UINT, 1u32),
            _ => (format::mtl::RGBA32_SINT, 1u32),
        };
        let texels = effective / 12;
        return shadow_typed_view(place.wrap_id, address, texels * 12, dxgi, mtl_fmt, texels, 16, Some(w));
    }
    let format = format::pixel(pc);
    if format == format::mtl::INVALID {
        return Err(0);
    }
    let width = effective / bytes;
    if place.offset % 16 != 0 {
        if unordered {
            return Err(2);
        }
        return shadow_typed_view(place.wrap_id, address, width * bytes, dxgi, format, width, bytes, None);
    }
    let key = (place.handle, place.offset, width, format);
    let shard = typed_shard(place.wrap_id);
    if let Some(&(_, id)) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&place.wrap_id))
        .and_then(|w| w.get(&key))
    {
        return Ok(id);
    }
    let mut typed = shard.write().unwrap_or_else(|e| e.into_inner());
    let by_wrap = typed.get_or_insert_with(TypedMap::default).entry(place.wrap_id).or_default();
    if let Some(&(_, id)) = by_wrap.get(&key) {
        return Ok(id);
    }
    let v = crate::metal::metal().and_then(|m| m.buffer_view(place.handle, place.offset, width, format, bytes)).ok_or(4usize)?;
    by_wrap.insert(key, (v.handle, v.resource_id));
    Ok(v.resource_id)
}

/// mac (`VICTORY_HEAP_SYNC_CACHE=1`, [`made`]): the view record of table
/// entry `index` under `generation` is spent (`super::forget`: its resource
/// is released): what it was made is no longer kept.
pub(crate) fn forget_made(index: u32, generation: u32) {
    made::forget(u64::from(generation) << 32 | u64::from(index));
}

/// Wrap instance `wrap_id` is released (`crate::metal::memory`): the slots
/// made from it are made null, and its typed views are removed in O(1) and
/// returned to be buried once in-flight GPU work finishes.
pub(crate) fn wrap_gone(wrap_id: u64) -> Vec<Handle> {
    // mac (`VICTORY_HEAP_SYNC_CACHE=1`): what was kept as made from it is no
    // longer good (remembered whether or not a slot still names the wrap).
    made::wrap_gone(wrap_id);
    forget_uses(wrap_id);
    let mut views = Vec::new();
    if let Some(removed) = typed_shard(wrap_id)
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&wrap_id))
    {
        views.extend(removed.into_values().map(|(view, _)| view));
    }
    if SHADOW_TYPED_COUNT.load(Ordering::Relaxed) != 0
        && let Some(removed) = SHADOW_TYPED
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|m| m.remove(&wrap_id))
    {
        SHADOW_TYPED_COUNT.fetch_sub(removed.len(), Ordering::Relaxed);
        for s in removed.into_values() {
            views.push(s.view_handle);
            views.push(s.buf_handle);
        }
    }
    views
}

/// A buffer entry for `size` bytes of title memory at `address`: its GPU
/// address and size, or null where no wrap holds it.
fn buffer(address: u64, size: u64, meta: &mut SlotMeta) -> Entry {
    let view = stand_in(0).unwrap_or(0);
    match crate::metal::memory::translate(address, size) {
        Some(p) => {
            meta.wrap_id = p.wrap_id;
            meta.null_view = view;
            // mac (`made`): kept by its view record if one wrap holds all of it.
            if p.wrap_id != 0 && size <= p.left as u64 {
                meta.named = Some((address, size));
            } else {
                meta.unkept = unkept::PART;
            }
            Entry { gpu: p.gpu, view, metadata: size.min(p.left as u64) & 0xffff_ffff }
        }
        None => {
            meta.unkept = unkept::NO_WRAP;
            if address != 0 {
                meta.missed_va = address;
            }
            Entry { gpu: pages::null_gpu(false), view, metadata: 0 }
        }
    }
}

/// Metal sampler states by D3D12 description, made once each.
static SAMPLERS: Mutex<Option<HashMap<[u32; 13], (Handle, u64)>>> = Mutex::new(None);

/// A sampler entry for a D3D12 sampler description (as 13 words: filter,
/// address U V W, LOD bias, anisotropy, compare, border RGBA, LOD min and
/// max): the Metal sampler's id, and its LOD bias in the metadata.
fn sampler_entry(words: [u32; 13]) -> Entry {
    let mut map = SAMPLERS.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    let id = match map.get(&words) {
        Some(&(_, id)) => id,
        None => {
            let Some(m) = crate::metal::metal() else { return Entry::default() };
            let Some(s) = m.sampler(sampler_args(&words)) else { return Entry::default() };
            // (Log only.) The converter applies a sampler's LOD bias with bit 8 of `VICTORY_METAL_MSC_FLAGS` alone.
            if f32::from_bits(words[4]) != 0.0 {
                let biased = 1 + map.keys().filter(|w| f32::from_bits(w[4]) != 0.0).count();
                if biased <= 24 {
                    tracing::info!(
                        bias = f32::from_bits(words[4]), filter = format_args!("{:#x}", words[0]), aniso = words[5], biased, of = map.len() + 1,
                        "metal: a sampler with a level bias"
                    );
                }
            }
            map.insert(words, (s.handle, s.resource_id));
            s.resource_id
        }
    };
    Entry { gpu: id, view: 0, metadata: u64::from(words[4]) }
}

/// The table Apple's converter adds after a root signature's parameters
/// when it has static samplers (its reflection: a `Table` of slot and space
/// −1 at the end of the top-level argument buffer): a sampler entry per
/// static sampler, in the root signature's order, as heap entries are. The
/// shaders read it for the samplers they do not make constant; without it
/// they read a pointer from past the arguments (shader validation: a load
/// at offset 32 of a 32-byte argument buffer). Tables are shared by every
/// pipeline with the same samplers; their GPU address.
pub(crate) fn static_sampler_table(samplers: &[victory_shader::emit::root::RootSampler]) -> Option<u64> {
    if samplers.is_empty() {
        return None;
    }
    // D3D12_SAMPLER_DESC words: the filter the host takes, address modes,
    // LOD bias, anisotropy, comparison, border colour, LOD range.
    let words: Vec<[u32; 13]> = samplers
        .iter()
        .map(|r| {
            let s = &r.sampler;
            // D3D12_STATIC_BORDER_COLOR: transparent black, opaque black,
            // opaque white (and their integer forms).
            let border = match s.border {
                1 | 3 => [0.0, 0.0, 0.0, 1.0],
                2 | 4 => [1.0, 1.0, 1.0, 1.0],
                _ => [0.0f32; 4],
            };
            [
                r.filter,
                s.address[0],
                s.address[1],
                s.address[2],
                s.mip_lod_bias.to_bits(),
                s.max_anisotropy,
                s.comparison,
                border[0].to_bits(),
                border[1].to_bits(),
                border[2].to_bits(),
                border[3].to_bits(),
                s.min_lod.to_bits(),
                s.max_lod.to_bits(),
            ]
        })
        .collect();
    struct Tables {
        made: HashMap<Vec<[u32; 13]>, u64>,
        blocks: Vec<pages::Ours>,
        used: usize,
    }
    static TABLES: Mutex<Option<Tables>> = Mutex::new(None);
    const BLOCK: usize = 1 << 20;
    let mut tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    let t = tables.get_or_insert_with(|| Tables { made: HashMap::new(), blocks: Vec::new(), used: BLOCK });
    if let Some(&gpu) = t.made.get(&words) {
        return Some(gpu);
    }
    let bytes = words.len() * size_of::<Entry>();
    if bytes > BLOCK {
        return None;
    }
    if t.used + bytes > BLOCK {
        t.blocks.push(pages::Ours::new(BLOCK)?);
        t.used = 0;
    }
    let block = t.blocks.last()?;
    for (i, w) in words.iter().enumerate() {
        let e = sampler_entry(*w);
        // SAFETY: inside the block: `used + bytes` fits.
        unsafe { block.at.add(t.used).cast::<Entry>().add(i).write(e) };
    }
    let gpu = block.gpu + t.used as u64;
    t.used += bytes;
    t.made.insert(words, gpu);
    Some(gpu)
}

/// A D3D12 sampler description as Metal's.
fn sampler_args(w: &[u32; 13]) -> SamplerArgs {
    let filter = w[0];
    let linear = |bit: u32| u64::from(filter >> bit & 1);
    let anisotropic = filter & 0x40 != 0;
    let comparison = filter & 0x180 == 0x80;
    // D3D12 address modes (wrap 1, mirror 2, clamp 3, border 4, mirror
    // once 5) as Metal's.
    let address = |m: u32| match m {
        1 => 2,
        2 => 3,
        4 => 5,
        5 => 1,
        _ => 0,
    };
    // Metal's border colours: transparent black 0, opaque black 1, opaque
    // white 2. Depth/shadow samplers often specify (1, 0, 0, 0) for far-plane
    // white in R; map both (1, 1, 1, 1) and (1, 0, 0, 0) to opaque white.
    let (r, g, b, a) = (f32::from_bits(w[7]), f32::from_bits(w[8]), f32::from_bits(w[9]), f32::from_bits(w[10]));
    let border = if r >= 0.5 && (a >= 0.5 || (g < 0.5 && b < 0.5)) {
        2
    } else if a >= 0.5 {
        1
    } else {
        0
    };
    SamplerArgs {
        min: if anisotropic { 1 } else { linear(4) },
        mag: if anisotropic { 1 } else { linear(2) },
        // Metal: not mipmapped 0, nearest 1, linear 2.
        mip: 1 + linear(0),
        u: address(w[1]),
        v: address(w[2]),
        w: address(w[3]),
        compare: if comparison { crate::pipeline::metal::compare(windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC(w[6] as i32)) } else { 0 },
        anisotropy: if anisotropic { u64::from(w[5].clamp(1, 16)) } else { 1 },
        lod_min: u64::from(w[11]),
        lod_max: u64::from(w[12]),
        border,
        normalized: 1,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_keys_preserve_view_and_clear_comparisons() {
        for tag in [VIEW_TAG, 0, VIEW_TAG ^ 1] {
            for i in [0, 1, u32::MAX] {
                // Table generations, inline records of all three kinds and a zero payload.
                for generation in [0, 1, 2, 1 << 30, 2 << 30, 3 << 30, u32::MAX] {
                    let raw = u64::from(generation) << 32 | u64::from(i);
                    let key = slot_key(tag, i, generation);
                    let clear = tag != VIEW_TAG || raw == 0;
                    assert_eq!(key == 0, clear);
                    for cur in [0, raw, raw ^ 1, raw ^ (1 << 32), FORGOTTEN_KEY] {
                        let unchanged = (tag == VIEW_TAG && raw != 0 && cur == raw) || (clear && cur == 0);
                        assert_eq!(cur == key, unchanged, "tag {tag:x}, record {raw:x}, slot {cur:x}");
                    }
                }
            }
        }
    }

    #[cfg(victory_dxc_metal)]
    const TYPED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-typed.dxil"));

    /// Typed buffer views as texture buffers (`typed_view`): typed-test.hlsl
    /// reads 16 RGBA8 unorm texels through a typed SRV made from a view
    /// description and writes 3i + 1 through an R32 uint typed UAV, every
    /// value checked.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn typed_buffer_views_read_and_write_in_their_format() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "typed_buffer_views_read_and_write_in_their_format";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(TYPED, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("VICTORY_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, uav, out, heap) = (alloc(), alloc(), alloc(), alloc());
        for at in [data, uav, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            // Title buffers, so naming them leaves no window over memory
            // other tests take after (`pages::name_holding`).
            pages::name_buffer(at, 1 << 16);
        }
        // Texel k (from element 4, so 16 bytes in): bytes (k, 2k, 3k, 255).
        for k in 0..64u64 {
            // SAFETY: inside `data`.
            unsafe { ((data + (4 + k) * 4) as *mut [u8; 4]).write([k as u8, 2 * k as u8, 3 * k as u8, 255]) };
        }
        // An RGBA8_UNORM SRV of 64 elements from element 4; an R32_UINT UAV of 64.
        let mut srv = [0u32; 10];
        (srv[0], srv[1], srv[4], srv[6]) = (28, 1, 4, 64);
        let mut uav_desc = [0u32; 10];
        (uav_desc[0], uav_desc[1], uav_desc[4]) = (42, 1, 64);
        let entries = [
            Entry::default(),
            buffer_view(data, 1 << 16, Some(&srv), false, &mut SlotMeta::default()),
            buffer_view(uav, 1 << 16, Some(&uav_desc), true, &mut SlotMeta::default()),
            buffer(out, 1 << 16, &mut SlotMeta::default()),
        ];
        assert!(entries[1].view != 0 && entries[2].view != 0, "texture buffers made: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let arguments: Vec<u8> = [1u32, 2, 3, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0);
        // SAFETY: the outputs' first words; the GPU is done.
        let (floats, words) = unsafe { (std::slice::from_raw_parts(out as *const f32, 64), std::slice::from_raw_parts(uav as *const u32, 16)) };
        for k in 0..16 {
            let want = [k as f32 / 255.0, 2.0 * k as f32 / 255.0, 3.0 * k as f32 / 255.0, 1.0];
            for (j, w) in want.iter().enumerate() {
                assert!((floats[k * 4 + j] - w).abs() < 1e-3, "texel {k} channel {j}: {} for {w}", floats[k * 4 + j]);
            }
            assert_eq!(words[k], 3 * k as u32 + 1, "element {k} written in its format");
        }
        for at in [data, uav, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [data, uav, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// Whether slot `index` of `h` takes its entries at once again, waited for:
    /// another test's submission may have taken the late ones too.
    fn settled(h: &MetalHeap, index: usize) -> bool {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h.late_bits[index >> 6].load(Ordering::Acquire) & 1 << (index & 63) != 0 {
            if std::time::Instant::now() > until {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        true
    }

    /// Submits what is late, as `crate::metal::queue` does.
    fn submit_late() {
        crate::metal::queue::execute(crate::queue::for_test(), &[]);
    }

    fn numbered(v: u64) -> Entry {
        Entry { gpu: v, view: v + 1, metadata: v + 2 }
    }

    /// From the WinMac port (GPL-3.0).
    #[test]
    fn late_entries_are_written_by_the_gpu_and_hold_later_ones_back() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED late_entries_are_written_by_the_gpu_and_hold_later_ones_back: no Metal bridge");
            return;
        };
        // SAFETY: inside the entries.
        let read = |i: usize| unsafe { h.entries.add(i).read_volatile() };
        // (Kept from the other tests' submissions until it goes.)
        let alone = crate::metal::queue::hold_late_alone();
        h.set(5, numbered(10), false, None);
        assert_eq!(read(5), numbered(10), "written at once");
        h.set(5, numbered(20), true, None);
        h.set(5, numbered(30), false, None);
        h.set(6, numbered(40), false, None);
        assert_eq!(read(6), numbered(40), "other slots are written at once");
        drop(alone);
        submit_late();
        assert!(settled(&h, 5), "the slot takes entries at once again");
        assert_eq!(read(5), numbered(30), "the GPU wrote the slot's last entry");
        h.set(5, numbered(50), false, None);
        assert_eq!(read(5), numbered(50));
        assert_eq!(h.late_missed.load(Ordering::Relaxed), 0, "none the GPU left out");
    }

    /// From the WinMac port (GPL-3.0).
    #[test]
    fn a_heap_that_goes_drops_its_late_entries() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED a_heap_that_goes_drops_its_late_entries: no Metal bridge");
            return;
        };
        let _alone = crate::metal::queue::hold_late_alone();
        let at = Arc::as_ptr(&h) as usize;
        h.set(2, Entry::default(), true, None);
        drop(h);
        assert!(!LATE.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|e| e.heap == at), "no entry is left for a heap made at its address");
        let slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!slots.iter().flatten().any(|((heap, _), _)| *heap == at));
    }

    /// A slot with a late entry to come, written again through each of the
    /// functions that write slots: the last entry is the one that stays.
    #[test]
    fn every_writer_of_slots_goes_behind_a_late_entry() {
        let Some(h) = MetalHeap::new(false, 1 << 11) else {
            println!("SKIPPED every_writer_of_slots_goes_behind_a_late_entry: no Metal bridge");
            return;
        };
        let alone = crate::metal::queue::hold_late_alone();
        // SAFETY: inside the entries.
        let read = |i: usize| unsafe { h.entries.add(i).read_volatile() };
        // SAFETY: a fresh allocation of ours.
        let data = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(data as usize, 1 << 16);
        let place = crate::metal::memory::translate(data, 64).expect("wrapped");
        let first = [read(1), read(2), read(3)];
        for i in 1..4 {
            h.set(i, numbered(100), true, None);
        }
        // 1: the title clears it. 2: it is made from a view. 3: its wrap goes.
        h.clear_in_stripe(&mut h.slot_locks[0].lock().unwrap(), 1);
        let view = View::Constant(data, 256);
        let [i, generation] = super::super::inline::words(&view, false).expect("a constant buffer view named whole");
        let records = [[0u32; 4], [0; 4], [VIEW_TAG, i, generation, 0]];
        h.mirror(2, records[2].as_ptr() as u64);
        h.keys[3].store(7, Ordering::Release);
        h.slot_wraps[3].store(place.wrap_id, Ordering::Relaxed);
        h.slot_nulls[3].store(9, Ordering::Relaxed);
        h.note_use_chunk(place.wrap_id, 0);
        // The wrap's end (slot 2's too, so made again after).
        crate::metal::memory::unwrap(data as usize, 0);
        assert_eq!([read(1), read(2), read(3)], first, "nothing is written before the GPU writes it");
        drop(alone);
        submit_late();
        assert!((1..4).all(|i| settled(&h, i)));
        assert_eq!(read(1), unwritten(false), "cleared");
        assert_eq!(read(3), Entry { gpu: pages::null_gpu(false), view: 9, metadata: 0 }, "its wrap gone");
        assert_eq!((read(2).gpu, read(2).metadata), (pages::null_gpu(false), 0), "made, and its wrap gone");
        assert_eq!(h.keys[2].load(Ordering::Acquire), FORGOTTEN_KEY);
        assert_eq!(h.late_missed.load(Ordering::Relaxed), 0);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(data as *mut _, 0, MEM_RELEASE) };
    }

    /// [`repoint`] (a promoted texture's old id) finds an entry wherever it
    /// waits: before a stream takes it, and in the staging memory of a stream
    /// not submitted yet; and [`sweep_shadows`]' look counts what waits.
    #[test]
    fn a_promoted_id_is_changed_where_it_waits() {
        let (Some(m), Some(h)) = (crate::metal::metal(), MetalHeap::new(false, 8)) else {
            println!("SKIPPED a_promoted_id_is_changed_where_it_waits: no Metal bridge");
            return;
        };
        let alone = crate::metal::queue::hold_late_alone();
        // SAFETY: inside the entries.
        let read = |i: usize| unsafe { h.entries.add(i).read_volatile() };
        // Ids no texture has.
        let (old, new, other) = (0xdead_0000_0001u64, 0xdead_0000_0002u64, 0xdead_0000_0003u64);
        let entry = |view: u64| Entry { gpu: 0, view, metadata: 0 };
        h.set(1, entry(old), true, None); // waits
        h.set(2, entry(old), true, None); // behind it another
        h.set(2, entry(other), false, None);
        let waits = |i: usize| {
            let mut views = Vec::new();
            h.waiting(i, |w| views.extend(w.waiting.iter().map(|w| w.entry.view)));
            views
        };
        assert_eq!((waits(1), waits(2), waits(3)), (vec![old], vec![old, other], vec![]));
        let ids = HashMap::from([(old, new)]);
        assert_eq!(repoint(&ids), 2);
        assert_eq!((waits(1), waits(2)), (vec![new], vec![new, other]), "changed before a stream has them, none added");
        // In a stream, not submitted yet.
        h.set(3, entry(old), true, None);
        let mut stream = crate::metal::Stream::default();
        let (staging, taken) = take_late(&mut stream);
        let staging = staging.expect("staging memory");
        assert!(repoint(&ids) >= 1);
        assert_eq!(waits(3), [new, new], "and one more entry, as the GPU may have read the first");
        let serial = m.submit(&mut stream).expect("submitted");
        late_queued(taken);
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!((read(1), read(2), read(3)), (entry(new), entry(other), entry(new)), "the stream's copy was changed too");
        drop(staging);
        assert_eq!(waits(3), [new]);
        drop(alone);
        submit_late();
        assert!((1..4).all(|i| settled(&h, i)));
        assert_eq!(read(3), entry(new));
        assert_eq!(h.late_missed.load(Ordering::Relaxed), 0);
    }

    /// Submissions settled out of their order, or never sent: a slot ends with
    /// the last entry made, not with that of the last submission settled
    /// (found by review: the CPU wrote that one back).
    #[test]
    fn a_slot_keeps_its_last_entry_however_submissions_are_settled() {
        let (Some(m), Some(h)) = (crate::metal::metal(), MetalHeap::new(false, 8)) else {
            println!("SKIPPED a_slot_keeps_its_last_entry_however_submissions_are_settled: no Metal bridge");
            return;
        };
        let _alone = crate::metal::queue::hold_late_alone();
        // SAFETY: inside the entries.
        let read = |i: usize| unsafe { h.entries.add(i).read_volatile() };
        let missed = || h.late_missed.load(Ordering::Relaxed);
        // `entry` in a submission of its own, run if `sent`; what keeps its staging memory.
        let submitted = |i: u32, entry: Entry, sent: bool| {
            h.set(i, entry, true, None);
            let mut stream = crate::metal::Stream::default();
            let (staging, taken) = take_late(&mut stream);
            if sent {
                let serial = m.submit(&mut stream).expect("submitted");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            }
            late_queued(taken);
            staging.expect("staging memory")
        };
        let clear = |i: usize| h.late_bits[0].load(Ordering::Acquire) & 1 << i == 0;

        // Both run; the second's is settled first.
        let (first, second) = (submitted(1, numbered(10), true), submitted(1, numbered(20), true));
        drop(second);
        assert!(!clear(1), "the first is still to be settled");
        drop(first);
        assert!(clear(1));
        assert_eq!((read(1), missed()), (numbered(20), 0), "the last entry stays, and none was missed");

        // The second never runs, and goes before the first is settled; then after.
        let (first, second) = (submitted(2, numbered(10), true), submitted(2, numbered(20), false));
        drop(second);
        assert_eq!(read(2), numbered(10));
        drop(first);
        assert_eq!((read(2), missed()), (numbered(20), 1), "the CPU wrote what the GPU did not");
        let (first, second) = (submitted(3, numbered(10), true), submitted(3, numbered(20), false));
        drop(first);
        drop(second);
        assert_eq!((read(3), missed()), (numbered(20), 2));

        // As the first, its texture promoted between the two.
        let (old, new) = (0xdead_0000_0011u64, 0xdead_0000_0012u64);
        let view = |view: u64| Entry { gpu: 0, view, metadata: 0 };
        let (first, second) = (submitted(4, numbered(10), true), submitted(4, view(old), true));
        drop(second);
        repoint(&HashMap::from([(old, new)]));
        assert_eq!(read(4), view(new), "changed in the slot");
        let mut waits = 0;
        h.waiting(4, |w| waits = w.waiting.len());
        assert_eq!(waits, 1, "no copy of the first made to run after the second");
        drop(first);
        assert!(clear(4));
        assert_eq!((read(4), missed()), (view(new), 2), "the new id stays");
    }

    /// The order on the GPU: work submitted before a slot's late entry reads
    /// the old view, though it still runs when the entry is made, and work
    /// after reads the new one.
    #[test]
    fn work_submitted_before_a_late_entry_reads_the_old_one() {
        let name = "work_submitted_before_a_late_entry_reads_the_old_one";
        let (Some(m), Some(h)) = (crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()), MetalHeap::new(false, 8)) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        let (.., pipeline, _) = past_views_program(m, true);
        let (data, out) = (views.memory[0], views.memory[1]);
        // Slots 1 and 3: typed views of 16 elements of `out`, from 0 and from 32. Slot 2: 16 dwords of `data`
        // from 0 (100 and on), and late from dword 16 (116 and on). (The strides are PastViews's: slot 3's too.)
        let typed = |first: u32| {
            let mut d = [0u32; 10];
            (d[0], d[1], d[2], d[4]) = (2, 1, first, 16);
            buffer_view(out, 1 << 16, Some(&d), true, &mut SlotMeta::default())
        };
        let raw = |first: u32| {
            let mut d = [0u32; 10];
            (d[0], d[1], d[4], d[6], d[8]) = (39, 1, first, 16, 1);
            buffer_view(data, 1 << 16, Some(&d), false, &mut SlotMeta::default())
        };
        // SAFETY: the strides table's fourth dword; the GPU is idle.
        unsafe { (views.memory[2] as *mut u32).add(3).write(16) };
        h.set(1, typed(0), false, None);
        h.set(3, typed(32), false, None);
        for round in 0..8 {
            let alone = crate::metal::queue::hold_late_alone();
            h.set(2, raw(0), false, None);
            // SAFETY: the GPU is idle; `out`'s 64 KiB.
            unsafe { std::slice::from_raw_parts_mut(out as *mut f32, 1 << 14) }.fill(-1.0);
            let dispatch = |s: &mut crate::metal::Stream, uav: u32| {
                s.dispatch(pipeline.handle, pipeline.threads, (h.handle(), 0), &views.arguments(uav, 2, 0, 0), [1, 1, 1]);
            };
            // Long: thousands of dispatches one after another, the last one's stores stay.
            let mut before = crate::metal::Stream::default();
            for _ in 0..4000 {
                dispatch(&mut before, 1);
                before.barrier();
            }
            let first = m.submit(&mut before).expect("submitted");
            h.set(2, raw(16), true, None);
            let running = m.completed() < first;
            let mut after = crate::metal::Stream::default();
            let (staging, taken) = take_late(&mut after);
            dispatch(&mut after, 3);
            let serial = m.submit(&mut after).expect("submitted");
            late_queued(taken);
            drop(alone);
            assert!(m.wait(serial, std::time::Duration::from_secs(20)) >= serial, "the GPU did not finish");
            assert_eq!(m.errors(), 0);
            drop(staging);
            // SAFETY: the GPU is done; inside `out`.
            let all = unsafe { std::slice::from_raw_parts(out as *const [f32; 4], 48) };
            for k in 0..16 {
                assert_eq!(all[k], [100.0 + k as f32; 4], "round {round}: before, element {k}");
                assert_eq!(all[32 + k], [116.0 + k as f32; 4], "round {round}: after, element {k}");
            }
            if round == 0 {
                println!("{name}: the first still ran when the entry was made: {running}");
            }
            assert!(settled(&h, 2));
        }
        assert_eq!(h.late_missed.load(Ordering::Relaxed), 0);
        m.release(pipeline.handle);
    }

    /// Submissions of several threads at once (`execute`): a slot's late
    /// entries are written in the order they were made, whoever takes them.
    #[test]
    fn threads_submitting_at_once_keep_a_slots_order() {
        let Some(h) = MetalHeap::new(false, 64) else {
            println!("SKIPPED threads_submitting_at_once_keep_a_slots_order: no Metal bridge");
            return;
        };
        let next = Mutex::new(1u64);
        let done = std::sync::atomic::AtomicBool::new(false);
        // SAFETY: inside the entries.
        let read = |i: usize| unsafe { h.entries.add(i).read_volatile() };
        h.set(9, numbered(0), false, None);
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..4)
                .map(|t| {
                    let (h, next) = (&h, &next);
                    s.spawn(move || {
                        for k in 0..400u64 {
                            {
                                let mut n = next.lock().unwrap();
                                h.set(9, numbered(*n), (k + t) % 3 != 0, None);
                                *n += 1;
                            }
                            submit_late();
                        }
                    })
                })
                .collect();
            s.spawn(|| {
                let (mut seen, mut changes) = (0, 0);
                while !done.load(Ordering::Acquire) {
                    let now = read(9).gpu;
                    assert!(now >= seen, "entry {now} after {seen}");
                    changes += u32::from(now != seen);
                    seen = now;
                }
                println!("threads_submitting_at_once_keep_a_slots_order: {changes} changes seen");
            });
            for w in workers {
                w.join().unwrap();
            }
            let ended = settled(&h, 9);
            done.store(true, Ordering::Release);
            assert!(ended);
        });
        assert_eq!(read(9), numbered(1600), "the last one stays");
        assert_eq!(h.late_missed.load(Ordering::Relaxed), 0);
    }

    /// What the tests of `VICTORY_METAL_NOBOUNDS` run: programs of
    /// `test_programs::read_and_store` over a raw view of 16 dwords (100 and
    /// on, as floats; as many again and more lie past it) and a typed view
    /// of 16 elements, the fifth to the twentieth of `out`.
    struct PastViews {
        m: &'static crate::metal::Metal,
        memory: [u64; 4],
        heap: crate::metal::Wrapped,
        strides: crate::metal::Wrapped,
        layout: crate::pipeline::layout::Layout,
        user: Vec<victory_shader::emit::UserData>,
        threads: [u64; 3],
    }

    /// A test program's emitter.
    type PastViewsProgram = fn(victory_shader::emit::Options) -> Result<victory_shader::emit::HostShader, victory_shader::ShaderError>;

    /// A pipeline of [`PastViews`]'s program, and the container it is of.
    fn past_views_program(m: &crate::metal::Metal, store_guard: bool) -> (victory_shader::emit::HostShader, crate::pipeline::layout::Layout, crate::metal::ComputePipeline, Vec<u8>) {
        past_views_pipeline(m, victory_shader::emit::test_programs::read_and_store, store_guard)
    }

    /// [`past_views_program`] of `program`, whose user data are the same.
    fn past_views_pipeline(m: &crate::metal::Metal, program: PastViewsProgram, store_guard: bool) -> (victory_shader::emit::HostShader, crate::pipeline::layout::Layout, crate::metal::ComputePipeline, Vec<u8>) {
        use victory_shader::emit::Options;
        use victory_shader::emit::root::{Visibility, with_root_signature};
        let host = program(Options { store_guard, ..Options::default() }).expect("translated");
        let layout = crate::pipeline::layout::layout(&[(&host, Visibility::All)], true, true);
        let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
        let pipeline = m.compute_pipeline(&container).expect("pipeline");
        (host, layout, pipeline, container)
    }

    impl PastViews {
        fn new(m: &'static crate::metal::Metal) -> PastViews {
            // SAFETY: fresh allocations of ours.
            let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
            let memory @ [data, out, strides, heap] = [alloc(), alloc(), alloc(), alloc()];
            for at in [data, out] {
                crate::metal::memory::wrap(at as usize, 1 << 16);
                pages::name_buffer(at, 1 << 16);
            }
            for k in 0..64u64 {
                // SAFETY: inside `data`.
                unsafe { ((data + 4 * k) as *mut f32).write(100.0 + k as f32) };
            }
            // R32_TYPELESS, raw; R32G32B32A32_FLOAT; the first, unordered.
            let (mut srv, mut uav, mut raw) = ([0u32; 10], [0u32; 10], [0u32; 10]);
            (srv[0], srv[1], srv[6], srv[8]) = (39, 1, 16, 1);
            (uav[0], uav[1], uav[2], uav[4]) = (2, 1, 4, 16);
            (raw[0], raw[1], raw[4], raw[8]) = (39, 1, 16, 1);
            let entries = [
                Entry::default(),
                buffer_view(out, 1 << 16, Some(&uav), true, &mut SlotMeta::default()),
                buffer_view(data, 1 << 16, Some(&srv), false, &mut SlotMeta::default()),
                buffer_view(data, 1 << 16, Some(&raw), true, &mut SlotMeta::default()),
            ];
            assert_eq!((entries[1].metadata, entries[2].metadata, entries[3].metadata), (256, 64, 64));
            // SAFETY: the heap's first entries, and the view-stride table's.
            unsafe {
                std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, entries.len());
                (strides as *mut [u32; 4]).write([0, 16, 4, 4]);
            }
            let (host, layout, pipeline, _) = past_views_program(m, true);
            m.release(pipeline.handle);
            PastViews {
                m,
                memory,
                heap: m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap"),
                strides: m.wrap(strides as *const u8, 1 << 16).expect("wrap the strides"),
                layout,
                user: host.user_data,
                threads: pipeline.threads,
            }
        }

        /// The program's root arguments: its typed view at heap slot `uav`, its
        /// raw one at `srv`, read from byte `at` and stored from element `to`.
        fn arguments(&self, uav: u32, srv: u32, at: u32, to: u32) -> Vec<u8> {
            use victory_shader::emit::root::ParamKind;
            use victory_shader::native::RootType;
            let mut arguments = Vec::new();
            for param in &self.layout.root.params {
                match param.kind {
                    ParamKind::Constants { dwords } => {
                        let mut user = vec![0u32; dwords as usize];
                        for u in &self.user {
                            // (A table is its place in the title's heap: 32 bytes a slot.)
                            user[u.index as usize] = match (u.root, u.slot) {
                                (RootType::Table, 0) => uav * 32,
                                (RootType::Table, 1) => srv * 32,
                                (RootType::Constants, 2) => at,
                                (RootType::Constants, 3) => to,
                                other => panic!("{other:?}"),
                            };
                        }
                        arguments.extend(user.iter().flat_map(|v| v.to_le_bytes()));
                    }
                    _ => {
                        arguments.resize(arguments.len().next_multiple_of(8), 0);
                        arguments.extend(self.strides.gpu.to_le_bytes());
                    }
                }
            }
            arguments
        }

        /// The 48 elements of `out` from the typed view's first (its 16, then
        /// 32 past its end; -1 where nothing was stored), after a dispatch
        /// that reads from byte `at` and stores from element `to`.
        fn run(&self, pipeline: Handle, at: u32, to: u32) -> Vec<[f32; 4]> {
            self.run_on(pipeline, 2, at, to)
        }

        /// [`PastViews::run`] with the raw view at heap slot `raw`: 2 to read,
        /// 3 the same bytes unordered.
        fn run_on(&self, pipeline: Handle, raw: u32, at: u32, to: u32) -> Vec<[f32; 4]> {
            let arguments = self.arguments(1, raw, at, to);
            let out = self.memory[1];
            // SAFETY: the GPU is idle; `out`'s 64 KiB.
            unsafe { std::slice::from_raw_parts_mut(out as *mut f32, 1 << 14) }.fill(-1.0);
            let mut s = crate::metal::Stream::default();
            s.dispatch(pipeline, self.threads, (self.heap.handle, 0), &arguments, [1, 1, 1]);
            let serial = self.m.submit(&mut s).expect("submit");
            assert!(self.m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            assert_eq!(self.m.errors(), 0);
            // SAFETY: the GPU is done; inside `out`.
            let all = unsafe { std::slice::from_raw_parts(out as *const [f32; 4], 1 << 12) };
            assert!(all[..4].iter().chain(&all[52..]).all(|e| *e == [-1.0; 4]), "stored before the view or far past it");
            all[4..52].to_vec()
        }

        /// What [`PastViews::run`] is to give with its stores kept inside the
        /// view: 16 elements counted up from `from`, or of 0.
        fn want(from: Option<f32>) -> Vec<[f32; 4]> {
            (0..48).map(|k| if k < 16 { [from.map_or(0.0, |f| f + k as f32); 4] } else { [-1.0; 4] }).collect()
        }
    }

    impl Drop for PastViews {
        fn drop(&mut self) {
            for at in &self.memory[..2] {
                pages::buffer_released(*at, 1 << 16);
                crate::metal::memory::unwrap(*at as usize, 0);
            }
            self.m.release(self.heap.handle);
            self.m.release(self.strides.handle);
            for at in self.memory {
                // SAFETY: ours, no longer used.
                unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
            }
        }
    }

    /// `VICTORY_METAL_NOBOUNDS`: a pipeline's second one, of the same container
    /// without bounds checks, is another program (it reads past a view's end
    /// where the first reads 0), runs in the first one's place, and leaves
    /// other pipelines of that container as they are; and with
    /// `Options::store_guard` neither stores past a typed view's end, and both
    /// store all of it. (With `VICTORY_METAL_AB=bounds` in the shell: the
    /// first half, where the first runs.)
    #[test]
    fn a_pipeline_without_bounds_checks_reads_past_a_view_and_stores_inside_it() {
        let name = "a_pipeline_without_bounds_checks_reads_past_a_view_and_stores_inside_it";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        // Two pipelines of one container; the first gets one without checks.
        let (guarded, _, swapped, container) = past_views_program(m, true);
        let (.., checked, again) = past_views_program(m, true);
        assert!(container == again && swapped.handle != checked.handle);
        match m.without_bounds(&container, swapped.handle, 2, 0xA) {
            Ok(()) => {}
            // VICTORY_METAL_MSC_FLAGS without bit 1: both would be built alike, so there is no second one.
            Err(e) if e.contains("no bounds checks to leave out") => {
                assert_eq!(views.run(swapped.handle, 64, 0), views.run(checked.handle, 64, 0));
                println!("{name}: refused: {e}");
                return;
            }
            Err(e) => panic!("a pipeline without bounds checks: {e}"),
        }
        let (open, layout, bare, container) = past_views_program(m, false);
        assert!(guarded.dxil != open.dxil && layout == views.layout);
        m.without_bounds(&container, bare.handle, 2, 0xB).expect("a pipeline without bounds checks");
        for (label, pipeline) in [("with checks", checked.handle), ("without checks", swapped.handle)] {
            assert_eq!(views.run(pipeline, 0, 0), PastViews::want(Some(100.0)), "{label}: the whole view, and 16 stores past its end dropped");
            for far in [16, 1 << 20, u32::MAX - 31] {
                assert!(views.run(pipeline, 0, far).iter().all(|e| *e == [-1.0; 4]), "{label}: stores from element {far}");
            }
        }
        assert_eq!(views.run(checked.handle, 64, 0), PastViews::want(None), "with checks, reads past the end are 0");
        let half_a = std::env::var("VICTORY_METAL_AB").is_ok_and(|v| v == "bounds");
        assert_eq!(views.run(swapped.handle, 64, 0), PastViews::want((!half_a).then_some(116.0)), "without, what lies there");
        let past = views.run(bare.handle, 0, 0)[16..].iter().filter(|e| **e != [-1.0; 4]).count();
        println!("{name}: with neither checks nor the guard, {past} of 16 stores past the typed view's end were made");
        for p in [swapped.handle, checked.handle, bare.handle] {
            m.release(p);
        }
    }

    /// `Options::store_guard`: the atomics and the byte and half stores of a
    /// program without bounds checks stay inside their view too, those past
    /// its end change nothing, and an atomic past it gives 0; as with the
    /// checks. (A byte's or a half's store is two atomics.)
    #[test]
    fn atomics_and_small_stores_without_bounds_checks_stay_inside_a_view() {
        use victory_shader::emit::test_programs::{STORE_THREADS, count_and_store_parts};
        let name = "atomics_and_small_stores_without_bounds_checks_stay_inside_a_view";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        let (_, layout, swapped, container) = past_views_pipeline(m, count_and_store_parts, true);
        let (.., checked, again) = past_views_pipeline(m, count_and_store_parts, true);
        assert!(container == again && swapped.handle != checked.handle && layout == views.layout);
        let (.., bare, open) = past_views_pipeline(m, count_and_store_parts, false);
        assert!(open != container);
        for (container, handle, tag) in [(&container, swapped.handle, 0xC), (&open, bare.handle, 0xD)] {
            match m.without_bounds(container, handle, 2, tag) {
                Ok(()) => {}
                // VICTORY_METAL_MSC_FLAGS without bit 1: both would be built alike, so there is no second one.
                Err(e) if e.contains("no bounds checks to leave out") => println!("{name}: refused: {e}"),
                Err(e) => panic!("a pipeline without bounds checks: {e}"),
            }
        }
        let data = views.memory[0] as *mut u32;
        let before = |k: u32| (100.0 + k as f32).to_bits();
        // The raw view's 16 dwords and 48 past it, after a dispatch from byte `at`, and what the
        // threads whose element is in the typed view found.
        let go = |pipeline: Handle, at: u32| {
            for k in 0..64u32 {
                // SAFETY: inside `data`; the GPU is idle.
                unsafe { data.add(k as usize).write(before(k)) };
            }
            let found = views.run_on(pipeline, 3, at, 0);
            // SAFETY: the GPU is done; inside `data`.
            let now = unsafe { std::slice::from_raw_parts(data, 64) }.to_vec();
            (now, found[..16].iter().map(|e| e[0]).collect::<Vec<f32>>())
        };
        // One more, then its byte 1 is 9 and its upper half 7.
        let after = |k: u32| ((before(k) + 1) & 0xFF) | 9 << 8 | 7 << 16;
        for (label, pipeline) in [("with checks", checked.handle), ("without checks", swapped.handle)] {
            for first in [0u32, 8, 15] {
                let (now, found) = go(pipeline, 4 * first);
                let written = |k: u32| (first..(first + STORE_THREADS).min(16)).contains(&k);
                let want: Vec<u32> = (0..64).map(|k| if written(k) { after(k) } else { before(k) }).collect();
                assert_eq!(now, want, "{label}: the memory from dword {first}");
                let want: Vec<f32> = (0..16).map(|t| if first + t < 16 { before(first + t) as f32 } else { 0.0 }).collect();
                assert_eq!(found, want, "{label}: what the atomics gave from dword {first}");
            }
            for far in [64, 1 << 20, u32::MAX - 127] {
                let (now, found) = go(pipeline, far);
                assert!((0..64).all(|k| now[k as usize] == before(k)), "{label}: something was written from byte {far}");
                assert_eq!(found, [0.0; 16], "{label}: what the atomics gave from byte {far}");
            }
        }
        let past = go(bare.handle, 0).0[16..].iter().zip(16..).filter(|&(v, k)| *v != before(k)).count();
        println!("{name}: with neither checks nor the guard, {past} of 16 dwords past the view's end were written");
        for p in [swapped.handle, checked.handle, bare.handle] {
            m.release(p);
        }
    }

    /// `VICTORY_LOOP_CONSTANTS` (`Options::loop_constants`): a program whose
    /// loop reads constants gives the same with them read once a group: from
    /// the view, from an address read from it, and past its end in a branch
    /// taken once (0, and no fault, also where the branch is never taken and
    /// for a null view).
    #[test]
    fn constants_shared_by_a_group_are_those_the_loop_read() {
        use victory_shader::emit::root::{Visibility, with_root_signature};
        use victory_shader::emit::{Options, test_programs};
        let name = "constants_shared_by_a_group_are_those_the_loop_read";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        let made = [false, true].map(|loop_constants| {
            let host = test_programs::loop_constants(Options { loop_constants, store_guard: true, ..Options::default() }).expect("translated");
            let layout = crate::pipeline::layout::layout(&[(&host, Visibility::All)], true, true);
            assert!(layout == views.layout);
            let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
            (host.dxil, m.compute_pipeline(&container).expect("pipeline").handle)
        });
        let shares = |dxil: &[u8]| dxil.windows(8).any(|w| w == b"loop_con") || made[0].0.len() < dxil.len();
        assert!(made[0].0 != made[1].0 && shares(&made[1].0), "nothing was shared");
        let mut random = 0x1234_5679u32;
        for round in 0..64 {
            for k in 0..64u64 {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let value = if k == 15 { (random >> 8) % 20 * 4 } else { (random as i32 as f32 / 65536.0).to_bits() };
                // SAFETY: the GPU is idle; inside `data`.
                unsafe { ((views.memory[0] + 4 * k) as *mut u32).write(value) };
            }
            let [plain, shared] = [0, 1].map(|k: usize| views.run(made[k].1, 0, 0));
            // On the CPU, as the program does it.
            // SAFETY: as above.
            let data = |byte: u32| if byte < 64 { unsafe { ((views.memory[0] + u64::from(byte)) as *const f32).read() } } else { 0.0 };
            // SAFETY: as above.
            let far = unsafe { ((views.memory[0] + 60) as *const u32).read() } + 4;
            for (t, (p, s)) in plain.iter().zip(&shared).enumerate().take(16) {
                let mut want = t as f32;
                for pass in 0..5 {
                    (0..24u32).for_each(|k| want = 0.5 * want + data(4 * (k % 15)));
                    want += data(far);
                    if pass == 3 {
                        want = 0.5 * want + 0.0;
                    }
                }
                assert_eq!(p, s, "round {round}, thread {t}");
                assert!((p[0] - want).abs() <= want.abs() * 1e-5 + 1e-2, "round {round}, thread {t}: {} and not {want}", p[0]);
            }
        }
        // A null view: zeros throughout, and the GPU goes on.
        // SAFETY: the GPU is idle; the heap's third entry, put back below.
        let entry = unsafe { (views.memory[3] as *mut Entry).add(2).replace(Entry { gpu: pages::null_gpu(false), ..Entry::default() }) };
        assert_eq!(views.run(made[0].1, 0, 0), views.run(made[1].1, 0, 0), "a null view");
        // SAFETY: as above.
        unsafe { (views.memory[3] as *mut Entry).add(2).write(entry) };
        let arguments = views.arguments(1, 2, 0, 0);
        let mut took = [Vec::new(), Vec::new()];
        for k in 0..24 {
            let which = (k + k / 2) % 2;
            let mut s = crate::metal::Stream::default();
            s.dispatch(made[which].1, views.threads, (views.heap.handle, 0), &arguments, [4096, 16, 1]);
            let start = std::time::Instant::now();
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(20)) >= serial);
            took[which].push(start.elapsed().as_secs_f64() * 1e3);
        }
        assert_eq!(m.errors(), 0);
        let [plain, shared] = took.map(|mut v| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        });
        println!("{name}: 65,536 groups of 32 threads: read in the loop {plain:.2} ms, shared {shared:.2} ms");
        for (_, p) in made {
            m.release(p);
        }
    }

    /// A view the program reads in a branch alone, which no run takes: its
    /// slot is as the title left it, here a texture's, with a least level
    /// above 0, which as a buffer's words are some bytes at address 0. The
    /// reads stay in the branch (`bitcode::loop_constants`' own tests see to
    /// where); here the rest is shared, gives the same, and the GPU goes on.
    /// (An M1 Max gives zeros for a read through such a slot, at any address
    /// tried up to 256 MiB, and no error, 17 Dec 2026; that is not promised.)
    #[test]
    fn a_stale_texture_behind_a_branch_is_not_read_for_the_group() {
        use victory_shader::emit::root::{Visibility, with_root_signature};
        use victory_shader::emit::{Options, test_programs};
        let name = "a_stale_texture_behind_a_branch_is_not_read_for_the_group";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        let args = crate::metal::TextureArgs { kind: 2, format: 70, width: 64, height: 64, depth: 1, layers: 1, levels: 7, samples: 1, usage: 1, storage: 2, ..Default::default() };
        let texture = m.texture(args).expect("a texture");
        // SAFETY: the GPU is idle; the heap's fourth entry, after the raw view's.
        unsafe { (views.memory[3] as *mut Entry).add(3).write(Entry { gpu: 0, view: texture.resource_id, metadata: u64::from(2.5f32.to_bits()) }) };
        for k in 0..16u64 {
            // SAFETY: inside `data`.
            unsafe { ((views.memory[0] + 4 * k) as *mut u32).write(if k == 15 { 8 } else { (k as f32 * 1.25).to_bits() }) };
        }
        let made = [false, true].map(|loop_constants| {
            let host = test_programs::loop_constants_and_a_stale_view(Options { loop_constants, store_guard: true, ..Options::default() }).expect("translated");
            let layout = crate::pipeline::layout::layout(&[(&host, Visibility::All)], true, true);
            assert!(layout == views.layout);
            let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
            (host.dxil, m.compute_pipeline(&container).expect("pipeline").handle)
        });
        assert!(made[0].0 != made[1].0, "nothing was shared");
        let errors = m.errors();
        let [plain, shared] = [0, 1].map(|k: usize| views.run(made[k].1, 0, 0));
        assert_eq!(plain, shared);
        assert!(plain[0][0] != 0.0 && plain[0] != [-1.0; 4]);
        assert_eq!(m.errors(), errors);
        for (_, p) in made {
            m.release(p);
        }
        m.release(texture.handle);
    }

    /// `VICTORY_METAL_AB=rcp` and `=loops` over its windows: a program with a
    /// second pipeline of another container runs as the first in one half and
    /// as the second in the other, in turn; released, it leaves the others'.
    #[test]
    #[ignore = "22 seconds; needs VICTORY_METAL_AB=loops or rcp, VICTORY_METAL_GPU_TIMES=1"]
    fn the_halves_of_a_run_of_two_translations_take_turns() {
        use victory_shader::emit::root::{Visibility, with_root_signature};
        use victory_shader::emit::{Options, test_programs};
        let which = match std::env::var("VICTORY_METAL_AB").as_deref() {
            Ok("rcp") => crate::mac_switches::Second::Rcp,
            Ok("loops") => crate::mac_switches::Second::Loops,
            _ => panic!("VICTORY_METAL_AB"),
        };
        let m = crate::metal::metal().expect("the bridge");
        let views = PastViews::new(m);
        let host = test_programs::reciprocals(0, Options { store_guard: true, ..Options::default() }).expect("translated");
        let second = with_root_signature(&host.dxil, &views.layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
        // (Many others in the table, one of them gone.)
        let others: Vec<Handle> = (0..40).map(|_| past_views_program(m, true).2.handle).collect();
        others.iter().for_each(|&p| m.second_pipeline(&second, p, which, 0xB).expect("a second pipeline"));
        let (.., first, _) = past_views_program(m, true);
        m.time_chain(first.handle, 1);
        m.second_pipeline(&second, first.handle, which, 0xA).expect("a second pipeline");
        m.release(others[7]);
        let alone = past_views_program(m, true).2.handle;
        let mut pulled = crate::metal::pull_merge_tests::Pulled::new(m);
        let (mut halves, mut steps) = (Vec::new(), 0u32);
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(22) {
            pulled.step();
            let got = views.run(first.handle, 0, 0);
            let half = match got[2] {
                [102.0, 102.0, 102.0, 102.0] => 'A',
                [102.0, r, _, 102.0] if (r - 1.0 / 102.0).abs() < 1e-6 => 'B',
                other => panic!("step {steps}: {other:?}"),
            };
            assert_eq!(views.run(alone, 0, 0)[2], [102.0; 4], "a program with no second one");
            if steps % 50 == 0 {
                views.run(others[20], 0, 0);
            }
            if halves.last().is_none_or(|&(h, _)| h != half) {
                halves.push((half, start.elapsed().as_millis()));
            }
            steps += 1;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        println!("{steps} steps; halves from (ms): {halves:?}");
        assert!(halves.len() >= 3 && halves[0].0 == 'A', "both changes came");
    }

    /// `VICTORY_RCP_FAST=1` (`Options::rcp_fast`): the reciprocals of a
    /// translated program, as Metal compiles it, beside the exact ones and
    /// beside the console's bound (one unit in the last place of the exact
    /// result): infinities for zeros with their sign, zeros for infinities
    /// with theirs, NaN for NaN; and what a chain of them costs.
    #[test]
    fn fast_reciprocals_keep_zeros_infinities_and_signs() {
        use victory_shader::emit::root::{Visibility, with_root_signature};
        use victory_shader::emit::{Options, test_programs};
        let name = "fast_reciprocals_keep_zeros_infinities_and_signs";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        let make = |fast: bool, chain: usize| {
            let host = test_programs::reciprocals(chain, Options { rcp_fast: fast, store_guard: true, ..Options::default() }).expect("translated");
            let layout = crate::pipeline::layout::layout(&[(&host, Visibility::All)], true, true);
            assert!(layout == views.layout);
            let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
            (host.dxil, m.compute_pipeline(&container).expect("pipeline").handle)
        };
        let ((exact_dxil, exact), (fast_dxil, fast)) = (make(false, 1), make(true, 1));
        assert!(exact_dxil != fast_dxil);
        let ulps = |a: f32, b: f32| (a.to_bits() as i32).abs_diff(b.to_bits() as i32);
        let (mut worst, mut count) = ([0u32; 2], 0u32);
        let mut random = 0x9E37_79B9u32;
        for round in 0..256 {
            let xs: [f32; 16] = std::array::from_fn(|k| match (round, k) {
                (0, 0..16) => [
                    0.0, -0.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 1.0, -1.0, 2.0, 3.0, -3.0, 1.0e-30, -1.0e30, f32::MIN_POSITIVE, -f32::MIN_POSITIVE, 8.0e37, 0.1,
                ][k],
                _ => {
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    // Any sign and bits, the exponents whose reciprocal is no denormal.
                    f32::from_bits(random & 0x807F_FFFF | (2 + (random >> 23) % 250) << 23)
                }
            });
            // SAFETY: the GPU is idle; the raw view's 16 dwords.
            unsafe { std::ptr::copy_nonoverlapping(xs.as_ptr(), views.memory[0] as *mut f32, 16) };
            for (which, pipeline) in [exact, fast].into_iter().enumerate() {
                let got = views.run(pipeline, 0, 0);
                for (x, [read, rcp, iflag, _]) in xs.iter().zip(&got) {
                    let want = 1.0 / x;
                    for r in [rcp, iflag] {
                        if x.is_nan() {
                            assert!(read.is_nan() && r.is_nan(), "{x}: {r}");
                        } else if *x == 0.0 || x.is_infinite() {
                            assert_eq!(r.to_bits(), want.to_bits(), "1 / {x:?} is {r:?}");
                        } else {
                            assert_eq!(r.is_sign_negative(), x.is_sign_negative(), "1 / {x:?} is {r:?}");
                            worst[which] = worst[which].max(ulps(*r, want));
                            count += 1;
                        }
                    }
                }
            }
        }
        // Denormal operands, and operands whose reciprocal is one: what the
        // exact division gives on this GPU, the fast one gives.
        let edges: [f32; 16] = [
            1.0e-40, -1.0e-40, 1.0e-45, -1.0e-45, 1.1e-38, -1.1e-38, 2.0e-39, -2.0e-39, 1.0e38, -1.0e38, 2.0e38, -2.0e38, f32::MAX, f32::MIN, 8.6e37, 1.7e38,
        ];
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(edges.as_ptr(), views.memory[0] as *mut f32, 16) };
        let [of_exact, of_fast] = [exact, fast].map(|p| views.run(p, 0, 0));
        for ((x, e), f) in edges.iter().zip(&of_exact).zip(&of_fast) {
            println!("{name}: 1 / {x:e}: exact {:e}, fast {:e}", e[1], f[1]);
            assert_eq!((e[1].to_bits(), e[2].to_bits()), (f[1].to_bits(), f[2].to_bits()), "1 / {x:e}");
        }
        println!("{name}: of {count}, the farthest from 1 / x in units of the last place: exact {}, fast {}", worst[0], worst[1]);
        assert!(worst[0] <= 1 && worst[1] <= 2, "{worst:?}");
        for p in [exact, fast] {
            m.release(p);
        }
        // What they cost: 512 in a row a thread.
        let chains = [make(false, 512).1, make(true, 512).1];
        let arguments = views.arguments(1, 2, 0, 0);
        let mut took = [Vec::new(), Vec::new()];
        for k in 0..24 {
            let which = (k + k / 2) % 2;
            let mut s = crate::metal::Stream::default();
            s.dispatch(chains[which], views.threads, (views.heap.handle, 0), &arguments, [4096, 16, 1]);
            let start = std::time::Instant::now();
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(20)) >= serial);
            took[which].push(start.elapsed().as_secs_f64() * 1e3);
        }
        assert_eq!(m.errors(), 0);
        let [exact, fast] = took.map(|mut v| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        });
        println!("{name}: 65,536 groups of 32 threads, 512 reciprocals and sums each: exact {exact:.2} ms, fast {fast:.2} ms");
        for p in chains {
            m.release(p);
        }
    }

    /// `VICTORY_METAL_AB=bounds` over its windows (`pull_say`'s, five seconds
    /// each, which want a pulled draw now and then): a listed program's
    /// dispatch runs with bounds checks or without, the halves in turn, and
    /// the bridge says both halves' times ("ab bounds").
    #[test]
    #[ignore = "22 seconds; needs VICTORY_METAL_AB=bounds VICTORY_METAL_GPU_TIMES=1"]
    fn the_halves_of_a_bounds_run_take_turns() {
        let m = crate::metal::metal().expect("the bridge");
        let views = PastViews::new(m);
        let (.., swapped, container) = past_views_program(m, true);
        m.time_chain(swapped.handle, 0);
        m.without_bounds(&container, swapped.handle, 1, 0xA).expect("a pipeline without bounds checks");
        let mut pulled = crate::metal::pull_merge_tests::Pulled::new(m);
        let (mut halves, mut steps) = (Vec::new(), 0u32);
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(22) {
            pulled.step();
            let got = views.run(swapped.handle, 64, 0);
            let half = if got == PastViews::want(None) {
                'A'
            } else {
                assert_eq!(got, PastViews::want(Some(116.0)), "step {steps}: neither half's");
                'B'
            };
            if halves.last().is_none_or(|&(h, _)| h != half) {
                halves.push((half, start.elapsed().as_millis()));
            }
            steps += 1;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        println!("{steps} steps; halves from (ms): {halves:?}");
        assert!(halves.len() >= 3 && halves[0].0 == 'A', "both changes came");
        m.release(swapped.handle);
    }

    /// mac (`VICTORY_HEAP_SYNC_CACHE=1`): a heap sync writes a slot from what
    /// its view record was made before (told apart here by a mark put on
    /// what is kept), with the slot's key, wrap, address words and stride as
    /// a slot made from the view has them; and once the wrap is released
    /// nothing kept of it is written again: the slots are made anew from the
    /// wrap that came.
    #[test]
    fn a_slot_is_written_from_what_its_view_record_was_made_until_its_wrap_is_released() {
        let name = "a_slot_is_written_from_what_its_view_record_was_made_until_its_wrap_is_released";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        // (Its records kept are looked for: not while a test of `made` releases wraps by the hundred.)
        let _alone = made::RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        made::TEST_ON.store(true, Ordering::Relaxed);
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, records) = (alloc(), alloc());
        crate::metal::memory::wrap(data as usize, 1 << 16);
        let heap = MetalHeap::new(false, 8).expect("a view heap");
        assert!(heap.keeps_made(), "a view heap with its tables");
        // A constant buffer view of 256 bytes, named whole in its record (no table entry).
        let view = View::Constant(data + 0x100, 256);
        let [i, generation] = super::super::inline::words(&view, false).expect("a constant buffer view named whole");
        let key = u64::from(generation) << 32 | u64::from(i);
        // SAFETY: inside `records`, 16 bytes a record.
        let record = |slot: u64| unsafe { ((records + slot * 16) as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        let sync = || heap.sync_ranges(&[(0, 8)], records, 16);
        // SAFETY: inside the heap's entries and tables, a slot of the eight.
        let entry_at = |slot: usize| unsafe { heap.entries.add(slot).read() };
        let words_at = |slot: usize| unsafe { heap.memory.as_ref().expect("tables").1.at.cast::<[u32; 4]>().add(slot).read() };
        let stride_at = |slot: usize| unsafe { heap.strides.as_ref().expect("strides").at.cast::<u32>().add(slot).read() };
        let gpu_now = || crate::metal::memory::translate(data + 0x100, 1).expect("wrapped").gpu;

        // Slot 0 is made from the view, and what it was made is kept.
        record(0);
        sync();
        let first = entry_at(0);
        assert_eq!((first.gpu, first.metadata), (gpu_now(), 256));
        let mut stale = 0;
        let kept = made::get(key, &mut stale).expect("kept by its view record");
        assert_eq!((kept.entry, kept.words, kept.stride), (first, words_at(0), stride_at(0)));
        assert_eq!(kept.wrap_id, heap.slot_wraps[0].load(Ordering::Relaxed));
        assert_ne!(kept.wrap_id, 0);

        // Slot 1 names the same record: written from what is kept, which carries a mark here.
        let marked = Entry { metadata: 128, ..kept.entry };
        made::put(made::Made { entry: marked, ..kept });
        record(1);
        sync();
        assert_eq!(entry_at(1), marked, "not written from what was kept");
        assert_eq!(entry_at(0), first, "an unchanged slot is left alone");
        assert_eq!((words_at(1), stride_at(1)), (words_at(0), stride_at(0)));
        assert_eq!(heap.keys[1].load(Ordering::Acquire), key);
        assert_eq!(heap.slot_wraps[1].load(Ordering::Relaxed), kept.wrap_id);
        assert_eq!(heap.slot_nulls[1].load(Ordering::Relaxed), heap.slot_nulls[0].load(Ordering::Relaxed));

        // The scan saw the cached record. Before the stripe lock the title
        // replaces it with a different view, then on another pass clears
        // only its tag. Neither writer may replay the scan's old hit.
        let at = records + 3 * 16;
        record(3);
        assert!(heap.needs_mirror(3, at));
        let [j, g] = super::super::inline::words(&View::Constant(data + 0x100, 512), false).unwrap();
        // SAFETY: slot 3 of the allocation above.
        unsafe { (at as *mut [u32; 3]).write([VIEW_TAG, j, g]) };
        heap.sync_changed(&[(3, at)], None);
        assert_eq!(entry_at(3).metadata, 512);
        record(3);
        record(4);
        assert!(heap.needs_mirror(3, at));
        // SAFETY: the tag of slot 3, leaving the cached record's other words intact.
        unsafe { (at as *mut u32).write(0) };
        heap.sync_changed(&[(3, at), (4, at + 16)], None);
        assert_eq!(heap.keys[3].load(Ordering::Acquire), 0);
        assert_eq!(heap.slot_wraps[3].load(Ordering::Relaxed), 0);
        assert_eq!(entry_at(4), marked);

        // The wrap is released: its slots are null, and the marked entry is never written again.
        crate::metal::memory::unwrap(data as usize, 0);
        assert_eq!(heap.keys[1].load(Ordering::Acquire), FORGOTTEN_KEY, "the slot still names the wrap released");
        assert_ne!(entry_at(1), marked);
        crate::metal::memory::wrap(data as usize, 1 << 16);
        record(2);
        sync();
        let again = entry_at(2);
        assert_eq!((again.gpu, again.metadata), (gpu_now(), 256), "written from what was kept of a wrap released");
        assert_eq!((entry_at(0), entry_at(1)), (again, again), "the slots of the wrap released are made anew");
        let kept = made::get(key, &mut stale).expect("kept anew");
        assert_eq!(kept.entry, again);
        assert_eq!(kept.wrap_id, heap.slot_wraps[2].load(Ordering::Relaxed));

        // A record whose resource is released is taken out by its table entry and generation.
        let (index, spent) = (0x7fff_fff0u32, 5u32);
        let of_resource = u64::from(spent) << 32 | u64::from(index);
        made::put(made::Made { key: of_resource, ..kept });
        forget_made(index, spent + 1);
        assert!(made::get(of_resource, &mut stale).is_some(), "another generation's record");
        forget_made(index, spent);
        assert_eq!(made::get(of_resource, &mut stale), None);
        assert!(made::get(key, &mut stale).is_some());

        drop(heap);
        crate::metal::memory::unwrap(data as usize, 0);
        for at in [data, records] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// mac (`VICTORY_MIRROR_VIEW_NOLOCK=1`): a mapped view that takes no
    /// wrap's place enters while `BUILDING` is held shared (as a heap sync
    /// holds it for a batch), and a slot that had found no wrap there is
    /// woken and made from it; a view that overlaps one mapped before still
    /// waits for the shared holder, and so does every view without the
    /// switch.
    #[test]
    fn a_mapped_view_enters_past_a_shared_holder_and_wakes_the_slot_that_missed_it() {
        use crate::metal::memory::{BUILDING, VIEW_NOLOCK_TEST, translate, unwrap_deferred, wrap_slice};
        use std::sync::atomic::AtomicBool;
        let name = "a_mapped_view_enters_past_a_shared_holder_and_wakes_the_slot_that_missed_it";
        let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        // SAFETY: fresh allocations of ours; the view's addresses are reserved only (nothing reads them here).
        let alloc = |kind| unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, kind, PAGE_READWRITE) } as u64;
        let (backing, records, view) = (alloc(MEM_RESERVE | MEM_COMMIT), alloc(MEM_RESERVE | MEM_COMMIT), alloc(MEM_RESERVE));
        assert!(backing != 0 && records != 0 && view != 0);
        // The physical pages' buffer, and a view heap whose slot 0 names a constant buffer view inside the view to come.
        let section = m.wrap(backing as *const u8, 1 << 16).expect("a buffer over the pages");
        let heap = MetalHeap::new(false, 8).expect("a view heap");
        let [i, generation] = super::super::inline::words(&View::Constant(view + 0x100, 256), false).expect("named whole");
        let key = u64::from(generation) << 32 | u64::from(i);
        // SAFETY: inside `records` and the heap's entries.
        unsafe { (records as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        let entry_at = |slot: usize| unsafe { heap.entries.add(slot).read() };
        heap.sync_ranges(&[(0, 8)], records, 16);
        assert!(translate(view + 0x100, 1).is_none());
        assert_eq!((entry_at(0).gpu, entry_at(0).metadata), (pages::null_gpu(false), 0), "no wrap holds it yet");
        assert_eq!(heap.keys[0].load(Ordering::Acquire), key);
        // Whether a view entered within `wait` while this thread held BUILDING shared; it has entered on return.
        let enters_while_held = |base_offset: usize, len: usize, wait: std::time::Duration| -> bool {
            let entered = AtomicBool::new(false);
            let held = BUILDING.read().unwrap_or_else(|e| e.into_inner());
            std::thread::scope(|s| {
                s.spawn(|| {
                    wrap_slice(view as usize, len, section.handle, base_offset, section.gpu + base_offset as u64);
                    entered.store(true, Ordering::Release);
                });
                let began = std::time::Instant::now();
                while !entered.load(Ordering::Acquire) && began.elapsed() < wait {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let while_held = entered.load(Ordering::Acquire);
                drop(held);
                while_held
            })
        };
        let (long, short) = (std::time::Duration::from_secs(5), std::time::Duration::from_millis(60));

        VIEW_NOLOCK_TEST.store(true, Ordering::Relaxed);
        assert!(enters_while_held(0, 1 << 16, long), "a view that takes no wrap's place waited for the shared holder");
        assert_eq!(translate(view + 0x100, 1).expect("the view is in").gpu, section.gpu + 0x100);
        assert_eq!(heap.keys[0].load(Ordering::Acquire), FORGOTTEN_KEY, "the slot that missed the view was not woken");
        heap.sync_forgotten(records, 16);
        assert_eq!((entry_at(0).gpu, entry_at(0).metadata), (section.gpu + 0x100, 256), "made from the view that entered");

        // The same addresses mapped anew, elsewhere in the pages: the view there is taken out first, under BUILDING alone.
        assert!(!enters_while_held(0x1000, 0x8000, short), "a view over one mapped before entered past the shared holder");
        assert_eq!(translate(view + 0x100, 1).expect("the new view is in").gpu, section.gpu + 0x1100);
        heap.sync_forgotten(records, 16);
        assert_eq!(entry_at(0).gpu, section.gpu + 0x1100, "the slot of the view taken out is made from the new one");

        // Without the switch every view waits for the shared holder, as before.
        VIEW_NOLOCK_TEST.store(false, Ordering::Relaxed);
        let _ = unwrap_deferred(view as usize, 0x8000);
        assert!(translate(view + 0x100, 1).is_none());
        assert!(!enters_while_held(0, 1 << 16, short), "without the switch a view entered past the shared holder");
        assert_eq!(translate(view + 0x100, 1).expect("the view is in").gpu, section.gpu + 0x100);

        let _ = unwrap_deferred(view as usize, 1 << 16);
        drop(heap);
        m.release(section.handle);
        for at in [backing, records, view] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// mac (`VICTORY_MIRROR_VIEW_NOLOCK=1`): a view may enter at any step of
    /// a slot that found no wrap for its memory, since nothing keeps the
    /// two apart any more; whichever step it is, the slot is made from the
    /// view by the next sync of the forgotten slots. (The step between the
    /// look at the wraps' count and the slot's key lost the slot when the
    /// key was stored after the look: characters drew without faces, run
    /// bd_w of 14 Dec 2026.)
    #[test]
    fn a_view_entering_at_any_step_of_a_slot_that_missed_it_has_the_slot_made_again() {
        use crate::metal::memory::{VIEW_NOLOCK_TEST, translate, unwrap_deferred, wrap_slice};
        let name = "a_view_entering_at_any_step_of_a_slot_that_missed_it_has_the_slot_made_again";
        let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        // SAFETY: fresh allocations of ours; the view's addresses are reserved only.
        let alloc = |kind| unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, kind, PAGE_READWRITE) } as u64;
        let (backing, records, view) = (alloc(MEM_RESERVE | MEM_COMMIT), alloc(MEM_RESERVE | MEM_COMMIT), alloc(MEM_RESERVE));
        assert!(backing != 0 && records != 0 && view != 0);
        let section = m.wrap(backing as *const u8, 1 << 16).expect("a buffer over the pages");
        let (handle, gpu) = (section.handle, section.gpu);
        let [i, generation] = super::super::inline::words(&View::Constant(view + 0x100, 256), false).expect("named whole");
        // SAFETY: inside `records`.
        unsafe { (records as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        VIEW_NOLOCK_TEST.store(true, Ordering::Relaxed);
        let mut lost = Vec::new();
        for step in 0..4u8 {
            let heap = MetalHeap::new(false, 8).expect("a view heap");
            assert!(translate(view + 0x100, 1).is_none(), "step {step}: the view is out");
            let entered = std::rc::Rc::new(std::cell::Cell::new(false));
            let seen = entered.clone();
            MISSED_STOP.with(|s| {
                *s.borrow_mut() = Some(Box::new(move |at| {
                    if at == step && !seen.replace(true) {
                        wrap_slice(view as usize, 1 << 16, handle, 0, gpu);
                    }
                }))
            });
            heap.sync_ranges(&[(0, 8)], records, 16);
            MISSED_STOP.with(|s| *s.borrow_mut() = None);
            assert!(entered.get(), "step {step}: the slot never reached it");
            assert!(translate(view + 0x100, 1).is_some(), "step {step}: the view is in");
            heap.sync_forgotten(records, 16);
            // SAFETY: inside the heap's entries.
            let made = unsafe { heap.entries.read() };
            if (made.gpu, made.metadata) != (gpu + 0x100, 256) {
                lost.push((step, made.gpu == pages::null_gpu(false), heap.keys[0].load(Ordering::Acquire) == FORGOTTEN_KEY));
            }
            drop(heap);
            let _ = unwrap_deferred(view as usize, 1 << 16);
        }
        VIEW_NOLOCK_TEST.store(false, Ordering::Relaxed);
        m.release(handle);
        for at in [backing, records, view] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert!(lost.is_empty(), "the slot stayed as it was made without the view at steps (step, null, still marked): {lost:?}");
    }

    /// mac (`VICTORY_BUILDING_SHORT=1`): a heap sync that lets `BUILDING` go
    /// between pieces of a batch makes every slot of the batch as one that
    /// holds it throughout does.
    #[test]
    fn with_building_short_a_batch_is_made_in_pieces_and_its_slots_are_the_same() {
        let name = "with_building_short_a_batch_is_made_in_pieces_and_its_slots_are_the_same";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        const SLOTS: u32 = 700;
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, records) = (alloc(), alloc());
        crate::metal::memory::wrap(data as usize, 1 << 16);
        // Constant buffer views, one a slot, each 64 bytes further in.
        for slot in 0..u64::from(SLOTS) {
            let [i, generation] = super::super::inline::words(&View::Constant(data + slot * 64, 64), false).expect("named whole");
            // SAFETY: inside `records`, 16 bytes a record.
            unsafe { ((records + slot * 16) as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        }
        // What a heap's slots are once the batch is made, and how many times the lock was let go in it.
        let made = |short: bool| {
            let heap = MetalHeap::new(false, 1024).expect("a view heap");
            BUILDING_SHORT_TEST.store(short, Ordering::Relaxed);
            let before = crate::mirror_cover::let_go_count();
            heap.sync_ranges(&[(0, SLOTS)], records, 16);
            let let_go = crate::mirror_cover::let_go_count() - before;
            BUILDING_SHORT_TEST.store(false, Ordering::Relaxed);
            // SAFETY: inside the heap's entries.
            let slots: Vec<(Entry, u64, u64)> = (0..SLOTS as usize)
                .map(|s| (unsafe { heap.entries.add(s).read() }, heap.keys[s].load(Ordering::Acquire), heap.slot_wraps[s].load(Ordering::Relaxed)))
                .collect();
            (slots, let_go)
        };
        let (whole, let_go_whole) = made(false);
        let (pieces, let_go_pieces) = made(true);
        assert_eq!(let_go_whole, 0, "one hold without the switch");
        assert_eq!(let_go_pieces, 2, "700 slots of three stripes: three pieces");
        assert_eq!(pieces, whole);
        let base = crate::metal::memory::translate(data, 1).expect("wrapped").gpu;
        assert_eq!((whole[3].0.gpu, whole[3].0.metadata), (base + 3 * 64, 64));
        assert_eq!((whole[699].0.gpu, whole[699].0.metadata), (base + 699 * 64, 64), "the last piece's last slot");
        assert!(whole.iter().all(|s| s.1 != 0 && s.2 != 0), "every slot has its key and its wrap");
        crate::metal::memory::unwrap(data as usize, 0);
        for at in [data, records] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_placed_buffer_view_is_the_range_of_its_memory() {
        if crate::metal::metal().is_none() {
            println!("SKIPPED a_placed_buffer_view_is_the_range_of_its_memory: no Metal bridge");
            return;
        }
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        // A buffer of 64 KiB; a raw SRV of 0x20 elements from element 0x10.
        let mut resource = [0u32; 14];
        resource[0] = 1;
        resource[4] = 1 << 16;
        let mut desc = [0u32; 16];
        desc[0] = 39;
        desc[1] = 1;
        desc[4] = 0x10;
        desc[6] = 0x20;
        desc[8] = 1;
        desc[10] = at as u32;
        desc[11] = (at >> 32) as u32;
        let e = entry(&View::Placed(false, resource, desc), false, &mut SlotMeta::default());
        let base = crate::metal::memory::translate(at, 1).expect("wrapped").gpu;
        assert_eq!((e.gpu, e.metadata), (base + 0x40, 0x80));
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[cfg(victory_dxc_metal)]
    const BOUNDS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-bounds.dxil"));

    /// D3D12 reads 0 past a view's end and drops writes there, and titles
    /// count on it; through Metal, where the entry's length is all that
    /// bounds a raw view, such accesses must not fault the GPU either:
    /// bounds-test.hlsl, reading and writing 16 MiB past 256-byte views.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn accesses_past_a_views_end_read_zero_and_do_not_fault() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "accesses_past_a_views_end_read_zero_and_do_not_fault";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(BOUNDS, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("VICTORY_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, out, heap) = (alloc(), alloc(), alloc());
        for at in [data, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            // As title buffers (see the typed test).
            pages::name_buffer(at, 1 << 16);
        }
        // SAFETY: inside `data`.
        unsafe { std::slice::from_raw_parts_mut(data as *mut u32, 1 << 14) }.fill(0x1234_5678);
        // An R32_UINT typed SRV of 64 elements.
        let mut typed = [0u32; 10];
        (typed[0], typed[1], typed[6]) = (42, 1, 64);
        let entries = [
            Entry::default(),
            buffer(data, 256, &mut SlotMeta::default()),
            buffer_view(data, 256, Some(&typed), false, &mut SlotMeta::default()),
            buffer(out, 256, &mut SlotMeta::default()),
        ];
        assert!(entries[2].view != 0, "a texture buffer: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let past = 16u32 << 20;
        let arguments: Vec<u8> = [1u32, 2, 3, past].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        let errors = m.errors();
        // SAFETY: the output's first words; the GPU is done.
        let got = unsafe { std::slice::from_raw_parts(out as *const u32, 32) }.to_vec();
        for at in [data, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [data, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert_eq!(errors, 0, "an access past a view's end faulted the GPU");
        assert!(got.iter().all(|&w| w == 0), "reads past the end give 0: {got:x?}");
    }

    #[test]
    fn null_views_name_a_texture_of_their_type_and_kind() {
        if crate::metal::metal().is_none() {
            println!("SKIPPED null_views_name_a_texture_of_their_type_and_kind: no Metal bridge");
            return;
        }
        // A null 2D R32_UINT SRV, a 3D RGBA16F one, a cube, a 2D array UAV.
        let srv = |dxgi: u32, dimension: u32| {
            let mut d = [0u32; 10];
            (d[0], d[1]) = (dxgi, dimension);
            d
        };
        let views = [srv(42, 4), srv(10, 8), srv(28, 9), srv(28, 5)];
        assert_eq!(null_view(Some(&srv(42, 2)), false).view, null_view(Some(&srv(42, 4)), false).view, "a null 1D view is a 2D one");
        let ids: Vec<u64> = views.iter().map(|d| null_view(Some(d), false).view).collect();
        assert!(ids.iter().all(|&id| id != 0), "every null view names a texture: {ids:x?}");
        let mut distinct = ids.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), ids.len(), "one per type and kind");
        assert_eq!(null_view(Some(&srv(42, 4)), true).view, ids[0], "made once");
        // A null typed buffer view: no range, a texture buffer.
        let b = null_view(Some(&srv(42, 1)), false);
        // (`null_gpu`: 0, or memory of ours with `VICTORY_METAL_NULL_GUARD=1`.)
        assert_eq!((b.gpu, b.metadata), (crate::metal::pages::null_gpu(false), 0));
        assert_ne!(b.view, 0);
    }

    #[cfg(victory_dxc_metal)]
    const OOB_WRITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-oob-write.dxil"));

    /// D3D12 drops writes past a view's end; through Metal they must not
    /// fault or hang the GPU either: oob-write-test.hlsl stores 64K
    /// elements past a typed buffer view of 64 and a null 3D texture.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn writes_past_a_views_end_do_not_fault() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "writes_past_a_views_end_do_not_fault";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(OOB_WRITE, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("VICTORY_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, out, heap) = (alloc(), alloc(), alloc());
        for at in [data, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            pages::name_buffer(at, 1 << 16);
        }
        // An R32_UINT typed UAV of 64 elements; a null 3D UAV.
        let mut typed = [0u32; 10];
        (typed[0], typed[1], typed[4]) = (42, 1, 64);
        let mut volume = [0u32; 10];
        (volume[0], volume[1]) = (2, 8);
        let entries = [
            Entry::default(),
            buffer_view(data, 256, Some(&typed), true, &mut SlotMeta::default()),
            null_view(Some(&volume), true),
            buffer(out, 256, &mut SlotMeta::default()),
        ];
        assert!(entries[1].view != 0 && entries[2].view != 0, "views made: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let arguments: Vec<u8> = [1u32, 2, 3, 1 << 16].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        let finished = m.wait(serial, std::time::Duration::from_secs(10)) >= serial;
        let errors = m.errors();
        // SAFETY: the output's first words, once the GPU is done.
        let done = unsafe { std::slice::from_raw_parts(out as *const u32, 16) }.to_vec();
        for at in [data, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [data, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert!(finished, "the GPU did not finish");
        assert_eq!(errors, 0, "writes past a view's end faulted the GPU");
        assert!(done.iter().all(|&w| w == 1), "the shader ran to its end: {done:?}");
    }

    #[cfg(victory_dxc_metal)]
    const KIND: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-kind.dxil"));

    /// The title's shaders read integer-format typed views as floats (a
    /// typed multiply over R16G16B16A16_UINT views hung the GPU in the
    /// world): kind-test.hlsl must run to its end through Metal.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn typed_views_read_in_another_kind_do_not_hang() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "typed_views_read_in_another_kind_do_not_hang";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(KIND, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("VICTORY_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (a, b, out, heap) = (alloc(), alloc(), alloc(), alloc());
        for at in [a, b, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            pages::name_buffer(at, 1 << 16);
        }
        // R16G16B16A16_UINT UAVs of 64 elements.
        let mut d = [0u32; 10];
        (d[0], d[1], d[4]) = (12, 1, 64);
        let entries = [
            Entry::default(),
            buffer_view(a, 512, Some(&d), true, &mut SlotMeta::default()),
            buffer_view(b, 512, Some(&d), true, &mut SlotMeta::default()),
            buffer(out, 256, &mut SlotMeta::default()),
        ];
        assert!(entries[1].view != 0 && entries[2].view != 0, "views made: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let arguments: Vec<u8> = [1u32, 2, 3, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        let finished = m.wait(serial, std::time::Duration::from_secs(10)) >= serial;
        let errors = m.errors();
        // SAFETY: the output's first words, once the GPU is done.
        let done = unsafe { std::slice::from_raw_parts(out as *const u32, 16) }.to_vec();
        for at in [a, b, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [a, b, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert!(finished, "the GPU did not finish");
        assert_eq!(errors, 0, "a typed view read in another kind faulted the GPU");
        assert!(done.iter().all(|&w| w == 1), "the shader ran to its end: {done:?}");
    }

    /// mac (`crate::put_off`, P1a): while a writer holds `BUILDING`, a
    /// recording thread's changed slots are put off, not made and not waited
    /// for; the heap sync makes them; with the lock free they are made at once.
    #[test]
    fn slots_are_put_off_while_building_is_busy_and_made_by_the_heap_sync() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED slots_are_put_off_while_building_is_busy_and_made_by_the_heap_sync: no Metal bridge");
            return;
        };
        let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // Two cleared records (no view tag) over slots that hold made views (keys 77, 78): both need mirroring.
        let records = [[0u32; 3]; 2];
        let at = |n: usize| records[n].as_ptr() as u64;
        h.keys[3].store(77, Ordering::Release);
        h.keys[5].store(78, Ordering::Release);
        assert!(h.needs_mirror(3, at(0)) && h.needs_mirror(5, at(1)));
        {
            let _writer = crate::metal::memory::BUILDING.write().unwrap_or_else(|e| e.into_inner());
            let mut slots = [(5, at(1)), (3, at(0)), (5, at(1))];
            let uses = h.sync_indices_with(&mut slots, true).expect("put off while a writer holds BUILDING");
            assert_eq!(uses.len(), 2, "one use per distinct slot");
            assert!(uses.iter().all(|u| u.depth.is_none() && u.texback.is_none() && u.picture.is_none()), "cleared slots need nothing");
            assert_eq!(h.keys[3].load(Ordering::Acquire), 77, "not made while put off");
            assert_eq!(*h.put_off.lock().unwrap(), [(3, at(0)), (5, at(1))]);
        }
        h.sync_put_off();
        assert_eq!((h.keys[3].load(Ordering::Acquire), h.keys[5].load(Ordering::Acquire)), (0, 0), "made by the heap sync");
        assert!(h.put_off.lock().unwrap().is_empty());
        assert!(!h.needs_mirror(3, at(0)));
        // With the lock free: made at once, nothing put off.
        // (Another test may make or release a wrap just then: looked again.)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            h.keys[3].store(79, Ordering::Release);
            if h.sync_indices_with(&mut [(3, at(0))], true).is_none() {
                break;
            }
            assert!(std::time::Instant::now() < until, "put off with the lock free");
            h.sync_put_off();
        }
        assert_eq!(h.keys[3].load(Ordering::Acquire), 0);
        assert!(h.put_off.lock().unwrap().is_empty());
    }

    /// mac (`crate::put_off`): a heap sync that finds another thread making
    /// the slots put off waits for it to finish before it goes on (to its
    /// submission), and makes what is left after.
    #[test]
    fn a_heap_sync_waits_for_another_threads_making_of_slots_put_off() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED a_heap_sync_waits_for_another_threads_making_of_slots_put_off: no Metal bridge");
            return;
        };
        let record = [0u32; 3];
        let at = record.as_ptr() as u64;
        h.keys[2].store(77, Ordering::Release);
        h.put_off.lock().unwrap().push((2, at));
        let (held, waited) = (std::sync::Barrier::new(2), std::time::Duration::from_millis(100));
        let took = std::thread::scope(|s| {
            s.spawn(|| {
                let _making = h.draining.lock().unwrap();
                held.wait();
                std::thread::sleep(waited);
            });
            held.wait();
            let start = std::time::Instant::now();
            h.sync_put_off();
            start.elapsed()
        });
        assert!(took >= waited * 8 / 10, "waited for the other making: {took:?}");
        assert_eq!(h.keys[2].load(Ordering::Acquire), 0, "and made the slot after");
        assert!(h.put_off.lock().unwrap().is_empty());
    }

    /// mac (`crate::put_off`): at Close, slots put off are made by the
    /// recording thread when `BUILDING` is free and no other thread makes
    /// them, and left to the heap sync, without waiting, when not.
    #[test]
    fn slots_put_off_are_made_at_close_only_when_nothing_holds_them_up() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED slots_put_off_are_made_at_close_only_when_nothing_holds_them_up: no Metal bridge");
            return;
        };
        let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let record = [0u32; 3];
        let at = record.as_ptr() as u64;
        h.keys[4].store(77, Ordering::Release);
        h.put_off.lock().unwrap().push((4, at));
        {
            let _writer = crate::metal::memory::BUILDING.write().unwrap_or_else(|e| e.into_inner());
            h.sync_put_off_now();
        }
        assert_eq!(h.keys[4].load(Ordering::Acquire), 77, "BUILDING held: left");
        assert_eq!(h.put_off.lock().unwrap().len(), 1);
        {
            let _making = h.draining.lock().unwrap();
            std::thread::scope(|s| {
                s.spawn(|| h.sync_put_off_now());
            });
        }
        assert_eq!(h.keys[4].load(Ordering::Acquire), 77, "another thread making them: left");
        assert_eq!(h.put_off.lock().unwrap().len(), 1);
        // (Another test may make or release a wrap just then: looked again.)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h.keys[4].load(Ordering::Acquire) != 0 && std::time::Instant::now() < until {
            h.sync_put_off_now();
        }
        assert_eq!(h.keys[4].load(Ordering::Acquire), 0, "nothing in the way: made at Close");
        assert!(h.put_off.lock().unwrap().is_empty());
    }

    /// mac (`VICTORY_METAL_CPU_PICTURES=1`, `crate::metal::cpu_pictures`): a
    /// heap tells which slots view a picture the title's processor draws, made
    /// at once or put off; none that views a tiled texture, was cleared, or
    /// was made without the switch.
    #[test]
    fn a_heap_tells_the_slots_that_view_a_picture_the_cpu_draws() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED a_heap_tells_the_slots_that_view_a_picture_the_cpu_draws: no Metal bridge");
            return;
        };
        use crate::metal::cpu_pictures::TEST_ON;
        let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // R32_FLOAT, in rows and tiled; each a slot of its own.
        let record = |layout: u32| {
            let texture = crate::resource::test_texture(64, 32, 41, layout);
            let slot = Box::new([0u32; 8]);
            crate::descriptor::create_srv(std::ptr::null(), texture, std::ptr::null(), slot.as_ptr() as u64);
            (texture, slot)
        };
        let at = |r: &(This, Box<[u32; 8]>)| r.1.as_ptr() as u64;
        TEST_ON.set(Some(false));
        let off = record(1);
        h.mirror(1, at(&off));
        assert!(h.picture_at(1).is_none(), "without the switch");
        TEST_ON.set(Some(true));
        let (rows, tiled) = (record(1), record(0));
        h.mirror(2, at(&rows));
        h.mirror(3, at(&tiled));
        let memory = crate::resource::texture_memory(rows.0).expect("a texture").0 as usize;
        assert_eq!(h.picture_at(2).map(|t| t.memory), Some(memory));
        assert!([0, 1, 3, 4, 100].iter().all(|&i| h.picture_at(i).is_none()));
        // Put off: from the view records, before the slots are made.
        let uses = h.put_off_uses(&[(4, at(&rows)), (5, at(&tiled))]).unwrap_or_else(|_| panic!("both textures are made"));
        assert_eq!(uses.iter().map(|u| u.picture.as_ref().map(|t| t.memory)).collect::<Vec<_>>(), [Some(memory), None]);
        // Another texture's view in the slot, then none.
        h.mirror(2, at(&tiled));
        assert!(h.picture_at(2).is_none());
        h.mirror(3, at(&rows));
        assert!(h.picture_at(3).is_some());
        let cleared = [0u32; 8];
        h.mirror(3, cleared.as_ptr() as u64);
        assert!(h.picture_at(3).is_none());
        TEST_ON.set(None);
    }

    #[test]
    fn shadow_buckets_preserve_exact_removals_and_colliding_views() {
        use std::collections::HashSet;
        let ids = (0..20_000u64).map(|n| n << 12).chain([u64::MAX, 1, 7]);
        let mut expected: HashSet<_> = ids.collect();
        let mut actual = expected.clone();
        let filter = ShadowBuckets::from_ids(expected.iter().copied());
        assert!(expected.iter().all(|&id| filter.possible(id)));
        for id in (0..80_000u64).map(|n| n << 13).chain([1, 1, 2, 0, u64::MAX]) {
            assert_eq!(expected.remove(&id), filter.possible(id) && actual.remove(&id));
        }
        assert_eq!(expected, actual);
        let empty = ShadowBuckets::from_ids(std::iter::empty());
        assert!(!empty.possible(0));
    }

    #[test]
    fn a_typed_shadow_no_slot_names_is_swept() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED a_typed_shadow_no_slot_names_is_swept: no Metal bridge");
            return;
        };
        let data = [7u32; 12];
        let at = data.as_ptr() as u64;
        let wrap_id = 0x5eed_0000_0001;
        let present = |id: u64| {
            SHADOW_TYPED
                .read()
                .unwrap()
                .as_ref()
                .and_then(|m| m.get(&wrap_id))
                .is_some_and(|w| w.values().any(|s| s.resource_id == id))
        };
        let id = shadow_typed_view(wrap_id, at, 48, 6, crate::metal::format::mtl::RGBA32_FLOAT, 4, 16, Some(1.0f32.to_bits()))
            .expect("a shadow");
        // SAFETY: inside the entries.
        unsafe { write_entry(h.entries.add(3), Entry { gpu: 0, view: id, metadata: 0 }) };
        sweep_shadows();
        assert!(present(id), "named by a slot: kept");
        // Named by an entry the GPU is yet to write alone, then by one before such a slot's last.
        {
            let _held = crate::metal::queue::hold_late_alone();
            h.set(3, Entry::default(), false, None);
            h.set(3, Entry { gpu: 0, view: id, metadata: 0 }, true, None);
            sweep_shadows();
            assert!(present(id), "named by a late entry: kept");
            h.set(3, Entry::default(), false, None);
            sweep_shadows();
            assert!(present(id), "by one work may read before the slot's last is written: kept");
        }
        submit_late();
        assert!(settled(&h, 3));
        sweep_shadows();
        assert!(!present(id), "named by none and not looked up since: gone");
        let again = shadow_typed_view(wrap_id, at, 48, 6, crate::metal::format::mtl::RGBA32_FLOAT, 4, 16, Some(1.0f32.to_bits()))
            .expect("made again");
        assert_ne!(again, 0);
        crate::metal::memory::reap(crate::frame::current(), 0);
        let _ = wrap_gone(wrap_id);
    }

    #[test]
    fn slots_made_from_a_wrap_are_null_once_it_goes() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED slots_made_from_a_wrap_are_null_once_it_goes: no Metal bridge");
            return;
        };
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let mut meta = SlotMeta::default();
        let e = buffer(at + 256, 4096, &mut meta);
        assert_ne!(e.gpu, 0, "a buffer entry");
        assert_ne!(meta.wrap_id, 0, "the wrap it came from");
        // SAFETY: inside the entries.
        unsafe { h.entries.add(3).write(e) };
        h.keys[3].store(77, Ordering::Release);
        h.slot_nulls[3].store(5, Ordering::Relaxed);
        h.slot_wraps[3].store(meta.wrap_id, Ordering::Relaxed);
        h.note_use_chunk(meta.wrap_id, 3 >> WRAP_CHUNK_SHIFT);
        let before = forgotten();
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: inside the entries.
        let after = unsafe { h.entries.add(3).read() };
        assert_eq!((after.gpu, after.view, after.metadata), (crate::metal::pages::null_gpu(false), 5, 0), "the slot is null, with its stand-in");
        assert_eq!(h.keys[3].load(Ordering::Acquire), FORGOTTEN_KEY, "marked forgotten and made again when next named");
        assert!(forgotten() > before);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn slots_noted_before_moving_a_twin_are_still_forgotten_when_its_wrap_goes() {
        // Simulates `Heap::metal()` calling `scan()` on a freshly created twin
        // before moving it into a `OnceLock`.
        if crate::metal::metal().is_none() {
            println!("SKIPPED slots_noted_before_moving_a_twin_are_still_forgotten_when_its_wrap_goes: no Metal bridge");
            return;
        }
        let cell: std::sync::OnceLock<Arc<MetalHeap>> = std::sync::OnceLock::new();
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let placed = cell.get_or_init(|| {
            let Some(h) = MetalHeap::new(false, 8) else {
                panic!("Metal bridge required");
            };
            let mut meta = SlotMeta::default();
            let e = buffer(at + 128, 1024, &mut meta);
            assert_ne!(e.gpu, 0);
            assert_ne!(meta.wrap_id, 0);
            // SAFETY: inside the entries.
            unsafe { h.entries.add(2).write(e) };
            h.keys[2].store(99, Ordering::Release);
            h.slot_nulls[2].store(7, Ordering::Relaxed);
            h.slot_wraps[2].store(meta.wrap_id, Ordering::Relaxed);
            h.note_use_chunk(meta.wrap_id, 2 >> WRAP_CHUNK_SHIFT);
            h
        });
        let before = unsafe { placed.entries.add(2).read() };
        assert_ne!(before.gpu, 0, "live entry found before unwrap");
        crate::metal::memory::unwrap(at as usize, 0);
        let after = unsafe { placed.entries.add(2).read() };
        assert_eq!((after.gpu, after.view, after.metadata), (crate::metal::pages::null_gpu(false), 7, 0), "slot forgotten after moving twin");
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn unwritten_slots_name_a_null_texture_or_sampler_not_id_0() {
        let Some(views) = MetalHeap::new(false, 16) else {
            println!("SKIPPED unwritten_slots_name_a_null_texture_or_sampler_not_id_0: no Metal bridge");
            return;
        };
        let samplers = MetalHeap::new(true, 16).expect("a sampler heap twin");
        // A title slot never written, and an index past the title's slots.
        for i in [3usize, 100_000] {
            // SAFETY: inside the entries.
            let (v, s) = unsafe { (views.entries.add(i).read(), samplers.entries.add(i.min(1000)).read()) };
            assert_ne!(v.view, 0, "view slot {i}: a null texture");
            assert_ne!(s.gpu, 0, "sampler slot {i}: a sampler");
        }
    }

    #[test]
    fn a_view_heap_twin_covers_every_index_shaders_may_take() {
        use victory_shader::emit::{HEAP_SAMPLERS, HEAP_VIEWS, NULL_BUFFER_VIEW};
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED a_view_heap_twin_covers_every_index_shaders_may_take: no Metal bridge");
            return;
        };
        assert!(h.bytes >= HEAP_VIEWS as usize * size_of::<Entry>(), "{} bytes", h.bytes);
        let strides = h.strides.as_ref().expect("the view-stride table");
        // SAFETY: inside the table, a dword per entry.
        let stride = |i: usize| unsafe { strides.at.cast::<u32>().add(i).read() };
        assert_eq!(stride(0), 0, "an empty title slot");
        assert_eq!(stride(8), 4, "the first pair: a raw view");
        assert_eq!(stride(NULL_BUFFER_VIEW as usize), 0);
        for (i, unordered) in [(NULL_BUFFER_VIEW - 1, true), (NULL_BUFFER_VIEW, false)] {
            // SAFETY: inside the entries.
            let e = unsafe { h.entries.add(i as usize).read() };
            assert_eq!((e.gpu, e.metadata), (crate::metal::pages::null_gpu(unordered), 0), "the null raw views");
            assert_ne!(e.view, 0, "a stand-in texture buffer for typed accesses");
        }
        let samplers = MetalHeap::new(true, 4).expect("a sampler heap twin");
        assert!(samplers.bytes >= HEAP_SAMPLERS as usize * size_of::<Entry>());
    }

    #[test]
    fn buffer_views_take_their_ranges_from_their_descriptions() {
        // A raw SRV: R32_TYPELESS, buffer, mapping, pad, first 16, 64 elements, stride 0, flags RAW.
        let raw = [39, 1, 0x1688, 0, 16, 0, 64, 0, 1, 0];
        assert_eq!(buffer_range(&raw, false, 4096), (64, 256));
        // A structured UAV: unknown format, buffer, first 2, 10 elements of 48 bytes.
        let structured = [0, 1, 2, 0, 10, 48, 0, 0, 0, 0];
        assert_eq!(buffer_range(&structured, true, 4096), (96, 480));
        // A typed SRV of RGBA32F: 16 bytes an element; clipped to the buffer.
        let typed = [2, 1, 0x1688, 0, 4, 0, 1000, 0, 0, 0];
        assert_eq!(buffer_range(&typed, false, 1024), (64, 960));
    }

    #[test]
    fn d3d12_samplers_become_metal_samplers() {
        // Linear everything, wrap, LOD 0..13.
        let s = sampler_args(&[0x15, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 13.0f32.to_bits()]);
        assert_eq!((s.min, s.mag, s.mip, s.u), (1, 1, 2, 2));
        // Point, clamp; comparison less-equal; opaque white border.
        let c = sampler_args(&[0x80, 3, 4, 3, 0, 1, 4, 1.0f32.to_bits(), 1.0f32.to_bits(), 1.0f32.to_bits(), 1.0f32.to_bits(), 0, 0]);
        assert_eq!((c.min, c.mag, c.mip, c.u, c.v, c.compare, c.border), (0, 0, 1, 0, 5, 3, 2));
        // Anisotropic.
        let a = sampler_args(&[0x55, 1, 1, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!((a.min, a.mag, a.anisotropy), (1, 1, 8));
    }
}
