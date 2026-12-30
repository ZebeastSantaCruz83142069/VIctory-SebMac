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
    wide_r8: bool,
    wrap_id: u64,
    /// mac (`made`): the wrap's (or span's) object, which a lookup pins for
    /// the segment being recorded; a slot written from what was kept pins it
    /// the same (`crate::metal::memory::pin`).
    wrap_handle: u64,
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
    /// constant buffer view, all of whose bytes one wrap holds (and with
    /// `VICTORY_HEAP_SYNC_TYPED=1` a typed one with a texture buffer of its
    /// own over that wrap); the memory named for the page table at its
    /// making (address, bytes).
    named: Option<(u64, u64)>,
    /// mac (`made`, log only): why a buffer or constant buffer view's entry
    /// may not be kept ([`unkept`]; 0: it may, or it is no such view).
    unkept: u8,
    /// mac (`VICTORY_HEAP_SYNC_TYPED=1`): what a typed buffer view was made
    /// from ([`made::typed`]; `made::typed::NO`: it is none).
    typed: u8,
    /// `VICTORY_MIPS_ON_CARD`: the view is of a mip handle: which texture its
    /// levels are (`mipcard::shown_in_slot`), and whether the handle showed
    /// none yet (the entry made is null).
    mip: bool,
    mip_ident: u64,
    mip_null: bool,
}

impl SlotMeta {
    fn picture_mark(&self, view: &View) -> u32 {
        // An unordered R8 view may actually address one R32 per pixel.
        // Packing four byte addresses into a dword a second time sends
        // transparent tile marks to the wrong pixels.
        if self.wide_r8 { 0 } else { super::host::narrow_picture(view) }
    }
}

#[cfg(test)]
pub(crate) fn mask_mark_for_test(t: Arc<crate::metal::texture::MetalTexture>, w: u32, h: u32) -> u32 {
    let mut meta = SlotMeta::default();
    let resource = [3, 0, 0, 0, w, 0, h, 1 | 1 << 16, 62, 1, 0, 1, 4, 0];
    let mut desc = [0; 16];
    desc[..2].copy_from_slice(&[62, 4]);
    texture_entry_of(t, std::ptr::null_mut(), Some(desc[..10].try_into().unwrap()), true, &mut meta)
        .expect("unordered mask view");
    meta.picture_mark(&View::Placed(true, resource, desc))
}

/// mac (`VICTORY_HEAP_SYNC_CACHE=1`, log only): a line for every frame
/// summary, over its `frames` frames, of what the slots written from what
/// was kept did besides: the wraps they pinned that their segment had not
/// pinned yet. `None` without the switch.
///
/// And how often the places may have moved and a wrap or span went (the
/// steps of `memory`'s two epochs a frame), and with
/// `VICTORY_HEAP_SYNC_CACHE_CHECK=1` what the check found.
pub(crate) fn kept_line(frames: f64) -> Option<String> {
    made::on().then(|| {
        let line = made::line(frames.max(1.0), made::take_pinned(), made::take_epochs(), made::checking().then(made::take_checked));
        // mac (`VICTORY_HEAP_SYNC_TYPED=1`; without it why typed views are not kept is said all the same).
        let line = line + &made::typed_line(frames.max(1.0), made::typed_mode(), made::take_typed());
        if made::by_thread2() {
            line + &made::thread2_line(frames.max(1.0), made::take_thread2())
        } else if made::by_thread() {
            line + &made::thread_line(frames.max(1.0), made::take_thread())
        } else {
            line
        }
    })
}

/// Why a buffer or constant buffer view is not kept by its view record
/// (`crate::metal::upload_stats::add_unkept` counts them).
mod unkept {
    /// A typed view: its texture buffer has a life of its own. (With
    /// `VICTORY_HEAP_SYNC_TYPED=1` only one that may not be kept even so.)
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

/// mac: the typed views no slot names any more (`VICTORY_TYPED_VIEW_SWEEP`).
pub(crate) mod typed_sweep;

/// mac (`VICTORY_SLOT_NULLS`): slots of empty references.
pub(crate) mod nulls;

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

/// Tests: called once, when the thread named next makes a slot from its
/// view, after the view's entry is made and before the slot is written.
#[cfg(test)]
static AT_ENTRY: Mutex<Option<(std::thread::ThreadId, Box<dyn FnOnce() + Send>)>> = Mutex::new(None);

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

/// What [`MetalHeap::write_made_in_stripe`] gives back: what the slot held,
/// to be let go once its lock is, and the wrap to note for the slots' chunk.
type Written = (
    Option<(
        Option<super::ViewPin>,
        Option<Arc<crate::metal::texture::MetalTexture>>,
        Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
    )>,
    Option<(u64, u32)>,
);

/// What [`MetalHeap::empty_reference`] did of a slot (`VICTORY_SLOT_NULLS`).
enum Empty {
    No,
    Checked,
    Written(Written),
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

/// mac: `VICTORY_SLOT_COUNT_LOCAL=1` (off by default; an audit of the hot
/// path of 21 December): the counts of kept records found
/// (`VICTORY_HEAP_SYNC_CACHE=thread2`) are added up by each thread in cells
/// of its own and poured into the shared counters once a sync of changed
/// slots (`MetalHeap::sync_changed`), not written into them for every slot
/// from every thread. The lines say the same numbers.
fn count_local() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_SLOT_COUNT_LOCAL").is_ok_and(|v| v == "1");
        if on {
            tracing::info!("VICTORY_SLOT_COUNT_LOCAL=1: the slots' counts (kept records found) are added up by thread and poured out once a sync");
        }
        on
    })
}

/// What a thread counted in cells of its own ([`count_local`]) goes into the
/// shared counters when this is dropped: at the end of a sync of changed slots.
struct CountsPoured;

impl Drop for CountsPoured {
    fn drop(&mut self) {
        made::pour();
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
        /// The wrap's object (0: not known), pinned at each writing from
        /// this as a lookup pins it.
        pub(super) wrap_handle: u64,
        /// The memory named for the page table at each making: address, bytes.
        pub(super) named: (u64, u64),
        /// `crate::metal::upload_stats::kind`.
        pub(super) kind: u8,
        /// A typed view's ([`typed_mode`]): its entry names a texture buffer
        /// over the wrap, which is given back when the wrap goes.
        pub(super) typed: bool,
    }

    /// What a typed buffer view was made from (`SlotMeta::typed`).
    pub(super) mod typed {
        /// No typed view.
        pub(crate) const NO: u8 = 0;
        /// A texture buffer over the wrap that holds all of it: this one may be kept.
        pub(crate) const WHOLE: u8 = 1;
        /// A shadow copy (a format of three channels, or an offset Metal does
        /// not take): with `VICTORY_SHADOW_TYPED_REFILL=1` it is filled again
        /// at every lookup, and a sweep may take it.
        pub(crate) const SHADOW: u8 = 2;
        /// Its wrap ends inside it.
        pub(crate) const CUT: u8 = 3;
        /// No wrap holds it (yet).
        pub(crate) const NO_WRAP: u8 = 4;
        /// No texture buffer was made (a format or offset not taken): the stand-in.
        pub(crate) const REFUSED: u8 = 5;
    }

    /// Whether typed buffer views are kept.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Typed {
        Off,
        On,
        /// In every other 64 frames (`VICTORY_METAL_AB=typed`).
        Halves,
    }

    /// The setting for `VICTORY_HEAP_SYNC_TYPED` (`on`), whether the records
    /// are kept by thread by the ring of wraps released (`thread2`), and
    /// `VICTORY_METAL_AB`; and what does nothing, to be said.
    pub(super) fn typed_rule(on: bool, thread2: bool, ab: Option<&str>) -> (Typed, Option<&'static str>) {
        let halves = ab.map(str::trim) == Some("typed");
        match (on, thread2, halves) {
            (true, true, false) => (Typed::On, None),
            (true, true, true) => (Typed::Halves, None),
            (true, false, _) => (Typed::Off, Some("VICTORY_HEAP_SYNC_TYPED=1 does nothing without VICTORY_HEAP_SYNC_CACHE=thread2")),
            (false, _, true) => (Typed::Off, Some("VICTORY_METAL_AB=typed does nothing: its switch (VICTORY_HEAP_SYNC_TYPED=1) is off")),
            (false, _, false) => (Typed::Off, None),
        }
    }

    /// Tests set the mode for the process (0: the environment's; else 1 off, 2 on).
    #[cfg(test)]
    pub(super) static TEST_TYPED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    /// mac: `VICTORY_HEAP_SYNC_TYPED=1` (off by default; only with
    /// `VICTORY_HEAP_SYNC_CACHE=thread2`): a typed buffer view's slot is kept
    /// by its view record too, where one wrap holds all of the view and its
    /// texture buffer is one over that wrap ([`typed::WHOLE`]). About 6,700
    /// such slots a frame were made the usual way in the runs of 22 December,
    /// at about 2.4 us each against 0.6 to 0.8 for one written from what was
    /// kept.
    ///
    /// A kept record goes as every other's does. The texture buffer it names
    /// lives exactly as long as its wrap: `super::wrap_gone` puts the wrap
    /// into the ring first and only then gives its views back, both under
    /// `BUILDING` held alone, and a slot is written from a record under
    /// `BUILDING` held shared. That order must stay: Metal may give the
    /// number of a view that went to a new one, and a record found past its
    /// wrap would then show other data, not zeros.
    pub(super) fn typed_mode() -> Typed {
        #[cfg(test)]
        match TEST_TYPED.load(Ordering::Relaxed) {
            1 => return Typed::Off,
            2 => return Typed::On,
            _ => {}
        }
        static MODE: OnceLock<Typed> = OnceLock::new();
        *MODE.get_or_init(|| {
            let (mode, nothing) =
                typed_rule(crate::switch::on("VICTORY_HEAP_SYNC_TYPED"), on() && by_thread2(), std::env::var("VICTORY_METAL_AB").ok().as_deref());
            if let Some(why) = nothing {
                tracing::warn!("{why}");
            }
            if mode != Typed::Off {
                tracing::info!(
                    halves = mode == Typed::Halves,
                    "VICTORY_HEAP_SYNC_TYPED=1: typed buffer views whose bytes one wrap holds are kept by view record too (the \"typed views\" \
                     part of the \"heap sync cache\" line after the frame summary)"
                );
            }
            mode
        })
    }

    /// Whether typed views are kept, and written from what is kept, in the frame now.
    pub(super) fn typed_now() -> bool {
        match typed_mode() {
            Typed::Off => false,
            Typed::On => true,
            Typed::Halves => crate::frame::half_b(crate::frame::current()),
        }
    }

    /// The counts of typed views: found kept; made and kept; made and not
    /// kept though they may be (the switch is off, or it is half A); then
    /// not kept by why ([`typed::SHADOW`] and on).
    pub(super) const TYPED_FOUND: usize = 0;
    pub(super) const TYPED_KEPT: usize = 1;
    pub(super) const TYPED_LEFT: usize = 2;
    pub(super) const TYPED_COUNTS: usize = TYPED_LEFT + typed::REFUSED as usize;

    /// Since the last [`take_typed`], by half (A, and all without halves; B).
    static TYPED_SAID: [[AtomicU64; TYPED_COUNTS]; 2] = [const { [const { AtomicU64::new(0) }; TYPED_COUNTS] }; 2];

    thread_local! {
        /// `VICTORY_SLOT_COUNT_LOCAL=1`: this thread's, not poured out yet.
        static TYPED_LOCAL: std::cell::Cell<[[u64; TYPED_COUNTS]; 2]> = const { std::cell::Cell::new([[0; TYPED_COUNTS]; 2]) };
    }

    fn typed_count(at: usize) {
        let half = usize::from(typed_mode() == Typed::Halves && typed_now());
        if super::count_local() {
            TYPED_LOCAL.with(|c| {
                let mut counts = c.get();
                counts[half][at] += 1;
                c.set(counts);
            });
        } else {
            TYPED_SAID[half][at].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A typed view was made the usual way from `what` ([`typed`]), and kept or not.
    pub(super) fn typed_made(what: u8, kept: bool) {
        typed_count(match what {
            typed::WHOLE if kept => TYPED_KEPT,
            typed::WHOLE => TYPED_LEFT,
            why => TYPED_LEFT + usize::from(why - typed::WHOLE),
        });
    }

    /// The counts by half since the last call, and the frames of each half.
    pub(super) fn take_typed() -> [(u64, [u64; TYPED_COUNTS]); 2] {
        static FROM: AtomicU64 = AtomicU64::new(0);
        let now = crate::frame::current();
        let frames = crate::list::metal::frames_by_half(FROM.swap(now, Ordering::Relaxed), now);
        std::array::from_fn(|half| (frames[half], std::array::from_fn(|at| TYPED_SAID[half][at].swap(0, Ordering::Relaxed))))
    }

    /// What [`super::kept_line`] says of the typed views: over `frames`
    /// frames, or with halves each half's over its own.
    pub(super) fn typed_line(frames: f64, mode: Typed, halves: [(u64, [u64; TYPED_COUNTS]); 2]) -> String {
        let text = |frames: f64, counts: [u64; TYPED_COUNTS]| {
            let [found, kept, left, shadow, cut, no_wrap, refused] = counts.map(|n| n as f64 / frames);
            format!(
                "{found:.0} a frame found kept, {kept:.0} made and kept, {left:.0} made that may be kept and were not; not to be kept: \
                 {shadow:.0} of a shadow copy, {cut:.0} cut short by their wrap's end, {no_wrap:.0} with no wrap, {refused:.0} refused"
            )
        };
        let [(in_a, a), (in_b, b)] = halves;
        match mode {
            Typed::Halves => format!(
                "; typed views (VICTORY_HEAP_SYNC_TYPED=1, VICTORY_METAL_AB=typed): A, {in_a} frames: {}; B, {in_b} frames: {}",
                text(in_a.max(1) as f64, a),
                text(in_b.max(1) as f64, b)
            ),
            mode => {
                let all = std::array::from_fn(|at| a[at] + b[at]);
                format!("; typed views (VICTORY_HEAP_SYNC_TYPED={}): {}", u8::from(mode == Typed::On), text(frames, all))
            }
        }
    }

    const SLOTS: usize = 1 << 17;
    static TABLE: OnceLock<Box<[Mutex<Option<Made>>]>> = OnceLock::new();

    fn table() -> &'static [Mutex<Option<Made>>] {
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
        // mac (`VICTORY_HEAP_SYNC_CACHE=thread2`): the thread's own, by the wraps released.
        if by_thread2() {
            let found = RING_THREAD.with_borrow_mut(|t| {
                t.sync_now(Some((key, stale)));
                t.get(key)
            });
            // mac (`VICTORY_HEAP_SYNC_TYPED=1`): a typed view's, but in half A of its halves.
            let found = found.filter(|m| !m.typed || typed_now());
            if let Some(m) = &found {
                if m.typed {
                    typed_count(TYPED_FOUND);
                }
                // mac (`VICTORY_SLOT_COUNT_LOCAL=1`): counted by the thread, poured out once a sync.
                if super::count_local() {
                    FOUND_LOCAL.with(|c| c.set(c.get() + 1));
                } else {
                    THREAD2_SAID[0].fetch_add(1, Ordering::Relaxed);
                }
            }
            return found;
        }
        // mac (`VICTORY_HEAP_SYNC_CACHE=thread`): the thread's own.
        if by_thread() {
            let stamp = stamp();
            let (found, emptied) = THREAD.with_borrow_mut(|t| t.get(key, stamp));
            if let Some(why) = emptied {
                THREAD_SAID[1 + why].fetch_add(1, Ordering::Relaxed);
            }
            if found.is_some() {
                THREAD_SAID[0].fetch_add(1, Ordering::Relaxed);
            }
            return found;
        }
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

    /// Wraps pinned at a writing from what was kept that were not pinned
    /// already, since the last [`take_pinned`] (log only).
    static PINNED: AtomicU64 = AtomicU64::new(0);

    pub(super) fn pinned() {
        PINNED.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn take_pinned() -> u64 {
        PINNED.swap(0, Ordering::Relaxed)
    }

    /// `memory`'s two epochs at the line before.
    static EPOCHS_SAID: [AtomicU64; 2] = [const { AtomicU64::new(1) }; 2];

    /// The steps of `memory`'s two epochs since the last call.
    pub(super) fn take_epochs() -> [u64; 2] {
        let now = crate::metal::memory::epochs();
        std::array::from_fn(|i| now[i].saturating_sub(EPOCHS_SAID[i].swap(now[i], Ordering::Relaxed)))
    }

    /// [`super::kept_line`] from its counts: the wraps pinned, the epochs'
    /// steps, and with the check what [`take_checked`] gives.
    pub(super) fn line(frames: f64, pinned: u64, epochs: [u64; 2], checked: Option<[u64; 4]>) -> String {
        let check = checked.map_or_else(String::new, |[checked, differed, by_another, in_all]| {
            format!(
                "; check (VICTORY_HEAP_SYNC_CACHE_CHECK=1): {:.0} slots a frame found kept and made the usual way, {differed} of them not as kept \
                 ({in_all} since the start), {by_another} the same memory by another span",
                checked as f64 / frames
            )
        });
        format!(
            "heap sync cache (VICTORY_HEAP_SYNC_CACHE=1): slots written from what was kept pinned {:.1} wraps a frame that their segment had not pinned; \
             places may have moved {:.1} times a frame, wraps or spans went {:.1} times a frame{check}",
            pinned as f64 / frames,
            epochs[0] as f64 / frames,
            epochs[1] as f64 / frames,
        )
    }

    /// What [`super::kept_line`] ends with for the threads' tables.
    pub(super) fn thread_line(frames: f64, [found, moved, went, spent, replaced]: [u64; 5]) -> String {
        let a = |n: u64| n as f64 / frames;
        format!(
            "; kept by thread (VICTORY_HEAP_SYNC_CACHE=thread): {:.0} records a frame found; a thread's records let go {:.1} times a frame for \
             places moved, {:.1} for a wrap or span gone, {:.1} for a view's resource released; {:.0} records a frame took another's place",
            a(found),
            a(moved),
            a(went),
            a(spent),
            a(replaced)
        )
    }

    /// Tests turn the check on for the process.
    #[cfg(test)]
    pub(super) static TEST_CHECK: AtomicBool = AtomicBool::new(false);

    /// mac: `VICTORY_HEAP_SYNC_CACHE_CHECK=1` (off by default; with
    /// `VICTORY_HEAP_SYNC_CACHE=1`): a slot found kept is not written from
    /// what was kept but made the usual way, as without the cache, and what
    /// is made is compared with what was kept (the entry, the address words,
    /// the stride): the differences are counted for [`super::kept_line`]
    /// and the first eight said. A range across several wraps may lie in more
    /// than one span, and a lookup takes the one that begins nearest to it:
    /// where that came after the record was kept, both name the same memory
    /// as long as the first is there, and such a slot is counted apart
    /// ([`same_memory`]). What a run with the cache would have
    /// written wrong is seen so, with nothing wrong written. A run with it
    /// measures the check, not the cache.
    pub(super) fn checking() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        #[cfg(test)]
        if TEST_CHECK.load(Ordering::Relaxed) {
            return true;
        }
        *ON.get_or_init(|| {
            let on = crate::switch::on("VICTORY_HEAP_SYNC_CACHE_CHECK");
            if on {
                tracing::info!(
                    "VICTORY_HEAP_SYNC_CACHE_CHECK=1: slots found kept are made the usual way and compared with what was kept \
                     (the \"heap sync cache\" line after the frame summary)"
                );
            }
            on
        })
    }

    thread_local! {
        /// The check: what this thread found kept for slots it is about to make the usual way.
        static EXPECTED: std::cell::RefCell<Vec<Made>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The check's counts: slots checked, slots that differed and slots that
    /// name the same memory by another span ([`same_memory`]) since the last
    /// [`take_checked`], and those that differed since the start.
    static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

    pub(super) fn take_checked() -> [u64; 4] {
        let [checked, differed, by_another, in_all] = &CHECKED;
        [
            checked.swap(0, Ordering::Relaxed),
            differed.swap(0, Ordering::Relaxed),
            by_another.swap(0, Ordering::Relaxed),
            in_all.load(Ordering::Relaxed),
        ]
    }

    /// Whether `kept` differs from what was made (`entry`, `words`, `stride`)
    /// only in the span its address goes through, and that span is still
    /// there: what it names is then the same memory. (Asked under `BUILDING`,
    /// so none goes meanwhile.) A typed view has a texture buffer of its own
    /// over each span: the one kept must be of the span it was kept by.
    fn same_memory(kept: &Made, entry: &Entry, words: &[u32; 4], stride: u32) -> bool {
        kept.entry.gpu != entry.gpu
            && (&kept.words, kept.stride, kept.entry.metadata) == (words, stride, entry.metadata)
            && (kept.entry.view == entry.view || kept.typed && super::typed_view_of(kept.wrap_id, kept.entry.view))
            && crate::metal::memory::named_by(kept.wrap_id, kept.named.0 as usize, kept.named.1 as usize) == Some(kept.entry.gpu)
    }

    /// The check: the slot of `kept`'s view record is made the usual way next, on this thread.
    pub(super) fn expect(kept: Made) {
        EXPECTED.with_borrow_mut(|e| e.push(kept));
    }

    fn differed(kept: &Made, made: Option<(&Entry, &[u32; 4], u32)>) {
        CHECKED[1].fetch_add(1, Ordering::Relaxed);
        if CHECKED[3].fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                key = format_args!("{:#x}", kept.key),
                kept = ?(kept.entry, kept.words, kept.stride),
                made = ?made,
                wrap_id = kept.wrap_id,
                named = ?kept.named,
                "VICTORY_HEAP_SYNC_CACHE_CHECK: a slot made the usual way is not what was kept for its view record"
            );
        }
    }

    /// The check: the slot of view record `key` was just made the usual way
    /// as `entry`, `words`, `stride`; compared with what was found kept for
    /// it, if this thread expects it ([`expect`]).
    pub(super) fn check(key: u64, entry: &Entry, words: &[u32; 4], stride: u32) {
        if !checking() {
            return;
        }
        let Some(kept) = EXPECTED.with_borrow_mut(|e| e.iter().position(|m| m.key == key).map(|i| e.swap_remove(i))) else { return };
        CHECKED[0].fetch_add(1, Ordering::Relaxed);
        if (&kept.entry, &kept.words, kept.stride) != (entry, words, stride) {
            if same_memory(&kept, entry, words, stride) {
                CHECKED[2].fetch_add(1, Ordering::Relaxed);
            } else {
                differed(&kept, Some((entry, words, stride)));
            }
        }
    }

    /// The check: the slots this thread expected are all made; one that the
    /// usual way did not come to make counts as differing.
    pub(super) fn all_made() {
        if !checking() {
            return;
        }
        for kept in EXPECTED.with_borrow_mut(std::mem::take) {
            CHECKED[0].fetch_add(1, Ordering::Relaxed);
            differed(&kept, None);
        }
    }

    /// How many times the threads were told to let their records go
    /// ([`FORGOTTEN`]; never 0): what [`put_since`] is given.
    pub(super) fn let_go() -> u64 {
        FORGOTTEN.load(Ordering::Acquire)
    }

    /// Every thread lets all it keeps go before it next takes or keeps a
    /// record (`super::typed_sweep`, its step 2; with `=thread2`).
    pub(super) fn forget_all() {
        retire(0);
    }

    /// Tests: [`put_since`] keeps whatever it is given, to show what it is for.
    #[cfg(test)]
    pub(super) static TEST_KEEP_STALE: AtomicBool = AtomicBool::new(false);

    /// [`put`] of what was made from a lookup after [`let_go`] was `since`
    /// (0: not asked): not kept if the records were let go meanwhile. Whether
    /// it was kept. Compared with what the thread's table was just brought up
    /// to, not with the count read again: a sweep could step it between the two.
    pub(super) fn put_since(made: Made, since: u64) -> bool {
        #[cfg(test)]
        let since = if TEST_KEEP_STALE.load(Ordering::Relaxed) { 0 } else { since };
        if !by_thread2() {
            put(made);
            return true;
        }
        keep_in_ring(made, since)
    }

    fn keep_in_ring(made: Made, since: u64) -> bool {
        let kept = RING_THREAD.with_borrow_mut(|t| t.put_current(made, since));
        if kept == Some(true) {
            THREAD2_SAID[4].fetch_add(1, Ordering::Relaxed);
        }
        kept.is_some()
    }

    /// Keeps `made` (in the place of whatever record was there).
    pub(super) fn put(made: Made) {
        // mac (`VICTORY_HEAP_SYNC_CACHE=thread2`): in the thread's own.
        if by_thread2() {
            keep_in_ring(made, 0);
            return;
        }
        // mac (`VICTORY_HEAP_SYNC_CACHE=thread`): in the thread's own.
        if by_thread() {
            let stamp = stamp();
            let (emptied, replaced) = THREAD.with_borrow_mut(|t| t.put(made, stamp));
            if let Some(why) = emptied {
                THREAD_SAID[1 + why].fetch_add(1, Ordering::Relaxed);
            }
            if replaced {
                THREAD_SAID[4].fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        *place(made.key).lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
    }

    /// mac: `VICTORY_HEAP_SYNC_CACHE=thread` (off by default; `=1` is the
    /// one table as before): each thread keeps what the view records it met
    /// were made in a table of its own ([`ThreadMade`]), read and written
    /// with no lock; the shared table is not used. Finding a record in the
    /// shared table cost about what making its slot does (a lock for every
    /// place of 131,072, and the ring of wraps released), which is why the
    /// switch gained nothing in its one run. WinMac came to the same and
    /// keeps its buffer entries by thread (875d165, GPL-3.0).
    ///
    /// What a thread keeps counts while three counts are what they were
    /// when it was kept ([`stamp`]): the places of wraps (`MOVE_EPOCH`), the
    /// wraps and spans released (`UNMAP_EPOCH`), and the view records spent
    /// ([`FORGOTTEN`]: a record's resource released, which `forget` took out
    /// of the shared table by its key and cannot reach in a thread's). They
    /// are read at every finding and keeping; at another stamp all the
    /// thread keeps goes. A wrap is released under `BUILDING`'s write lock
    /// and a slot is written under its read lock, so between a finding and
    /// the slot's writing no wrap goes.
    pub(super) fn by_thread() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        #[cfg(test)]
        if TEST_THREAD.load(Ordering::Relaxed) {
            return true;
        }
        *ON.get_or_init(|| {
            let on = std::env::var("VICTORY_HEAP_SYNC_CACHE").is_ok_and(|v| v.trim() == "thread");
            if on {
                tracing::info!(
                    "VICTORY_HEAP_SYNC_CACHE=thread: what view records were made is kept by each thread, good while no wrap \
                     moved or went and no view's resource was released (the \"heap sync cache\" line after the frame summary)"
                );
            }
            on
        })
    }

    /// Tests turn the threads' tables on for the process.
    #[cfg(test)]
    pub(super) static TEST_THREAD: AtomicBool = AtomicBool::new(false);

    /// mac: `VICTORY_HEAP_SYNC_CACHE=thread2` (off by default; the
    /// reviewer's specification of 21 December, N-532): the threads' tables
    /// as `=thread`, but a table lets go only the records of wraps that
    /// went, as the shared table does by the ring of wraps released
    /// ([`wrap_gone`]), where `=thread` let everything go at any step of its
    /// three counts: over a hundred times a frame in session 7, with 41 % of
    /// the slots written from what was kept. A table knows up to which
    /// release it is checked ([`ThreadRing::seen`]); at a finding or keeping
    /// after more releases it takes their wraps from the ring and lets go
    /// the records made from them, or everything if more went than the ring
    /// remembers ([`RELEASED`]). It keeps how many of its records are of
    /// each wrap, so a wrap none of them is of costs one lookup and no walk
    /// (the specification's mask of 64 bits by the wrap's number would be
    /// full with the thousands of records a table holds). A table has
    /// [`RING_SLOTS`] places.
    ///
    /// The places of wraps (`MOVE_EPOCH`) are not looked at, as the shared
    /// table does not: it steps when a wrap or span that was used goes,
    /// which the ring tells of by the wrap, and when a new wrap lands beside
    /// a used one, which changes what a range across the two is made of and
    /// nothing of a record made wholly inside one wrap, the only kind kept.
    /// With `VICTORY_HEAP_SYNC_RECORDS=1`, a released resource retires
    /// its exact records. Without it, or on a sweep or missed history,
    /// the entire table goes.
    pub(super) fn by_thread2() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        #[cfg(test)]
        if TEST_THREAD2.load(Ordering::Relaxed) {
            return true;
        }
        *ON.get_or_init(|| {
            let on = std::env::var("VICTORY_HEAP_SYNC_CACHE").is_ok_and(|v| v.trim() == "thread2");
            if on {
                tracing::info!(
                    "VICTORY_HEAP_SYNC_CACHE=thread2: what view records were made is kept by each thread; a wrap that goes takes                      only its own records with it (the \"heap sync cache\" line after the frame summary)"
                );
            }
            on
        })
    }

    /// Whether the records are kept by thread, either way.
    #[cfg(test)]
    pub(super) fn by_threads() -> bool {
        by_thread() || by_thread2()
    }

    #[cfg(test)]
    pub(super) static TEST_THREAD2: AtomicBool = AtomicBool::new(false);

    /// Places in a thread's table with `=thread2`.
    pub(super) const RING_SLOTS: usize = 16384;

    /// The wraps released since a table was last checked.
    pub(super) enum Gone {
        /// These (at most [`RELEASED`]).
        Wraps(Vec<u64>),
        /// More than are remembered.
        TooMany,
    }

    /// The wraps released from `seen` on, and the count they are told up to.
    fn gone_since(seen: u64) -> (Gone, u64) {
        let now = released();
        if now.wrapping_sub(seen) > RELEASED as u64 {
            return (Gone::TooMany, now);
        }
        let wraps: Vec<u64> = (seen..now).map(|seq| RING[seq as usize % RELEASED].load(Ordering::Acquire)).collect();
        // More released meanwhile may have taken the places just read.
        if released().wrapping_sub(seen) > RELEASED as u64 { (Gone::TooMany, released()) } else { (Gone::Wraps(wraps), now) }
    }

    /// A thread's kept records with `=thread2` ([`by_thread2`]).
    pub(super) struct ThreadRing {
        /// [`released`] up to which the table is checked, and [`FORGOTTEN`] then.
        seen: u64,
        forgotten: u64,
        /// By place: the record's wrap (0: none kept there), and the record.
        wraps: Vec<u64>,
        records: Vec<Made>,
        /// How many of the records are of each wrap.
        of_wrap: std::collections::HashMap<u64, u32, crate::fast_keys::Keys>,
    }

    impl ThreadRing {
        pub(super) fn new() -> Self {
            Self { seen: 0, forgotten: 0, wraps: Vec::new(), records: Vec::new(), of_wrap: Default::default() }
        }

        fn place(key: u64) -> usize {
            (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & (RING_SLOTS - 1)
        }

        fn clear(&mut self) {
            self.wraps.fill(0);
            self.of_wrap.clear();
        }

        /// A slot taken by another key, including a different generation
        /// of the same record, survives. Keep the counts in sync with put().
        fn retire_keys(&mut self, recent: &[u64; RELEASED], now: u64) {
            let Some(count) = now.checked_sub(self.forgotten) else { return };
            if self.forgotten == 0 || count > RELEASED as u64 {
                return;
            }
            let keys = (self.forgotten..now).map(|seq| recent[seq as usize % RELEASED]);
            // Zero means every cached typed view could have been swept.
            // Keep the old generation, so sync() takes its full-clear path.
            if keys.clone().any(|key| key == 0) {
                return;
            }
            for key in keys {
                let at = Self::place(key);
                if self.wraps.get(at).is_some_and(|&id| id != 0) && self.records[at].key == key {
                    let id = std::mem::take(&mut self.wraps[at]);
                    self.untrack(id);
                }
            }
            self.forgotten = now;
        }

        /// A release between lookup and insertion has already been
        /// consumed by sync_now. Never reinsert a record it invalidated.
        /// Normal slot writes hold BUILDING shared, so a matching sequence
        /// needs neither a second atomic load nor a scan.
        fn put_current(&mut self, mut made: Made, since: u64) -> Option<bool> {
            self.sync_now(None);
            if since != 0 && self.forgotten != since {
                return None;
            }
            if made.seq != self.seen {
                let (live, now) = wrap_there(made.wrap_id, made.seq);
                if !live || now != self.seen {
                    return None;
                }
                made.seq = now;
            }
            Some(self.put(made))
        }

        /// Brings the table up to the releases and spent records of now.
        fn sync_now(&mut self, lookup: Option<(u64, &mut u64)>) {
            let forgotten = FORGOTTEN.load(Ordering::Acquire);
            if released() == self.seen && forgotten == self.forgotten {
                return;
            }
            let (gone, now) = gone_since(self.seen);
            // Eager eviction would otherwise lose the stale-hit count.
            // Count only the record this lookup was about to take.
            if now != self.seen
                && let Some((key, stale)) = lookup
                && let Some(previous) = self.get(key)
            {
                let lost = match &gone {
                    Gone::TooMany => true,
                    Gone::Wraps(ids) => ids.contains(&previous.wrap_id),
                };
                *stale += u64::from(lost);
            }
            // Never wait for a writer under a slot stripe. If the sequence
            // advanced again, the next writer could have reused the oldest
            // entry. Leave the generation unchanged for a full clear.
            if self.forgotten != forgotten
                && record_retirement()
                && matches!(&gone, Gone::Wraps(_))
                && let Ok(recent) = RETIRED.try_read()
                && recent.next == forgotten
                && FORGOTTEN.load(Ordering::Acquire) == forgotten
            {
                self.retire_keys(&recent.keys, forgotten);
            }
            let [all, removed] = self.sync(forgotten, gone, now);
            THREAD2_SAID[1].fetch_add(all, Ordering::Relaxed);
            THREAD2_SAID[2].fetch_add(removed, Ordering::Relaxed);
            THREAD2_SAID[3].fetch_add(u64::from(removed != 0), Ordering::Relaxed);
        }

        /// At `forgotten` records spent and `gone` wraps released up to
        /// `now`: whether everything kept went (1) and how many records
        /// went with their wraps.
        pub(super) fn sync(&mut self, forgotten: u64, gone: Gone, now: u64) -> [u64; 2] {
            let kept = !self.of_wrap.is_empty();
            let spent = std::mem::replace(&mut self.forgotten, forgotten) != forgotten;
            self.seen = now;
            let wraps = match gone {
                Gone::Wraps(wraps) if !spent => wraps,
                _ => {
                    self.clear();
                    return [u64::from(kept), 0];
                }
            };
            // The wraps this table has records of, taken out of the count: the walk lets their records go.
            let mut ours: Vec<u64> = wraps.into_iter().filter(|w| self.of_wrap.remove(w).is_some()).collect();
            if ours.is_empty() {
                return [0, 0];
            }
            // A burst can retire 256 wraps while this worker holds a slot stripe.
            // Sort only the worker's private IDs, retaining the short linear scan
            // for small batches. Always match the entire wrap ID before eviction.
            let bounds = if ours.len() > 16 {
                ours.sort_unstable();
                Some(ours[0]..=ours[ours.len() - 1])
            } else {
                None
            };
            let mut removed = 0;
            for wrap in self.wraps.iter_mut().filter(|w| **w != 0) {
                let gone = match &bounds {
                    Some(range) => range.contains(&*wrap) && ours.binary_search(&*wrap).is_ok(),
                    None => ours.contains(wrap),
                };
                if gone {
                    *wrap = 0;
                    removed += 1;
                }
            }
            [0, removed]
        }

        /// What record `key` was made, if this thread keeps it.
        pub(super) fn get(&self, key: u64) -> Option<Made> {
            let at = Self::place(key);
            (*self.wraps.get(at)? != 0).then(|| self.records[at]).filter(|m| m.key == key)
        }

        /// Stop counting one place, either reassigned or retired.
        fn untrack(&mut self, id: u64) {
            if let Some(n) = self.of_wrap.get_mut(&id) {
                *n -= 1;
                if *n == 0 {
                    self.of_wrap.remove(&id);
                }
            }
        }

        /// Keeps `made`; whether another record's place was taken.
        pub(super) fn put(&mut self, made: Made) -> bool {
            if self.wraps.is_empty() {
                self.wraps = vec![0; RING_SLOTS];
                self.records = vec![made; RING_SLOTS];
            }
            let at = Self::place(made.key);
            let was = std::mem::replace(&mut self.wraps[at], made.wrap_id);
            let replaced = was != 0 && self.records[at].key != made.key;
            if was != 0 && was != made.wrap_id {
                self.untrack(was);
            }
            if was != made.wrap_id {
                *self.of_wrap.entry(made.wrap_id).or_insert(0) += 1;
            }
            self.records[at] = made;
            replaced
        }
    }

    thread_local! {
        static RING_THREAD: std::cell::RefCell<ThreadRing> = std::cell::RefCell::new(ThreadRing::new());
    }

    /// `=thread2`, all threads, since the last [`take_thread2`]: records
    /// found; times a thread let everything go; records let go with their
    /// wraps, and the walks that did it; records that took another's place.
    static THREAD2_SAID: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

    thread_local! {
        /// `VICTORY_SLOT_COUNT_LOCAL=1`: records this thread found, not poured out yet.
        static FOUND_LOCAL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// The thread's count goes into the shared one (`super::CountsPoured`).
    pub(super) fn pour() {
        let n = FOUND_LOCAL.with(|c| c.replace(0));
        if n != 0 {
            THREAD2_SAID[0].fetch_add(n, Ordering::Relaxed);
        }
        let typed = TYPED_LOCAL.with(|c| c.replace([[0; TYPED_COUNTS]; 2]));
        for (shared, n) in TYPED_SAID.iter().flatten().zip(typed.into_iter().flatten()) {
            if n != 0 {
                shared.fetch_add(n, Ordering::Relaxed);
            }
        }
    }

    pub(super) fn take_thread2() -> [u64; 5] {
        std::array::from_fn(|i| THREAD2_SAID[i].swap(0, Ordering::Relaxed))
    }

    /// What [`super::kept_line`] ends with for `=thread2`.
    pub(super) fn thread2_line(frames: f64, [found, all, removed, walks, replaced]: [u64; 5]) -> String {
        let a = |n: u64| n as f64 / frames;
        format!(
            "; kept by thread (VICTORY_HEAP_SYNC_CACHE=thread2): {:.0} records a frame found; a thread let all its records go {:.2} times a frame \
             (a view's resource released, or more wraps gone than are remembered); {:.0} records a frame went with their wrap in {:.1} walks; \
             {:.0} records a frame took another's place",
            a(found),
            a(all),
            a(removed),
            a(walks),
            a(replaced)
        )
    }

    /// One past the most recent retirement. A view key is the entire
    /// generation and index. Zero is reserved for typed-buffer sweeps.
    static FORGOTTEN: AtomicU64 = AtomicU64::new(1);

    struct Retirements {
        next: u64,
        keys: [u64; RELEASED],
    }

    static RETIRED: std::sync::RwLock<Retirements> = std::sync::RwLock::new(Retirements { next: 1, keys: [0; RELEASED] });

    fn record_retirement() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_SYNC_RECORDS"))
    }

    fn retire(key: u64) {
        if !record_retirement() {
            FORGOTTEN.fetch_add(1, Ordering::AcqRel);
            return;
        }
        // Invalidate before touching the optional history. A release
        // under VIEWS must not wait for a worker or another publisher.
        // Zero is reserved for a lookup without a sweep guard.
        let advance = |seq: u64| seq.wrapping_add(1).max(1);
        let seq = FORGOTTEN
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |s| Some(advance(s)))
            .expect("every retirement advances the sequence");
        let next = advance(seq);
        if let Ok(mut recent) = RETIRED.try_write()
            && FORGOTTEN.load(Ordering::Acquire) == next
        {
            // A skipped publication leaves a gap. Retain the newest key,
            // but mark every earlier position as a full invalidation.
            if recent.next != seq {
                recent.keys.fill(0);
            }
            recent.keys[seq as usize % RELEASED] = key;
            recent.next = next;
        }
    }

    /// What a thread's kept records count under: `MOVE_EPOCH`, `UNMAP_EPOCH`, [`FORGOTTEN`].
    fn stamp() -> [u64; 3] {
        let [moved, went] = crate::metal::memory::epochs();
        [moved, went, FORGOTTEN.load(Ordering::Acquire)]
    }

    /// Places in a thread's table: a record's place is its key's, and a
    /// record that comes to a place taken takes it.
    const THREAD_SLOTS: usize = 4096;

    /// A thread's kept records ([`by_thread`]). A place counts while its
    /// turn is the table's, which moves on when the stamp is another.
    pub(super) struct ThreadMade {
        stamp: [u64; 3],
        turn: u64,
        places: Vec<(u64, Made)>,
    }

    impl ThreadMade {
        pub(super) const fn new() -> Self {
            Self { stamp: [0; 3], turn: 0, places: Vec::new() }
        }

        fn place(key: u64) -> usize {
            (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & (THREAD_SLOTS - 1)
        }

        /// At `stamp`: all that was kept under another goes; which count
        /// differed (0 the places, 1 a wrap gone, 2 a record spent), if any
        /// did and something was kept.
        fn at(&mut self, stamp: [u64; 3]) -> Option<usize> {
            if self.turn != 0 && self.stamp == stamp {
                return None;
            }
            let why = (self.turn != 0).then(|| (0..3).find(|&i| self.stamp[i] != stamp[i]).unwrap_or(0));
            self.stamp = stamp;
            self.turn += 1;
            why
        }

        /// What record `key` was made, if this thread kept it under
        /// `stamp`; and why all it kept went just now, if it did.
        pub(super) fn get(&mut self, key: u64, stamp: [u64; 3]) -> (Option<Made>, Option<usize>) {
            let emptied = self.at(stamp);
            let found = self.places.get(Self::place(key)).filter(|(turn, m)| *turn == self.turn && m.key == key).map(|(_, m)| *m);
            (found, emptied)
        }

        /// Keeps `made` under `stamp`; why all that was kept went just now,
        /// if it did, and whether another record's place was taken.
        pub(super) fn put(&mut self, made: Made, stamp: [u64; 3]) -> (Option<usize>, bool) {
            let emptied = self.at(stamp);
            if self.places.is_empty() {
                self.places = vec![(0, made); THREAD_SLOTS];
            }
            let at = &mut self.places[Self::place(made.key)];
            let replaced = at.0 == self.turn && at.1.key != made.key;
            *at = (self.turn, made);
            (emptied, replaced)
        }
    }

    thread_local! {
        static THREAD: std::cell::RefCell<ThreadMade> = const { std::cell::RefCell::new(ThreadMade::new()) };
    }

    /// The threads' tables, all threads, since the last [`take_thread`]:
    /// records found; times a thread's records went for the places moved,
    /// for a wrap gone, for a record spent; records that took another's place.
    static THREAD_SAID: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

    pub(super) fn take_thread() -> [u64; 5] {
        std::array::from_fn(|i| THREAD_SAID[i].swap(0, Ordering::Relaxed))
    }

    /// The view record `key` is spent (its resource released): not kept.
    pub(super) fn forget(key: u64) {
        // All thread tables observe the step. Only thread2 can retire
        // a single record without invalidating unrelated entries.
        retire(key);
        // A release under VIEWS need not allocate the shared table. R7
        // keeps records locally and never inserts into this table.
        if TABLE.get().is_none() && (by_thread2() || by_thread()) {
            return;
        }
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
                wrap_handle: 0,
                named: (0x1000, 64),
                kind: crate::metal::upload_stats::kind::BUFFER,
                typed: false,
            }
        }

        /// `VICTORY_HEAP_SYNC_CACHE=thread`: a record a thread kept is found
        /// under the stamp it was kept under and under no other, whichever
        /// of the three counts stepped (after WinMac's
        /// `buffer_entries_are_kept_only_within_their_move_epoch`); a record
        /// that comes to a place taken takes it; and the line says them.
        #[test]
        fn a_threads_records_are_found_only_under_the_stamp_they_were_kept_under() {
            let mut t = ThreadMade::new();
            let (a, b) = (0xfff2_0000_0000_0021u64, 0xfff2_0000_0000_0022u64);
            let stamp = [5, 9, 3];
            assert_eq!(t.get(a, stamp), (None, None), "nothing kept, nothing let go");
            assert_eq!(t.put(made(a, 0xa0), stamp), (None, false));
            assert_eq!(t.put(made(b, 0xb0), stamp), (None, false));
            assert_eq!(t.get(a, stamp).0.map(|m| (m.key, m.wrap_id)), Some((a, 0xa0)));
            assert_eq!(t.get(b, stamp).0.map(|m| m.key), Some(b));
            for (step, why) in [([6, 9, 3], 0), ([6, 10, 3], 1), ([6, 10, 4], 2)] {
                assert_eq!(t.put(made(a, 0xa0), stamp_before(step, why)), (None, false));
                assert!(t.get(a, stamp_before(step, why)).0.is_some());
                assert_eq!(t.get(a, step), (None, Some(why)), "found past a step of count {why}");
                assert_eq!(t.get(a, step), (None, None), "let go once");
                assert_eq!(t.get(b, step).0, None);
            }
            // Kept at the stamp's step: what was kept before goes with it.
            let now = [6, 10, 4];
            assert_eq!(t.put(made(a, 0xa1), now), (None, false));
            assert_eq!(t.put(made(b, 0xb1), [6, 11, 4]), (Some(1), false));
            assert_eq!(t.get(a, [6, 11, 4]).0, None);
            assert_eq!(t.get(b, [6, 11, 4]).0.map(|m| m.wrap_id), Some(0xb1));
            // Two records of one place: the one that came later has it.
            let now = [6, 11, 4];
            let other = (1u64..).map(|i| 0xfff2_0000_0000_0100 + i).find(|&k| ThreadMade::place(k) == ThreadMade::place(b)).unwrap();
            assert_eq!(t.put(made(other, 0xc0), now), (None, true));
            assert_eq!(t.get(b, now).0, None);
            assert_eq!(t.get(other, now).0.map(|m| m.key), Some(other));
            assert_eq!(t.put(made(other, 0xc1), now), (None, false), "the same record again takes no other's place");
            assert_eq!(
                thread_line(10.0, [400_000, 30, 640, 15, 20]),
                "; kept by thread (VICTORY_HEAP_SYNC_CACHE=thread): 40000 records a frame found; a thread's records let go 3.0 times a frame \
                 for places moved, 64.0 for a wrap or span gone, 1.5 for a view's resource released; 2 records a frame took another's place"
            );
        }

        /// `VICTORY_HEAP_SYNC_TYPED=1` is on only with `=thread2`, by halves
        /// with `VICTORY_METAL_AB=typed`, and what does nothing is said; the
        /// line gives each half's counts over its own frames.
        #[test]
        fn typed_views_are_kept_by_the_switch_and_its_halves_and_the_line_says_them() {
            assert_eq!(typed_rule(false, true, None), (Typed::Off, None));
            assert_eq!(typed_rule(true, true, None), (Typed::On, None));
            assert_eq!(typed_rule(true, true, Some("record")), (Typed::On, None));
            assert_eq!(typed_rule(true, true, Some(" typed ")), (Typed::Halves, None));
            for (on, thread2, ab, said) in [
                (true, false, None, "without VICTORY_HEAP_SYNC_CACHE=thread2"),
                (true, false, Some("typed"), "without VICTORY_HEAP_SYNC_CACHE=thread2"),
                (false, true, Some("typed"), "its switch (VICTORY_HEAP_SYNC_TYPED=1) is off"),
            ] {
                let (mode, why) = typed_rule(on, thread2, ab);
                assert_eq!(mode, Typed::Off);
                assert!(why.is_some_and(|why| why.contains(said)), "{why:?}");
            }
            let halves = [(4, [0, 0, 26_400, 400, 40, 8, 4]), (2, [12_000, 1_200, 0, 200, 20, 4, 2])];
            assert_eq!(
                typed_line(6.0, Typed::Halves, halves),
                "; typed views (VICTORY_HEAP_SYNC_TYPED=1, VICTORY_METAL_AB=typed): A, 4 frames: 0 a frame found kept, 0 made and kept, \
                 6600 made that may be kept and were not; not to be kept: 100 of a shadow copy, 10 cut short by their wrap's end, 2 with no \
                 wrap, 1 refused; B, 2 frames: 6000 a frame found kept, 600 made and kept, 0 made that may be kept and were not; not to be \
                 kept: 100 of a shadow copy, 10 cut short by their wrap's end, 2 with no wrap, 1 refused"
            );
            assert_eq!(
                typed_line(6.0, Typed::Off, halves),
                "; typed views (VICTORY_HEAP_SYNC_TYPED=0): 2000 a frame found kept, 200 made and kept, 4400 made that may be kept and were \
                 not; not to be kept: 100 of a shadow copy, 10 cut short by their wrap's end, 2 with no wrap, 1 refused"
            );
        }

        /// The stamp one step of count `why` before `step`.
        fn stamp_before(mut step: [u64; 3], why: usize) -> [u64; 3] {
            step[why] -= 1;
            step
        }

        #[test]
        fn a_record_kept_is_found_until_its_resource_or_its_wrap_is_released() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            // (The shared table's own test: with `VICTORY_HEAP_SYNC_CACHE=thread` for the process it is not used.)
            if by_threads() {
                println!("SKIPPED a_record_kept_is_found_until_its_resource_or_its_wrap_is_released: VICTORY_HEAP_SYNC_CACHE=thread keeps the records by thread");
                return;
            }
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
            // (The shared table's own test: with `VICTORY_HEAP_SYNC_CACHE=thread` for the process it is not used.)
            if by_thread() {
                println!("SKIPPED a_record_not_looked_at_while_more_wraps_went_than_are_remembered_goes: VICTORY_HEAP_SYNC_CACHE=thread keeps the records by thread");
                return;
            }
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
            // (The shared table's own test: with `VICTORY_HEAP_SYNC_CACHE=thread` for the process it is not used.)
            if by_thread() {
                println!("SKIPPED a_wrap_released_before_a_record_was_made_from_its_successor_does_not_take_it: VICTORY_HEAP_SYNC_CACHE=thread keeps the records by thread");
                return;
            }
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

        /// `VICTORY_HEAP_SYNC_CACHE=thread2`: a wrap that goes takes its own
        /// records with it and no other's; more wraps gone than are
        /// remembered, or a view record spent, take everything; a record
        /// that comes to a place taken takes it, and the count of its wrap's
        /// records follows.
        #[test]
        fn a_threads_records_go_with_their_own_wrap_alone() {
            let mut t = ThreadRing::new();
            let (a, b, c) = (0xfff5_0000_0000_0011u64, 0xfff5_0000_0000_0012u64, 0xfff5_0000_0000_0013u64);
            assert_eq!(t.get(a), None);
            assert_eq!(t.sync(1, Gone::Wraps(vec![]), 10), [0, 0], "nothing kept, nothing let go");
            assert!(!t.put(made(a, 0xa0)));
            assert!(!t.put(made(b, 0xb0)));
            assert!(!t.put(made(c, 0xa0)));
            // Another's wrap goes: nothing of this table's, and no walk.
            assert_eq!(t.sync(1, Gone::Wraps(vec![0xd0, 0xd1]), 12), [0, 0]);
            assert_eq!((t.get(a).map(|m| m.wrap_id), t.get(b).map(|m| m.wrap_id), t.get(c).map(|m| m.wrap_id)), (Some(0xa0), Some(0xb0), Some(0xa0)));
            // Its own: both its records, and the other wrap's stays.
            assert_eq!(t.sync(1, Gone::Wraps(vec![0xd2, 0xa0]), 14), [0, 2]);
            assert_eq!((t.get(a), t.get(c), t.get(b).map(|m| m.key)), (None, None, Some(b)));
            assert_eq!(t.sync(1, Gone::Wraps(vec![0xa0]), 15), [0, 0], "gone already");
            // Kept again from the wrap that came.
            assert!(!t.put(made(a, 0xa1)));
            assert_eq!(t.get(a).map(|m| m.wrap_id), Some(0xa1));
            // Two records of one place: the later has it, and the first's wrap has no record here any more.
            let other = (1u64..).map(|i| 0xfff5_0001_0000_0000 + i).find(|&k| ThreadRing::place(k) == ThreadRing::place(b)).unwrap();
            assert!(t.put(made(other, 0xc0)));
            assert_eq!((t.get(b), t.get(other).map(|m| m.key)), (None, Some(other)));
            assert_eq!(t.sync(1, Gone::Wraps(vec![0xb0]), 16), [0, 0], "no record of the wrap is left to walk for");
            assert!(!t.put(made(other, 0xc0)), "the same record again takes no other's place");
            // More gone than are remembered: everything.
            assert_eq!(t.sync(1, Gone::TooMany, 400), [1, 0]);
            assert_eq!((t.get(a), t.get(other)), (None, None));
            assert_eq!(t.sync(1, Gone::TooMany, 800), [0, 0], "nothing was kept");
            // A view record spent: everything.
            assert!(!t.put(made(a, 0xa1)));
            assert_eq!(t.sync(2, Gone::Wraps(vec![]), 800), [1, 0]);
            assert_eq!(t.get(a), None);
            assert_eq!(
                thread2_line(10.0, [400_000, 5, 640, 30, 20]),
                "; kept by thread (VICTORY_HEAP_SYNC_CACHE=thread2): 40000 records a frame found; a thread let all its records go 0.50 times a frame \
                 (a view's resource released, or more wraps gone than are remembered); 64 records a frame went with their wrap in 3.0 walks; \
                 2 records a frame took another's place"
            );
        }

        #[test]
        fn a_delayed_insert_cannot_restore_a_released_wrap_or_erase_its_successor() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            let mut t = ThreadRing::new();
            let mut stale = 0;
            let key = 0xffec_0000_0000_0101;
            let old = made(key, 0xffec_0000_0000_0201);
            let other = made(key + 1, old.wrap_id + 1);
            let since = let_go();
            wrap_gone(old.wrap_id);
            assert_eq!(t.put_current(old, 0), None);
            assert_eq!(t.put_current(Made { typed: true, ..old }, since), None);
            assert!(t.get(key).is_none() && t.of_wrap.is_empty());

            // An intervening release of a different wrap is harmless.
            assert_eq!(t.put_current(other, 0), Some(false));
            assert_eq!(t.get(other.key).unwrap().seq, t.seen);
            let successor = made(key, old.wrap_id);
            assert_eq!(t.put_current(successor, 0), Some(false));
            assert_eq!(t.put_current(old, 0), None);
            assert_eq!(t.get(key).unwrap().wrap_id, successor.wrap_id);
            assert_eq!(t.of_wrap[&successor.wrap_id], 1);

            wrap_gone(other.wrap_id);
            t.sync_now(Some((key, &mut stale)));
            assert_eq!(stale, 0);
            assert!(t.get(other.key).is_none());
            wrap_gone(successor.wrap_id);
            t.sync_now(Some((key, &mut stale)));
            assert_eq!(stale, 1);
            assert!(t.get(key).is_none());
            t.sync_now(Some((key, &mut stale)));
            assert_eq!(stale, 1);
            assert!(t.of_wrap.is_empty());

            let aged = made(key, other.wrap_id + 2);
            for id in 0..=RELEASED as u64 {
                wrap_gone(0xffec_0000_0100_0000 + id);
            }
            assert_eq!(t.put_current(aged, 0), None);
            assert!(t.get(key).is_none());
        }

        #[test]
        fn record_retirements_match_full_keys_and_preserve_wrap_counts() {
            let mut t = ThreadRing::new();
            let mut recent = [0u64; RELEASED];
            let first = RELEASED as u64 - 2;
            t.sync(first, Gone::Wraps(Vec::new()), 0);
            // Same title index, different generations. Two owners of the
            // same span. A previous occupant of a colliding index.
            let a = (7u64 << 32) | 17;
            let new_a = (8u64 << 32) | 17;
            let b = (3u64 << 32) | 19;
            let c = (9u64 << 32) | 21;
            let mut used = [a, new_a, b, c].map(ThreadRing::place);
            used.sort_unstable();
            assert!(used.windows(2).all(|p| p[0] != p[1]));
            let other = (c + 1..).find(|&k| ThreadRing::place(k) == ThreadRing::place(c)).unwrap();
            t.put(made(a, 11));
            t.put(made(new_a, 12));
            t.put(made(b, 11));
            t.put(made(c, 11));
            assert!(t.put(made(other, 12)));
            for (i, key) in [a, c, a, b + 1].into_iter().enumerate() {
                recent[(first as usize + i) % RELEASED] = key;
            }
            let now = first + 4;
            t.retire_keys(&recent, now);
            assert_eq!(t.sync(now, Gone::Wraps(Vec::new()), 0), [0, 0]);
            assert_eq!(t.get(a), None);
            assert_eq!(t.get(c), None);
            assert_eq!(t.get(other).unwrap().wrap_id, 12);
            assert_eq!(t.get(new_a).unwrap().wrap_id, 12);
            assert_eq!(t.get(b).unwrap().wrap_id, 11);
            assert_eq!(t.of_wrap[&11], 1);
            assert_eq!(t.of_wrap[&12], 2);
            // Removing b by its wrap must leave new_a and other alone.
            assert_eq!(t.sync(now, Gone::Wraps(vec![11]), 1), [0, 1]);
            assert_eq!(t.get(b), None);
            assert_eq!(t.sync(now, Gone::Wraps(vec![12]), 2), [0, 2]);
            assert!(t.of_wrap.is_empty());
        }

        #[test]
        fn record_retirements_sweeps_and_missing_history_clear_everything() {
            let mut t = ThreadRing::new();
            let mut recent = [17u64; RELEASED];
            let mut from = 9;
            t.sync(from, Gone::Wraps(Vec::new()), 1);
            t.put(made(17, 2));
            t.put(made(19, 5));
            // Exactly the last RELEASED entries are still available.
            let now = from + RELEASED as u64;
            t.retire_keys(&recent, now);
            assert_eq!(t.sync(now, Gone::Wraps(Vec::new()), 1), [0, 0]);
            assert_eq!(t.get(17), None);
            assert!(t.get(19).is_some());
            assert_eq!(t.of_wrap.len(), 1);
            assert!(!t.of_wrap.contains_key(&2));
            from = now;
            for n in [RELEASED + 1, 3] {
                t.put(made(17, 2));
                t.put(made(19, 5));
                if n == 3 {
                    recent[(from as usize + 1) % RELEASED] = 0;
                }
                let until = from + n as u64;
                t.retire_keys(&recent, until);
                assert_eq!(t.forgotten, from);
                assert_eq!(t.sync(until, Gone::Wraps(Vec::new()), 1), [1, 0]);
                assert_eq!((t.get(17), t.get(19)), (None, None));
                assert!(t.of_wrap.is_empty());
                from = until;
            }
        }

        #[test]
        fn record_retirements_match_a_reference_table_under_collisions() {
            let mut t = ThreadRing::new();
            let mut keep = vec![None; RING_SLOTS];
            let mut recent = [0u64; RELEASED];
            let mut seq = 1;
            let mut state = 0xABCD_3589_u64;
            let mut rand = || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                state ^ (state >> 32)
            };
            t.sync(seq, Gone::Wraps(Vec::new()), 0);
            for turn in 0..64 {
                let mut seen = Vec::new();
                for _ in 0..768 {
                    let key = rand().max(1);
                    let wrap = 1 + (rand() % 173);
                    let at = ThreadRing::place(key);
                    assert_eq!(t.put(made(key, wrap)), keep[at].is_some_and(|(old, _)| old != key));
                    keep[at] = Some((key, wrap));
                    seen.push(key);
                }
                for _ in 0..(1 + rand() as usize % RELEASED) {
                    let key = seen[rand() as usize % seen.len()];
                    recent[seq as usize % RELEASED] = key;
                    seq += 1;
                    let prev = &mut keep[ThreadRing::place(key)];
                    if prev.is_some_and(|(old, _)| old == key) {
                        *prev = None;
                    }
                }
                t.retire_keys(&recent, seq);
                let gone = 1 + (rand() % 173);
                let mut removed = 0;
                let mut counts = std::collections::HashMap::with_hasher(crate::fast_keys::Keys);
                for slot in &mut keep {
                    if let Some((_, wrap)) = *slot {
                        if wrap == gone {
                            *slot = None;
                            removed += 1;
                        } else {
                            *counts.entry(wrap).or_insert(0) += 1;
                        }
                    }
                }
                assert_eq!(t.sync(seq, Gone::Wraps(vec![gone]), turn + 1), [0, removed]);
                assert_eq!(t.of_wrap, counts);
                for (i, slot) in keep.iter().enumerate() {
                    assert_eq!(t.wraps[i], slot.map_or(0, |(_, wrap)| wrap));
                    if let Some((key, wrap)) = slot {
                        assert_eq!(t.get(*key).map(|r| r.wrap_id), Some(*wrap));
                    }
                }
            }
        }

        #[test]
        fn a_burst_of_wrap_releases_matches_the_linear_scan() {
            let mut t = ThreadRing::new();
            t.sync(1, Gone::Wraps(Vec::new()), 0);
            // Two records per released ID. Interleave surviving IDs to
            // exercise misses inside the sorted range as well as outside it.
            let mut free = vec![true; RING_SLOTS];
            let keys: Vec<_> = (1u64..)
                .filter(|&k| std::mem::take(&mut free[ThreadRing::place(k)]))
                .take(3 * RELEASED)
                .collect();
            let other = (keys[0] + 1..).find(|&k| ThreadRing::place(k) == ThreadRing::place(keys[0])).unwrap();
            for count in [0, 1, 16, 17, RELEASED] {
                t.clear();
                for (i, &key) in keys.iter().enumerate() {
                    let id = 2 * (i % RELEASED) as u64 + 1 + u64::from(i >= 2 * RELEASED);
                    t.put(made(key, id));
                }
                let ids: Vec<_> = (0..count).rev().map(|i| 2 * i as u64 + 1).collect();
                let mut expected = t.wraps.clone();
                let mut counts = t.of_wrap.clone();
                let ours: Vec<_> = ids.iter().copied().filter(|id| counts.remove(id).is_some()).collect();
                let mut removed = 0u64;
                for id in &mut expected {
                    if *id != 0 && ours.contains(id) {
                        *id = 0;
                        removed += 1;
                    }
                }
                assert_eq!(removed, 2 * count as u64);
                let now = t.seen + count as u64;
                assert_eq!(t.sync(1, Gone::Wraps(ids.clone()), now), [0, removed]);
                assert_eq!(t.wraps, expected);
                assert_eq!(t.of_wrap, counts);
                assert_eq!(t.get(keys[0]).is_some(), count == 0);

                // Reuse the exact slot, then repeat the releases. The new
                // record must survive and the old one must never reappear.
                assert_eq!(t.put(made(other, u64::MAX)), count == 0);
                assert_eq!(t.sync(1, Gone::Wraps(ids), now + count as u64), [0, 0]);
                assert_eq!(t.get(keys[0]), None);
                assert_eq!(t.get(other).map(|m| m.wrap_id), Some(u64::MAX));
            }
        }

        /// `=thread2` by the ring itself: a record this thread keeps is found
        /// while other wraps are released, goes when its own is, and goes
        /// when more are released than the ring remembers.
        #[test]
        fn a_threads_records_follow_the_ring_of_wraps_released() {
            let _alone = RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            if checking() || by_thread() {
                println!("SKIPPED a_threads_records_follow_the_ring_of_wraps_released: another mode of VICTORY_HEAP_SYNC_CACHE is on for the process");
                return;
            }
            // (A thread of its own: the table is the thread's.)
            std::thread::spawn(|| {
                TEST_THREAD2.store(true, Ordering::Relaxed);
                let (a, b) = (0xfff6_0000_0000_0011u64, 0xfff6_0000_0000_0012u64);
                let (wrap_a, wrap_b) = (0xfff6_0000_0000_00a0u64, 0xfff6_0000_0000_00b0u64);
                let mut stale = 0;
                put(made(a, wrap_a));
                put(made(b, wrap_b));
                wrap_gone(0xfff6_0000_0000_00c0);
                assert!(get(a, &mut stale).is_some() && get(b, &mut stale).is_some());
                wrap_gone(wrap_a);
                assert_eq!((get(a, &mut stale), get(b, &mut stale).map(|m| m.key)), (None, Some(b)));
                for i in 0..=RELEASED as u64 {
                    wrap_gone(0xfff6_0000_0001_0000 + i);
                }
                assert_eq!(get(b, &mut stale), None, "more wraps went than are remembered");
                TEST_THREAD2.store(false, Ordering::Relaxed);
            })
            .join()
            .unwrap();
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

/// mac (`VICTORY_HEAP_TABLES_LAZY=1`, off by default): a twin's numbers by
/// slot come from memory the system hands out zeroed ([`slot_table`]).
fn tables_lazy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_TABLES_LAZY"))
}

/// `len` numbers by slot, all zero. `lazy`: from memory the system hands out
/// zeroed, where a page takes memory once something touches it; else every
/// one is written here, and all of them take memory, those of the slots the
/// title never uses too. From WinMac #571 (b5d43606, by dartersfloss,
/// crates/winmac-gpu/src/descriptor/metal.rs `zeroed_slots`,
/// GPL-3.0-or-later), where it is so without a switch.
fn slot_table(len: usize, lazy: bool) -> Box<[AtomicU64]> {
    if !lazy {
        return (0..len).map(|_| AtomicU64::new(0)).collect();
    }
    const { assert!(align_of::<AtomicU64>() == align_of::<u64>() && size_of::<AtomicU64>() == size_of::<u64>()) };
    let words = Box::into_raw(vec![0u64; len].into_boxed_slice());
    // SAFETY: ours alone; an `AtomicU64` has the bit validity of a `u64`, and
    // (checked above) its size and alignment, so the box is freed as it was made.
    unsafe { Box::from_raw(words as *mut [AtomicU64]) }
}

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
        let lazy = tables_lazy();
        let by_slot = || slot_table(count as usize, lazy);
        let keys = by_slot();
        let slot_wraps = by_slot();
        let slot_nulls = by_slot();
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
            slot_tex_root: (!sampler && crate::metal::barrier_stats::wave_dry()).then(by_slot),
            put_off: Mutex::new(Vec::new()),
            draining: Mutex::new(()),
            late_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            late_missed: AtomicU64::new(0),
            slot_mip_idents: if sampler || !crate::mips::on() { Box::default() } else { by_slot() },
        };
        if lazy && count > 0 {
            // (The keys are read for every slot at the first scan.)
            let tables = 2 + u64::from(heap.slot_tex_root.is_some()) + u64::from(!heap.slot_mip_idents.is_empty());
            let most_kib = u64::from(count) * 8 * tables >> 10;
            tracing::info!(slots = count, sampler, most_kib, "VICTORY_HEAP_TABLES_LAZY=1: a heap's numbers by slot take memory where a slot is used");
        }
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

    /// Log only ([`crate::lamp_log`]): the GPU address slot `index` names
    /// now, read without its lock (a slot being written while a list that
    /// binds it is recorded is the title's race).
    pub(crate) fn gpu_at(&self, index: u32) -> Option<u64> {
        // SAFETY: inside the entries, which live as long as the heap.
        (index < self.count).then(|| unsafe { std::ptr::addr_of!((*self.entries.add(index as usize)).gpu).read_volatile() })
    }

    /// What slot `index` holds now, for a test with no thread writing it.
    #[cfg(test)]
    pub(crate) fn entry_at(&self, index: u32) -> Entry {
        assert!(index < self.count);
        // SAFETY: inside the entries.
        unsafe { self.entries.add(index as usize).read() }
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

    /// Recheck slots after a wrap arrives or a slot is newly forgotten.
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

    /// Return the existing GPU view only for a completely mirrored slot
    /// with this generation. Never force the mirror or wait on its writer.
    /// Only an existing, current GPU view. No creation or descriptor lookup.
    pub(crate) fn glass_slot(&self, index: u32) -> Option<u64> {
        if self.sampler || index >= self.count { return None; }
        let key = self.keys[index as usize].load(Ordering::Acquire);
        self.settled_view(index, key)
    }

    /// Return a current, settled mirror for the expected title descriptor generation.
    pub(crate) fn settled_view(&self, index: u32, key: u64) -> Option<u64> {
        if self.sampler || index >= self.count || matches!(key, 0 | FORGOTTEN_KEY) {
            return None;
        }
        let i = index as usize;
        let _building = crate::metal::memory::BUILDING.try_read().ok()?;
        let _slot = self.slot_locks[(i >> 8) & (SLOT_LOCKS - 1)].try_lock().ok()?;
        if self.keys[i].load(Ordering::Acquire) != key
            || self.late_bits[i >> 6].load(Ordering::Acquire) & (1u64 << (i & 63)) != 0
        {
            return None;
        }
        // SAFETY: in bounds, with the entry's stripe and resource read guard
        // held, late writes excluded. No pointer escapes these guards.
        let view = unsafe { std::ptr::addr_of!((*self.entries.add(i)).view).read_volatile() };
        (view != 0).then_some(view)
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
            // A grouped transition may be the only visible handover to a
            // bindless lamp reader. On the first writable depth view, make
            // the plane before recording that transition, even if another
            // thread currently holds BUILDING. Subsequent views can wait.
            if format::has_depth(t.format) && t.twin_newer().is_none() {
                return Err(crate::put_off::After::Texture);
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
        // (Only with `VICTORY_HEAP_SYNC_STATS=1`: two exchanges a sampled slot.)
        let sampling = stats::detail();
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
                if sampling && !clears && stats::recent_sampled(key) {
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
        // mac (`VICTORY_SLOT_COUNT_LOCAL=1`): what this thread counts below is poured out when this sync ends.
        let _poured = count_local().then_some(CountsPoured);
        // mac (`VICTORY_HEAP_SYNC_CACHE=1`, `made`): a slot whose view record
        // was made before and kept is written from that; asked, found, and
        // found no longer good (its wrap released), counted for the line.
        let keeping = self.keeps_made();
        // mac (`VICTORY_SLOT_NULLS`): what this sync does of empty references, asked once for all its slots.
        let nulls_now = nulls::now();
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
                    // mac (`VICTORY_SLOT_NULLS`): an empty reference, from what its record gave once.
                    let empty = self.empty_reference(&mut stripe, idx, key, i, generation, &mut kinds, nulls_now);
                    // (One written so, or that the check compares, is not made from what is kept.)
                    let keeping = keeping && matches!(empty, Empty::No);
                    // mac: every 64th asking of a thread is timed (log only).
                    let timer = if keeping { stats::kind_timer() } else { None };
                    let kept = if keeping {
                        asked += 1;
                        made::get(key, &mut stale)
                    } else {
                        None
                    };
                    let (d, n) = match kept {
                        _ if let Empty::Written(written) = empty => written,
                        Some(kept) if !made::checking() => {
                            found += 1;
                            let written = self.write_kept_in_stripe(&mut stripe, idx, key, &kept, &mut kinds);
                            if let Some(started) = timer {
                                stats::kept_timed(started);
                            }
                            written
                        }
                        kept => {
                            // mac (`VICTORY_HEAP_SYNC_CACHE_CHECK=1`): found kept, made the usual way and compared.
                            if let Some(kept) = kept {
                                found += 1;
                                made::expect(kept);
                            }
                            let view = view_at(i, generation);
                            let written = self.write_view_in_stripe(&mut stripe, idx, key, view, &mut kinds);
                            made::all_made();
                            nulls::all_made(nulls_now);
                            written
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
                        // mac (`VICTORY_SLOT_NULLS`): an empty reference, from what its record gave once.
                        let empty = self.empty_reference(&mut stripe, idx, key, i, generation, &mut kinds, nulls_now);
                        if let Empty::Written((drop_item, use_item)) = empty {
                            if let Some(d) = drop_item {
                                drops.push(d);
                            }
                            if let Some(u) = use_item {
                                noted.push(u);
                            }
                            continue;
                        }
                        // (One the check compares is made the usual way, not from what is kept.)
                        if keeping && !matches!(empty, Empty::Checked) {
                            asked += 1;
                            // mac: every 64th asking of a thread is timed (log only).
                            let timer = stats::kind_timer();
                            if let Some(kept) = made::get(key, &mut stale).filter(|kept| {
                                // mac (`VICTORY_HEAP_SYNC_CACHE_CHECK=1`): found kept, made the usual way below and compared.
                                let check = made::checking();
                                if check {
                                    found += 1;
                                    made::expect(*kept);
                                }
                                !check
                            }) {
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
                made::all_made();
                nulls::all_made(nulls_now);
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
        self.set_with_hold(index, entry, late, || old.cloned());
    }

    // A remake can transfer the displaced texture directly to its late
    // entry. Other writers keep their own hold through the stripe unlock.
    #[inline]
    fn set_with_hold(
        &self,
        index: u32,
        entry: Entry,
        late: bool,
        hold: impl FnOnce() -> Option<Arc<crate::metal::texture::MetalTexture>>,
    ) {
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
        LATE.lock().unwrap_or_else(|e| e.into_inner()).push(Late { heap: me, index, turn, _old: hold() });
        LATE_WRITES.fetch_add(1, Ordering::Relaxed);
    }

    /// `VICTORY_MIPS_ON_CARD`, [`remake_mip`]: slot `index`, if it is still made
    /// from record `key`, takes the entry of `view` (a view of a mip handle
    /// whose texture changed) late: written by the GPU after the uploads
    /// recorded before the next [`take_late`]. The slot holds the new texture
    /// from here; the old one is held by the late entry until the GPU has run
    /// it. False: the slot was written since.
    fn remake(
        &self,
        stripe: &mut SlotTextures<Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        view: &View,
    ) -> bool {
        if index >= self.count {
            return false;
        }
        let i = index as usize;
        let bit = 1u64 << (i & 63);
        if self.keys[i].load(Ordering::Acquire) != key {
            return false;
        }
        let mut meta = SlotMeta::default();
        let entry = entry_at(view, self.sampler, &mut meta, Some((self, stripe, index)));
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
        self.set_with_hold(index, entry, true, || old);
        if let Some(s) = self.slot_mip_idents.get(i) {
            s.store(ident, Ordering::Relaxed);
        }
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
        // mac (`VICTORY_TYPED_VIEW_SWEEP`): how many times records were let go so far, read before a typed
        // view is looked up: a record kept after a sweep has begun since would outlive the view it names.
        let let_go = if keeping && typed_sweep::gives_back() { made::let_go() } else { 0 };
        // `VICTORY_MIPS_ON_CARD`: a view of a mip handle is noted before its
        // entry is made, under the stripe's lock: an exchange of the handle's
        // texture that runs meanwhile finds the slot and writes it again when
        // this is done ([`remake_mip`]).
        let heap = self as *const MetalHeap as usize;
        let preview = if let Some(View::Placed(unordered, resource, desc)) = view.as_deref()
            && resource[0] != 1
            && crate::mips::is_handle(u64::from(desc[11]) << 32)
        {
            let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::metal::mipcard::slot_made(handle, heap, index, key, *unordered, resource, desc).then_some(handle)
        } else {
            None
        };
        let entry = match view.as_deref() {
            Some(v) => entry_at(v, self.sampler, &mut meta, Some((self, stripe, index))),
            None => unwritten(self.sampler),
        };
        #[cfg(test)]
        {
            let mut hook = AT_ENTRY.lock().unwrap_or_else(|e| e.into_inner());
            if hook.as_ref().is_some_and(|h| h.0 == std::thread::current().id())
                && let Some((_, call)) = hook.take()
            {
                drop(hook);
                call();
            }
        }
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
            words[0] |= meta.picture_mark(v);
        }
        let stride = if self.strides.is_some() {
            view.as_deref().map_or(0, |v| super::host::view_stride(v) | super::host::view_kind(v))
        } else {
            0
        };
        let has_view = view.is_some();
        let words_made = timer.map(|_| std::time::Instant::now());
        if keeping {
            // mac (`VICTORY_HEAP_SYNC_CACHE_CHECK=1`; one load without it): against what was found kept.
            made::check(key, &entry, &words, stride);
        }
        let mut kept_now = false;
        if keeping
            && has_view
            && let Some(named) = meta.named
            && meta.wrap_id != 0
            && meta.missed_va == 0
            && meta.texture.is_none()
            && meta.depth.is_none()
            && meta.texback.is_none()
        {
            let typed = meta.typed != made::typed::NO;
            let made = made::Made {
                key,
                seq: released,
                entry,
                words,
                stride,
                wrap_id: meta.wrap_id,
                null_view: meta.null_view,
                wrap_handle: meta.wrap_handle,
                named,
                kind: meta.kind,
                typed,
            };
            kept_now = made::put_since(made, if typed { let_go } else { 0 });
        } else if keeping && has_view && meta.unkept != 0 {
            // mac (log only): why a buffer view is not kept.
            crate::metal::upload_stats::add_unkept(meta.unkept);
        }
        if keeping && meta.typed != made::typed::NO {
            // mac (log only): what the typed views are made from, with `VICTORY_HEAP_SYNC_TYPED=1` or not.
            made::typed_made(meta.typed, kept_now);
        }
        let kind = meta.kind;
        let preview = preview.filter(|_| meta.mip && !meta.mip_null && meta.texture.is_some());
        let slot = MadeSlot { entry, meta, words, stride, has_view, epoch_before };
        // mac (`VICTORY_SLOT_NULLS=check`; one load without it): against what was kept of the record.
        if nulls::mode() == nulls::Mode::Check {
            nulls::check(key, &slot);
        }
        let written = self.write_made_in_stripe(stripe, index, key, view, slot, kinds);
        if let Some(handle) = preview
            && let Some(t) = stripe.get(&index)
            && t.card && !t.target && entry.view == t.resource_id
        {
            crate::metal::mipcard::preview_bound(handle, heap, index, key, t);
        }
        if let (Some(started), Some(entry_made), Some(words_made)) = (timer, entry_made, words_made) {
            crate::metal::upload_stats::kind_timed(started, kind);
            crate::metal::upload_stats::parts_timed(entry_made - started, words_made - entry_made, words_made.elapsed());
        }
        written
    }

    /// mac (`VICTORY_SLOT_NULLS`, [`nulls`]): slot `index` of record `key`
    /// (words `i`, `generation`), if they name an empty reference, from what
    /// such a record gave once, while holding `BUILDING.read()` and its
    /// stripe lock: written so ([`Empty::Written`], with what
    /// [`Self::write_made_in_stripe`] gives back); with `=check` worked out
    /// and left for the usual way to make and compare ([`Empty::Checked`]).
    /// [`Empty::No`]: the usual way makes it. `now`: what this sync does of them.
    #[allow(clippy::too_many_arguments)]
    fn empty_reference(
        &self,
        stripe: &mut SlotTextures<Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        i: u32,
        generation: u32,
        kinds: &mut [u64; crate::metal::upload_stats::kind::COUNT],
        now: nulls::Now,
    ) -> Empty {
        if now == nulls::Now::Off || self.sampler {
            return Empty::No;
        }
        let Some((slot, from)) = nulls::slot(i, generation, self.memory.is_some(), self.strides.is_some()) else {
            return Empty::No;
        };
        if now == nulls::Now::Check {
            nulls::expect(key, slot);
            return Empty::Checked;
        }
        nulls::made(from);
        Empty::Written(self.write_made_in_stripe(stripe, index, key, None, slot, kinds))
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
        // The wrap is pinned for the segment being recorded, as the lookup of the slot's first making
        // pinned it for that one (`memory::translate`): what is kept asks no lookup, and without the pin
        // a segment whose slot came from here did not hold the wrap it names; released by the title
        // before the GPU was past that segment, the wrap was buried without waiting for it.
        if kept.wrap_handle != 0 && crate::metal::memory::pin(kept.wrap_handle) {
            made::pinned();
        }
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
        // mac (`VICTORY_TYPED_VIEW_SWEEP=hold`; one load without it): against the views kept aside.
        typed_sweep::slot_takes(entry.view);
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
            && match (stripe.get(&index), view.as_deref()) {
                (Some(old), Some(View::Placed(false, resource, _)))
                    if crate::metal::mipcard::same_mip_shape(old, resource) => {
                    meta.texture = Some(old.clone());
                    true
                }
                _ => false,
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
            let mut slots = h.forgotten.lock().unwrap_or_else(|e| e.into_inner());
            slots.extend_from_slice(&added);
            // Removing a wrap does not advance wrap_epoch. Invalidate the
            // last check while holding the list lock (ZverDVD 0.5.0, 2e45be10).
            h.forgotten_epoch.store(u64::MAX, Ordering::Release);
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

/// A single live heap pin per mip drain. Reuse the common heap even for
/// handles that each have just one slot. Never retain a failed lookup.
#[derive(Default)]
pub(crate) struct MipBatch {
    heap: Option<Arc<MetalHeap>>,
}

impl MipBatch {
    fn live(&mut self, addr: usize) -> Option<&MetalHeap> {
        if self.heap.as_ref().is_none_or(|h| Arc::as_ptr(h) as usize != addr) {
            let next = {
                let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                live.as_ref()?.get(&addr)?.upgrade()?
            };
            // The previous heap's destructor also needs LIVE.
            self.heap = Some(next);
        }
        self.heap.as_deref()
    }
}

/// Process the slots of one exchange in their snapshot order. Share
/// BUILDING and a single stripe lock only across short, consecutive runs.
/// Every slot still validates its own record key under that lock and
/// resolves its own view. Never cache a null, alternate or writable view.
pub(crate) fn remake_mip<S>(
    batch: &mut MipBatch,
    mut slots: &[((usize, u32), S)],
    stale: &mut Vec<((usize, u32), u64)>,
    parts: impl Fn(&S) -> (u64, bool, &[u32; 14], &[u32; 16]),
) -> u64 {
    let stripe_id = |index: u32| (index as usize >> 8) & (SLOT_LOCKS - 1);
    let mut remade = 0;
    while let Some(&((addr, index), _)) = slots.first() {
        let sid = stripe_id(index);
        let mut n = 1;
        while n < slots.len().min(8) {
            let (heap, next) = slots[n].0;
            if heap != addr || stripe_id(next) != sid {
                break;
            }
            n += 1;
        }
        let (run, tail) = slots.split_at(n);
        slots = tail;
        let Some(heap) = batch.live(addr) else {
            stale.extend(run.iter().map(|(at, slot)| (*at, parts(slot).0)));
            continue;
        };
        let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
        let mut stripe = heap.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
        for (at, slot) in run {
            let (key, unordered, resource, desc) = parts(slot);
            if heap.remake(&mut stripe, at.1, key, &View::Placed(unordered, *resource, *desc)) {
                remade += 1;
            } else {
                stale.push((*at, key));
            }
        }
    }
    remade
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

// Keep the first pending descriptor in the slot. The common single
// write then needs no vector allocation under LATE_SLOTS. Only
// overlapping writes grow a list, still in the order they were made.
#[derive(Default, Debug)]
enum WaitingEntries {
    #[default]
    Empty,
    One(Waiting),
    Many(Vec<Waiting>),
}

impl WaitingEntries {
    fn push(&mut self, next: Waiting) {
        match self {
            Self::Empty => *self = Self::One(next),
            Self::One(previous) => {
                let mut entries = Vec::with_capacity(4);
                entries.push(*previous);
                entries.push(next);
                *self = Self::Many(entries);
            }
            Self::Many(entries) => entries.push(next),
        }
    }

    fn remove_turn(&mut self, turn: u64) {
        match self {
            Self::One(w) if w.turn == turn => *self = Self::Empty,
            Self::Many(entries) => entries.retain(|w| w.turn != turn),
            _ => {}
        }
    }
}

impl std::ops::Deref for WaitingEntries {
    type Target = [Waiting];

    fn deref(&self) -> &[Waiting] {
        match self {
            Self::Empty => &[],
            Self::One(w) => std::slice::from_ref(w),
            Self::Many(entries) => entries,
        }
    }
}

impl std::ops::DerefMut for WaitingEntries {
    fn deref_mut(&mut self) -> &mut [Waiting] {
        match self {
            Self::Empty => &mut [],
            Self::One(w) => std::slice::from_mut(w),
            Self::Many(entries) => entries,
        }
    }
}

/// What a slot waits for.
#[derive(Default, Debug)]
struct SlotWaits {
    /// The entries the GPU has yet to write, oldest first.
    waiting: WaitingEntries,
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
pub(crate) struct Published(HeldEntries);

// One live heap can cover the whole submission. Keep the original queue
// with all its turns and displaced textures, and one strong heap hold.
enum HeldEntries {
    One(Vec<Late>, Arc<MetalHeap>),
    Mixed(Vec<(Arc<MetalHeap>, Late)>),
}

impl Drop for Published {
    fn drop(&mut self) {
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        match &self.0 {
            HeldEntries::One(entries, h) => {
                for late in entries {
                    written(&mut slots, late, Some(h));
                }
            }
            HeldEntries::Mixed(entries) => {
                for (h, late) in entries {
                    written(&mut slots, late, Some(h));
                }
            }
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
    waits.waiting.remove_turn(late.turn);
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

// A submission can rewrite many entries of the same heap. While LIVE
// is locked, take one strong hold per heap. A failed Weak upgrade cannot
// begin succeeding again while the map cannot replace that weak pointer.
fn late_heaps(late: &[Late], live: Option<&HashMap<usize, Weak<MetalHeap>>>) -> HashMap<usize, Arc<MetalHeap>> {
    let mut heaps = HashMap::new();
    let Some(live) = live else { return heaps };
    let mut previous = None;
    for l in late {
        if previous == Some(l.heap) {
            continue;
        }
        previous = Some(l.heap);
        if let std::collections::hash_map::Entry::Vacant(v) = heaps.entry(l.heap)
            && let Some(h) = live.get(&l.heap).and_then(Weak::upgrade)
        {
            v.insert(h);
        }
    }
    heaps
}

// One sorted traversal is enough. A stable sort in reverse queue order
// keeps the newest entry of each slot first, even if a turn wrapped.
// The original list still holds every reference through completion.
fn latest_late_slots(late: &[Late], live: impl Fn(usize) -> bool) -> (Vec<&Late>, bool) {
    let mut last = Vec::with_capacity(late.len());
    last.extend(late.iter().rev().filter(|l| live(l.heap)));
    // Measure before deduplication. Several writes to one live slot
    // are fine, but a dead heap alongside one live heap is not.
    let all_live = last.len() == late.len();
    last.sort_by_key(|l| (l.heap, l.index));
    last.dedup_by_key(|l| (l.heap, l.index));
    (last, all_live)
}

/// Records into `stream`, after the uploads it holds, the GPU's writes of
/// the late entries: each slot's last. The staging memory to keep until the
/// GPU ran it, and what to hand to [`late_queued`] once the stream is
/// queued. One at a time, from here until then (`crate::metal::queue`): two
/// streams' entries for a slot are written in the order they were made.
///
/// From the WinMac port (GPL-3.0).
pub(crate) fn take_late(stream: &mut crate::metal::Stream) -> (Option<crate::metal::texture::Staging>, Taken) {
    take_late_with(stream, crate::metal::texture::stage)
}

fn take_late_with(
    stream: &mut crate::metal::Stream,
    stage: impl FnOnce(usize) -> Option<(Handle, *mut u8, crate::metal::texture::Staging)>,
) -> (Option<crate::metal::texture::Staging>, Taken) {
    let (late, heaps) = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let late = std::mem::take(&mut *LATE.lock().unwrap_or_else(|e| e.into_inner()));
        let heaps = late_heaps(&late, live.as_ref());
        (late, heaps)
    };
    let taken = Taken(late.len() as u64);
    if late.is_empty() {
        return (None, taken);
    }
    // Each slot's last, in slot order.
    let only = if heaps.len() == 1 { heaps.keys().next().copied() } else { None };
    let (last, all_live) = latest_late_slots(&late, |heap| only.map_or_else(|| heaps.contains_key(&heap), |h| h == heap));
    let size = size_of::<Entry>();
    let staged = if last.is_empty() {
        None
    } else {
        let bytes = last.len() * size;
        stage(bytes).or_else(|| crate::metal::texture::spare_for_late(bytes))
    };
    let mut runs: Vec<(usize, u32, usize, u32)> = Vec::new();
    let shared = only.filter(|_| all_live).map(|id| Arc::clone(&heaps[&id]));
    let mut kept = Vec::with_capacity(if shared.is_some() { 0 } else { late.len() });
    let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, at, _)) = &staged {
        for (k, l) in last.iter().enumerate() {
            let (heap, index, turn) = (l.heap, l.index, l.turn);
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
    let records = if let Some(h) = shared {
        HeldEntries::One(late, h)
    } else {
        for l in late {
            match heaps.get(&l.heap) {
                Some(h) => kept.push((h.clone(), l)),
                None => written(&mut slots, &l, None),
            }
        }
        HeldEntries::Mixed(kept)
    };
    drop(slots);
    // Without staging memory the CPU writes them, as this goes ([`written`]).
    let published = Published(records);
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
    entry_at(view, sampler, meta, None)
}

type PreviousSlot<'a> = (&'a MetalHeap, &'a SlotTextures<Arc<crate::metal::texture::MetalTexture>>, u32);

fn entry_at(view: &View, sampler: bool, meta: &mut SlotMeta, previous: Option<PreviousSlot<'_>>) -> Entry {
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
                let (shown, ident, stood) = crate::metal::mipcard::shown_in_slot(address, mip_keep_on(), srv, |ident| {
                    // Both indices are local to this stripe. A UAV and an
                    // incomplete slot with no stand-in always have id zero.
                    let (heap, stripe, index) = previous?;
                    let prior = heap.slot_mip_idents.get(index as usize)?.load(Ordering::Relaxed);
                    if prior != ident { return None; }
                    stripe.get(&index)
                });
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
            heap_sampler_entry(*words)
        }
        View::ConsoleSampler(words) if sampler => {
            meta.kind = kind::SAMPLER;
            let d = crate::sampler::console_with(words, true, crate::sampler::second_bias_now());
            let b = d.BorderColor;
            heap_sampler_entry([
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

// B8G8R8X8 SRVs adapted 2026-12-29 from WinMac 9aca9480 by Alyx-ML
// (GPL-3.0-or-later) via Animacustoms/ZverDVD 0.6.5, 098a8d38.
fn bgrx_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_NO_ALPHA_IS_ONE").is_ok_and(|v| v.trim() == "1"))
}

/// Requested swizzle and the original swizzle to retry if Metal refuses it.
/// Only consult the resource for inherited formats. BGRA and BGRX aliases
/// can share a Metal texture, while an explicit view selects its own format.
fn view_swizzles(
    format: u64,
    mapping: u32,
    unordered: bool,
    dxgi: u32,
    enabled: impl FnOnce() -> bool,
    inherited: impl FnOnce() -> u32,
) -> (u64, u64) {
    use crate::metal::format::mtl;
    if unordered {
        return (0, 0);
    }
    let ordinary = srv_swizzle(format, mapping, false);
    if matches!(format, mtl::BGRA8_UNORM | mtl::BGRA8_UNORM_SRGB) && enabled() {
        let viewed = if dxgi == 0 { inherited() } else { dxgi };
        if matches!(crate::resource::pc_format(viewed), 88 | 92 | 93) {
            return (srv_swizzle(format, mapping, true), ordinary);
        }
    }
    (ordinary, ordinary)
}

fn mapped_view<T>(swizzle: u64, ordinary: u64, mut make: impl FnMut(u64) -> Option<T>) -> Option<T> {
    if swizzle == ordinary {
        return make(ordinary);
    }
    if let Some(view) = make(swizzle) {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("VICTORY_NO_ALPHA_IS_ONE: B8G8R8X8 shader view reads one for alpha"));
        return Some(view);
    }
    static REFUSED: std::sync::Once = std::sync::Once::new();
    REFUSED.call_once(|| tracing::warn!("VICTORY_NO_ALPHA_IS_ONE: Metal refused a B8G8R8X8 view, retrying its original mapping"));
    make(ordinary)
}

/// D3D12 `Shader4ComponentMapping` plus format channel-order differences as
/// Metal's packed `ViewArgs.swizzle` (0 for identity; bit 32 marks a non-identity
/// swizzle so an all-zero channel map is not mistaken for identity).
fn srv_swizzle(format: u64, mapping: u32, opaque: bool) -> u64 {
    use crate::metal::format::mtl;
    // MTLTextureSwizzle: Zero=0, One=1, Red=2, Green=3, Blue=4, Alpha=5.
    let base: [u8; 4] = match format {
        // D3D12 X32_TYPELESS_G8X24_UINT / X24_TYPELESS_G8_UINT places stencil in G;
        // Metal X32_Stencil8 places stencil in R.
        mtl::X32_STENCIL8 => [0, 2, 0, 1],
        // D3D12 B4G4R4A4_UNORM [B,G,R,A] vs Metal ABGR4Unorm [A,B,G,R].
        mtl::ABGR4_UNORM => [3, 4, 5, 2],
        // Substitute one before the title remaps or replicates channels.
        mtl::BGRA8_UNORM | mtl::BGRA8_UNORM_SRGB if opaque => [2, 3, 4, 1],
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

/// Tests: the heap entry of `resource`'s view of `desc`, as a slot gets it.
#[cfg(test)]
pub(crate) fn texture_entry_for_test(resource: This, desc: &[u32; 10], unordered: bool) -> Option<[u64; 3]> {
    texture_entry(resource, Some(desc), unordered, &mut SlotMeta::default()).map(|e| [e.gpu, e.view, e.metadata])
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
    let observe = |view: u64| {
        if crate::list::metal::glass_log() {
            crate::list::metal::glass_register(&t, view);
        }
        view
    };
    meta.wide_r8 = t.wide_r8();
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
    let channels = |format, mapping, dxgi| {
        view_swizzles(format, mapping, unordered, dxgi, bgrx_enabled, || {
            crate::resource::texture_memory(resource).map_or(t.console_format, |(_, rd)| rd.format)
        })
    };
    let Some(d) = desc else {
        crate::metal::texture::note_viewed_mip(&t, 0);
        let format = if rgb9e5_default(resource) { format::mtl::RGB9E5_FLOAT } else { t.format };
        let (swizzle, ordinary) = channels(format, 0x1688, 0);
        if format != t.format || swizzle != 0 {
            let slices = if t.kind == 7 { 1 } else { t.depth_or_layers.max(1) };
            let view = mapped_view(swizzle, ordinary, |s| t.view((format, t.kind, 0, t.mips, 0, slices, s)))?;
            return Some(Entry { gpu: 0, view: observe(view.resource_id), metadata: 0 });
        }
        return Some(Entry { gpu: 0, view: observe(t.resource_id), metadata: 0 });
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
    let (swizzle, ordinary) = channels(format, d[2], dxgi);
    let Some(view) = mapped_view(swizzle, ordinary, |s| t.view((format, kind, level, levels, slice, slices, s))) else {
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
    Some(Entry { gpu: 0, view: observe(view.resource_id), metadata: u64::from(min_lod_bits) })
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
            meta.wrap_handle = p.handle;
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
        let made_typed = typed_view(place, at + offset, size, d[0], unordered, meta);
        meta.typed = match (&made_typed, &place) {
            (_, None) => made::typed::NO_WRAP,
            (Ok(_), Some(_)) if meta.typed == made::typed::SHADOW => made::typed::SHADOW,
            (Ok(_), Some(p)) if p.wrap_id == 0 => made::typed::NO_WRAP,
            (Ok(_) | Err(3), Some(p)) if size > p.left as u64 => made::typed::CUT,
            (Ok(_), Some(_)) => made::typed::WHOLE,
            (Err(_), Some(_)) => made::typed::REFUSED,
        };
        // mac (`VICTORY_HEAP_SYNC_TYPED=1`, [`made::typed_mode`]): a texture buffer over the wrap that
        // holds all of the view lives as long as the wrap: kept by the view record as other buffer views are.
        if meta.typed == made::typed::WHOLE && made::typed_now() {
            meta.named = Some((at + offset, size));
            meta.unkept = 0;
        }
        match made_typed {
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
/// `(buffer handle, offset in it, texels, Metal format) -> its view` ([`typed_sweep`]).
/// Keying by `wrap_id` makes [`wrap_gone`] O(1) instead of scanning the shard.
const TYPED_SHARDS: usize = 16;
type TypedKey = (Handle, u64, u64, u64);
type TypedMap = HashMap<u64, HashMap<TypedKey, typed_sweep::TypedBuffer, crate::fast_keys::Keys>, crate::fast_keys::Keys>;
static TYPED: [RwLock<Option<TypedMap>>; TYPED_SHARDS] = [const { RwLock::new(None) }; TYPED_SHARDS];

#[inline]
fn typed_shard(wrap_id: u64) -> &'static RwLock<Option<TypedMap>> {
    &TYPED[(wrap_id as usize) & (TYPED_SHARDS - 1)]
}

/// mac (`VICTORY_HEAP_SYNC_CACHE_CHECK=1`): whether texture buffer `view` (as
/// an entry names it) was made over wrap or span `wrap_id` and is still there.
fn typed_view_of(wrap_id: u64, view: u64) -> bool {
    let views = typed_shard(wrap_id).read().unwrap_or_else(|e| e.into_inner());
    views.as_ref().and_then(|m| m.get(&wrap_id)).is_some_and(|m| m.values().any(|v| v.id == view))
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
    buf_cpu: Mutex<usize>,
    alloc_len: u64,
    widen_w: Option<u32>,
}

/// mac: the typed shadows' sweep count; a shadow looked up takes the current
/// one, so a sweep leaves alone any looked up since it began.
static SHADOW_EPOCH: AtomicU64 = AtomicU64::new(1);

/// A lookup can pause after reading the epoch while another lookup sees
/// the next sweep. Keep that newer stamp (ZverDVD 0.5.0, bf907a6a).
#[inline]
fn mark_shadow_used(stamp: &AtomicU64, epoch: u64) {
    // Avoid a write on repeated lookups between sweeps.
    if stamp.load(Ordering::Relaxed) < epoch {
        stamp.fetch_max(epoch, Ordering::AcqRel);
    }
}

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

/// A lone shadow often stays in the same block for many sweeps. This
/// index owns nothing. A hit requires the usual exact check under the
/// stripe lock, including pending writes. A stale or busy hint leaves the
/// entire original scan in order, even for a different heap.
fn shadow_blocks(count: usize, hint: Option<usize>) -> impl Iterator<Item = (usize, bool)> {
    let probe = hint.filter(|&at| at < count && at.is_multiple_of(256));
    probe.into_iter().map(|at| (at, true)).chain((0..count).step_by(256).map(|at| (at, false)))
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
    static LAST_BLOCK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
    let single = unnamed.len() == 1;
    let hint = single.then(|| LAST_BLOCK.load(Ordering::Relaxed));
    let mut slots = 0usize;
    for heap in heaps.iter().filter(|h| !h.sampler) {
        let count = heap.count as usize;
        for (first, probe) in shadow_blocks(count, hint) {
            if unnamed.is_empty() {
                break;
            }
            let end = (first + 256).min(count);
            let lock = &heap.slot_locks[(first >> 8) & (SLOT_LOCKS - 1)];
            let _stripe = if probe {
                let Ok(guard) = lock.try_lock() else { continue };
                guard
            } else {
                lock.lock().unwrap_or_else(|e| e.into_inner())
            };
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
            if single && unnamed.is_empty() && !probe {
                LAST_BLOCK.store(first, Ordering::Relaxed);
            }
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
            mark_shadow_used(&s.stamp, SHADOW_EPOCH.load(Ordering::Acquire));
            if shadow_refill() {
                // The table read guard protects the lifetime. Different
                // slot stripes can refill the same shadow concurrently.
                // Serialize its CPU writers before taking a mutable slice.
                let cpu = s.buf_cpu.lock().unwrap_or_else(|e| e.into_inner());
                let _ = fill_shadow_typed(address, src_bytes as usize, *cpu, s.widen_w, &mut Vec::new());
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
        mark_shadow_used(&existing.stamp, SHADOW_EPOCH.load(Ordering::Acquire));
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
            buf_cpu: Mutex::new(buf.cpu),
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
        meta.typed = made::typed::SHADOW;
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
        meta.typed = made::typed::SHADOW;
        return shadow_typed_view(place.wrap_id, address, width * bytes, dxgi, format, width, bytes, None);
    }
    let key = (place.handle, place.offset, width, format);
    let shard = typed_shard(place.wrap_id);
    {
        // (`found` stamps it for a sweep: under the shard's lock, which a sweep takes alone to let a view go.)
        let typed = shard.read().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = typed.as_ref().and_then(|m| m.get(&place.wrap_id)).and_then(|w| w.get(&key)) {
            return Ok(t.found());
        }
    }
    let mut typed = shard.write().unwrap_or_else(|e| e.into_inner());
    let by_wrap = typed.get_or_insert_with(TypedMap::default).entry(place.wrap_id).or_default();
    if let Some(t) = by_wrap.get(&key) {
        return Ok(t.found());
    }
    let v = crate::metal::metal().and_then(|m| m.buffer_view(place.handle, place.offset, width, format, bytes)).ok_or(4usize)?;
    by_wrap.insert(key, typed_sweep::TypedBuffer::new(v.handle, v.resource_id));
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
    // (Before its typed views are given back below: a kept typed view's record names one of them, `made::typed_mode`.)
    made::wrap_gone(wrap_id);
    forget_uses(wrap_id);
    let mut views = Vec::new();
    if let Some(removed) = typed_shard(wrap_id)
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&wrap_id))
    {
        views.extend(removed.into_values().map(|t| t.view));
    }
    // (After the table: a sweep puts what it takes out aside before it lets go of the shard.)
    typed_sweep::wrap_gone(wrap_id, &mut views);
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

/// Tests: whether wrap `wrap_id` has typed views ([`wrap_gone`] would give
/// some back).
#[cfg(test)]
fn wrap_has_views(wrap_id: u64) -> bool {
    let typed = typed_shard(wrap_id).read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&wrap_id));
    typed || SHADOW_TYPED.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&wrap_id))
}

/// A buffer entry for `size` bytes of title memory at `address`: its GPU
/// address and size, or null where no wrap holds it.
fn buffer(address: u64, size: u64, meta: &mut SlotMeta) -> Entry {
    let view = stand_in(0).unwrap_or(0);
    match crate::metal::memory::translate(address, size) {
        Some(p) => {
            meta.wrap_id = p.wrap_id;
            meta.wrap_handle = p.handle;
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

// Optional anisotropy floor adapted 2026-12-29 from WinMac 7d2b6d9f (#719)
// by Petre (GPL-3.0-or-later) via Animacustoms/ZverDVD 0.6.5, 098a8d38.
fn anisotropy_floor(value: Option<&str>) -> u32 {
    value.map(str::trim)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u32>().ok())
        .map_or(1, |n| n.clamp(1, 16))
}

fn heap_sampler_entry(words: [u32; 13]) -> Entry {
    static LEAST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let least = || *LEAST.get_or_init(|| {
        let asked = std::env::var("VICTORY_METAL_ANISOTROPY").ok();
        let n = anisotropy_floor(asked.as_deref());
        if n > 1 {
            tracing::info!("VICTORY_METAL_ANISOTROPY: minimum {n}x on eligible anisotropic heap samplers");
        } else if asked.is_some_and(|v| !matches!(v.trim(), "" | "0" | "1")) {
            tracing::warn!("VICTORY_METAL_ANISOTROPY: invalid value, keeping the title's samplers");
        }
        n
    });
    heap_sampler_with(words, least, sampler_entry)
}

/// Only ordinary anisotropic heap samplers (point or linear mip filtering).
/// A single sample can stand for a point sampler. Comparison, min/max, and
/// unknown filters keep the title's count. Static tables bypass this path.
fn heap_sampler_with(
    words: [u32; 13],
    least: impl FnOnce() -> u32,
    mut make: impl FnMut([u32; 13]) -> Entry,
) -> Entry {
    if matches!(words[0], 0x54 | 0x55) && (2..16).contains(&words[5]) {
        let n = least().min(16);
        if n > words[5] {
            // Key the cache by the effective description. Retry the original
            // on refusal so a quality option cannot replace a valid sampler with null.
            let mut raised = words;
            raised[5] = n;
            let entry = make(raised);
            if entry.gpu != 0 {
                return entry;
            }
            static REFUSED: std::sync::Once = std::sync::Once::new();
            REFUSED.call_once(|| tracing::warn!("VICTORY_METAL_ANISOTROPY: retrying the title's original sampler"));
        }
    }
    make(words)
}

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
    fn bgrx_only_overrides_shader_views_of_the_selected_format() {
        use crate::metal::format::mtl;
        let opaque = (0x1_0104_0302, 0);
        for (dxgi, format) in [(88, mtl::BGRA8_UNORM), (92, mtl::BGRA8_UNORM), (93, mtl::BGRA8_UNORM_SRGB)] {
            assert_eq!(view_swizzles(format, 0, false, 0, || true, || dxgi), opaque);
            assert_eq!(view_swizzles(format, 0x1688, false, dxgi, || true, || panic!()), opaque);
            assert_eq!(view_swizzles(format, 0, false, 0, || false, || panic!()), (0, 0));
            assert_eq!(view_swizzles(format, 0x16db, true, dxgi, || panic!(), || panic!()), (0, 0));
        }
        for dxgi in [87, 90, 91, 999] {
            let format = if dxgi == 91 { mtl::BGRA8_UNORM_SRGB } else { mtl::BGRA8_UNORM };
            assert_eq!(view_swizzles(format, 0, false, dxgi, || true, || 88), (0, 0));
        }
        let stencil = 0x1_0100_0200;
        assert_eq!(view_swizzles(mtl::X32_STENCIL8, 0, false, 88, || panic!(), || panic!()), (stencil, stencil));
    }

    #[test]
    fn bgrx_substitutes_alpha_before_component_mapping() {
        use crate::metal::format::mtl::BGRA8_UNORM;
        let channels = |mapping, enabled| view_swizzles(BGRA8_UNORM, mapping, false, 88, || enabled, || panic!());
        let alpha = 3 | (3 << 3) | (3 << 6) | (3 << 9) | (1 << 12);
        assert_eq!(channels(alpha, true), (0x1_0101_0101, 0x1_0505_0505));
        assert_eq!(channels(alpha, false), (0x1_0505_0505, 0x1_0505_0505));
        // [alpha, force-zero, force-one, red] keeps red in the output alpha channel.
        let mixed = 3 | (4 << 3) | (5 << 6) | (1 << 12);
        assert_eq!(channels(mixed, true), (0x1_0201_0001, 0x1_0201_0005));
        let zero = 4 | (4 << 3) | (4 << 6) | (4 << 9) | (1 << 12);
        assert_eq!(channels(zero, true), (1 << 32, 1 << 32));
    }

    #[test]
    fn bgrx_retries_only_a_refused_override() {
        let mut attempts = Vec::new();
        let opaque = 0x1_0104_0302;
        let result = mapped_view(opaque, 0, |s| {
            attempts.push(s);
            (s == 0).then_some(17)
        });
        assert_eq!(result, Some(17));
        assert_eq!(attempts, [opaque, 0]);
        attempts.clear();
        let result = mapped_view(opaque, 0, |s| {
            attempts.push(s);
            Some(s)
        });
        assert_eq!(result, Some(opaque));
        assert_eq!(attempts, [opaque]);
        attempts.clear();
        let result = mapped_view(0, 0, |s| {
            attempts.push(s);
            None::<u64>
        });
        assert_eq!(result, None);
        assert_eq!(attempts, [0]);
    }

    /// The two allocation paths have the same zero state and independent slots.
    #[test]
    fn lazy_slot_tables_preserve_atomic_slot_values() {
        for lazy in [false, true] {
            assert!(slot_table(0, lazy).is_empty());
            for len in [1, 513, 8193] {
                let slots = slot_table(len, lazy);
                assert_eq!(slots.len(), len);
                let mut wanted = vec![0u64; len];
                for (i, value) in [(0, 1), (len / 2, u64::MAX), (len - 1, 42)] {
                    assert_eq!(slots[i].swap(value, Ordering::Relaxed), wanted[i]);
                    wanted[i] = value;
                }
                for (slot, expected) in slots.iter().zip(wanted) {
                    assert_eq!(slot.load(Ordering::Relaxed), expected);
                }
            }
        }
    }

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

    #[test]
    fn failed_late_staging_uses_an_idle_chunk_before_any_cpu_write() {
        let (Some(m), Some(h)) = (crate::metal::metal(), MetalHeap::new(false, 8)) else {
            println!("SKIPPED failed_late_staging_uses_an_idle_chunk_before_any_cpu_write: no Metal bridge");
            return;
        };
        let _alone = crate::metal::queue::hold_late_alone();
        let (_, desc) = crate::resource::texture_memory(crate::resource::test_texture(16, 16, 28, 1)).unwrap();
        let old = Arc::new(crate::metal::texture::for_handle(&desc, 0).expect("displaced texture"));
        let weak = Arc::downgrade(&old);
        // Return a full upload chunk to the free pool for the cold path.
        drop(crate::metal::texture::stage(8 << 20).expect("spare upload chunk"));
        // SAFETY: these two entries are initialized, sampled only before
        // submission and after completion, under the test's exclusive lock.
        let read = || unsafe { [h.entries.add(2).read_volatile(), h.entries.add(3).read_volatile()] };
        h.set(2, numbered(10), false, None);
        h.set(3, numbered(11), false, None);
        h.set(2, numbered(20), true, Some(&old));
        h.set(2, numbered(30), false, None);
        h.set(3, numbered(40), true, None);
        drop(old);

        let errors = m.errors();
        let mut stream = crate::metal::Stream::default();
        // Refuse the ordinary stage, including its wrapped-allocation fallback.
        let (staging, taken) = take_late_with(&mut stream, |_| None);
        let before = read();
        let kept = weak.strong_count() > 0;
        let serial = (!stream.is_empty()).then(|| m.submit(&mut stream).expect("ordered descriptor copies"));
        late_queued(taken);
        if let Some(serial) = serial {
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        }
        drop(staging);
        assert_eq!(before, [numbered(10), numbered(11)], "the CPU exposed an upload too soon");
        assert!(kept && weak.upgrade().is_none(), "hold the old texture until the copies retire");
        assert!(serial.is_some() && settled(&h, 2) && settled(&h, 3));
        assert_eq!(read(), [numbered(30), numbered(40)]);
        assert_eq!(h.late_missed.load(Ordering::Relaxed), 0);
        assert_eq!(m.errors(), errors);
    }

    #[test]
    fn latest_late_slots_follow_queue_order_including_wrapped_turns() {
        for (n, heaps, stride, period) in [
            (0, 1, 1, 1), (1, 1, 1, 1), (144, 1, 1, 48),
            (1000, 7, 47, 513), (4096, 5, 31, 3), (32768, 23, 257, 2039),
        ] {
            let mut entries = Vec::new();
            let mut expected = std::collections::BTreeMap::new();
            for i in 0..n {
                let heap = i % heaps;
                let index = (i * stride % period) as u32;
                let turn = (i as u64).wrapping_sub((n / 2) as u64);
                entries.push(Late { heap, index, turn, _old: None });
                if heap % 3 != 2 {
                    expected.insert((heap, index), turn);
                }
            }
            let (actual, all_live) = latest_late_slots(&entries, |h| h % 3 != 2);
            assert!(actual.iter().map(|l| ((l.heap, l.index), l.turn)).eq(expected));
            assert_eq!(all_live, entries.iter().all(|l| l.heap % 3 != 2));
            let (gone, all_live) = latest_late_slots(&entries, |_| false);
            assert!(gone.is_empty());
            assert_eq!(all_live, entries.is_empty());
            assert_eq!(entries.len(), n);
        }
    }

    #[test]
    fn sharing_a_late_heap_requires_every_original_record_to_be_live() {
        let make = |heap, turn| Late { heap, index: 2, turn, _old: None };
        let mut entries = vec![make(1, u64::MAX), make(1, 0), make(1, 1)];
        let (latest, live) = latest_late_slots(&entries, |h| h == 1);
        assert!(live && latest.len() == 1 && latest[0].turn == 1);
        entries.insert(1, make(2, 9));
        let (latest, live) = latest_late_slots(&entries, |h| h == 1);
        assert!(!live && latest.len() == 1 && latest[0].turn == 1);
        let (latest, live) = latest_late_slots(&entries, |_| true);
        assert!(live && latest.len() == 2);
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

    #[test]
    fn late_slot_waiters_keep_staged_updates_and_settle_out_of_order() {
        let mut slots = WaitingEntries::default();
        let wait = |i| Waiting { turn: i, entry: numbered(i), staged: i as usize + 1 };
        slots.push(wait(0));
        assert!(matches!(&slots, WaitingEntries::One(_)));
        slots.remove_turn(8);
        slots[0].staged = 256;
        slots[0].entry.view = 640;
        for i in 1..130 {
            slots.push(wait(i));
        }
        assert_eq!(slots.len(), 130);
        assert_eq!((slots[0].staged, slots[0].entry.view), (256, 640));
        // Stage words are allowed to change after an entry takes its turn.
        for w in slots.iter_mut() {
            w.staged += 1024;
        }
        for i in (1usize..130).step_by(2).rev() {
            slots.remove_turn(i as u64);
        }
        assert!(slots.iter().map(|w| w.turn).eq((0..130).step_by(2)));
        assert_eq!(slots[0].staged, 1280);
        for w in &slots[1..] {
            assert_eq!((w.entry, w.staged), (numbered(w.turn), w.turn as usize + 1025));
        }
        for i in (0..130).step_by(2) {
            slots.remove_turn(i);
        }
        assert!(slots.is_empty());
        let mut only = WaitingEntries::default();
        only.push(wait(3));
        only.remove_turn(3);
        assert!(matches!(only, WaitingEntries::Empty));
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

    /// `VICTORY_METAL_NOBOUNDS_ALL` (`Options::store_guard_all`): atomics and
    /// byte and half stores through a raw view of 80 dwords change nothing
    /// past its end, with the converter's bounds checks and without, and all
    /// that lies inside; an atomic past it gives 0. Without the checks and
    /// the guard they do write past it.
    #[test]
    fn narrow_writes_and_atomics_without_bounds_checks_stay_inside_their_view() {
        use victory_shader::emit::root::{Visibility, with_root_signature};
        use victory_shader::emit::{Options, test_programs, test_programs::Narrow};
        let name = "narrow_writes_and_atomics_without_bounds_checks_stay_inside_their_view";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        if std::env::var("VICTORY_METAL_MSC_FLAGS").is_ok_and(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).is_ok_and(|f| f & 1 == 0)) {
            println!("SKIPPED {name}: the converter's mask leaves every bounds check out");
            return;
        }
        let mut views = PastViews::new(m);
        // (R32_TYPELESS, raw, at slot 3 of the heap.)
        let mut uav = [0u32; 10];
        (uav[0], uav[1], uav[4], uav[8]) = (39, 1, 80, 1);
        let entry = buffer_view(views.memory[1], 1 << 16, Some(&uav), true, &mut SlotMeta::default());
        // SAFETY: the heap's fourth entry, and the view-stride table's.
        unsafe {
            (views.memory[3] as *mut Entry).add(3).write(entry);
            (views.memory[2] as *mut u32).add(3).write(4);
        }
        // SAFETY: the GPU is idle when they are looked at; 128 dwords of 64 KiB, and the read view's 16.
        let (out, xs) = unsafe { (std::slice::from_raw_parts_mut(views.memory[1] as *mut u32, 128), std::slice::from_raw_parts_mut(views.memory[0] as *mut u32, 32)) };
        for (k, x) in xs.iter_mut().enumerate() {
            *x = 0x0A0B_0C01 + k as u32;
        }
        // (Threads 16 to 31 read past the read view: 0 with the checks, so only the first 16 count there.)
        let was = |k: usize| 0x1111_1111u32.wrapping_mul(k as u32 % 13 + 1);
        for which in [Narrow::Add, Narrow::Byte, Narrow::Half] {
            let mut escaped = 0;
            for (guard, checked) in [(true, true), (true, false), (false, false)] {
                let options = Options { store_guard: guard, store_guard_all: guard, ..Options::default() };
                let host = test_programs::narrow_writes(which, options).expect("translated");
                let layout = crate::pipeline::layout::layout(&[(&host, Visibility::All)], true, true);
                let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
                let made = if checked { m.compute_pipeline(&container) } else { m.compute_pipeline_unchecked(&container) };
                let pipeline = made.expect("pipeline").handle;
                (views.layout, views.user) = (layout, host.user_data);
                // Wholly inside, and from dword 72: threads 8 and on past the end.
                for first in [40usize, 72] {
                    for (k, v) in out.iter_mut().enumerate() {
                        *v = was(k);
                    }
                    let mut s = crate::metal::Stream::default();
                    let arguments = views.arguments(3, 2, 0, 4 * first as u32);
                    s.dispatch(pipeline, views.threads, (views.heap.handle, 0), &arguments, [1, 1, 1]);
                    let serial = m.submit(&mut s).expect("submit");
                    assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
                    assert_eq!(m.errors(), 0);
                    let label = format!("{which:?}, guard {guard}, checks {checked}, from dword {first}");
                    for t in 0..32usize {
                        let (at, x) = (first + t, if t < 16 || !checked { 0x0A0B_0C01 + t as u32 } else { 0 });
                        let written = match which {
                            Narrow::Add => was(at).wrapping_add(x),
                            Narrow::Byte => was(at) & !0xFF | x & 0xFF,
                            Narrow::Half => was(at) & !0xFFFF | x & 0xFFFF,
                        };
                        if at < 80 {
                            assert_eq!(out[at], written, "{label}: thread {t}");
                        } else if guard {
                            assert_eq!(out[at], was(at), "{label}: thread {t} wrote past the view");
                        } else {
                            escaped += u32::from(out[at] != was(at));
                        }
                        if which == Narrow::Add && (guard || at < 80) {
                            assert_eq!(out[t], if at < 80 { was(at) } else { 0 }, "{label}: what thread {t}'s atomic gave");
                        }
                    }
                }
                m.release(pipeline);
            }
            println!("{name}: {which:?}: with neither checks nor the guard {escaped} of 24 writes past the view were made");
            assert!(escaped > 0, "{which:?}: nothing to guard against");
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

    /// `VICTORY_NOFENCE` (`Options::own_reads`): a program that reads a texture
    /// it writes gives the same texels with its first read through a
    /// read-only view of the same descriptor, and its read after the write
    /// still sees that write.
    #[test]
    fn a_texture_read_before_it_is_written_reads_the_same_without_a_fence() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        use victory_shader::emit::test_programs;
        let name = "a_texture_read_before_it_is_written_reads_the_same_without_a_fence";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let programs = [false, true].map(|own| test_programs::reads_its_own_texture(own));
        assert!(programs[0] != programs[1], "the read went nowhere else");
        let pipelines = programs.map(|p| m.compute_pipeline(&with_root_signature(&p, &layout.serialize()).expect("root signature")).expect("pipeline"));
        const N: usize = 64;
        // SAFETY: a fresh allocation of ours, of a heap's first entries.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let heap = m.wrap(at as *const u8, 1 << 16).expect("wrap the heap");
        let (from, out) = (m.new_buffer(1 << 20).expect("buffer"), m.new_buffer(1 << 20).expect("buffer"));
        // SAFETY: both hold 64 x 64 texels of 16 bytes three times; the GPU is idle when they are looked at.
        let (given, got) = unsafe { (std::slice::from_raw_parts_mut(from.cpu as *mut f32, N * N * 4), std::slice::from_raw_parts(out.cpu as *const f32, 3 * N * N * 4)) };
        let textures = [(); 3].map(|_| crate::metal::texture::texture(crate::resource::test_texture_written(N as u64, N as u32, 2)).expect("a texture"));
        // reads_its_own_texture declares Texture2D UAVs. As in
        // texture_entry_of, match the view to the program even when
        // the converter mask includes 0x200.
        let kind = crate::metal::texture::kind::TWO;
        for (k, t) in textures.iter().enumerate() {
            let view = t.view((t.format, kind, 0, 1, 0, 1, 0)).expect("a view");
            let entry = Entry { gpu: 0, view: view.resource_id, metadata: 0 };
            // SAFETY: entries 1 to 3 of the heap.
            unsafe { (at as *mut Entry).add(k + 1).write(entry) };
        }
        let mut random = 0x1357_2468u32;
        for round in 0..20 {
            for v in given.iter_mut() {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *v = (random >> 12) as f32 / 64.0;
            }
            let results = [0, 1].map(|k: usize| {
                let mut s = crate::metal::Stream::default();
                let (row, image, size) = (16 * N as u64, (16 * N * N) as u64, [N as u32, N as u32, 1]);
                s.upload(from.handle, 0, row, image, textures[1].handle, 0, 0, [0; 3], size);
                s.dispatch(pipelines[k].handle, pipelines[k].threads, (heap.handle, 0), &[0; 16], [N as u32 / 8, N as u32 / 8, 1]);
                s.barrier();
                for (i, t) in textures.iter().enumerate() {
                    s.download(t.handle, 0, 0, [0; 3], size, out.handle, i as u64 * image, row, image);
                }
                let serial = m.submit(&mut s).expect("submit");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "{name}: the GPU did not finish");
                assert_eq!(m.errors(), 0, "{name}: GPU errors");
                got.to_vec()
            });
            for (i, old) in given.iter().enumerate() {
                let place = [i / 4 % N, i / 4 / N, i / 4 % N, i / 4 / N][i % 4] as f32;
                let new = 0.5 * old + place;
                for (k, r) in results.iter().enumerate() {
                    let of = |t: usize| r[t * N * N * 4 + i];
                    assert_eq!([of(0), of(1), of(2)], [place, new, old + new], "round {round}, program {k}, value {i}");
                }
            }
        }
        for p in pipelines {
            m.release(p.handle);
        }
        for h in [from.handle, out.handle, heap.handle] {
            m.release(h);
        }
    }

    /// A separate Texture2DArray program addresses layer one of a two-layer
    /// view that starts at slice one. Only physical slice two may change.
    #[test]
    fn an_array_texture_read_before_it_is_written_uses_the_view_base() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        use victory_shader::emit::test_programs;
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED an_array_texture_read_before_it_is_written_uses_the_view_base: no Metal bridge or converter");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        const N: usize = 16;
        const TEXELS: usize = N * N;
        const IMAGES: usize = 3 * 4;
        let (row, image, size) = (16 * N as u64, 16 * TEXELS as u64, [N as u32, N as u32, 1]);
        let heap = m.new_buffer(1 << 16).expect("heap");
        let from = m.new_buffer(1 << 16).expect("upload");
        let out = m.new_buffer(1 << 16).expect("readback");
        let textures = [(); 3].map(|_| {
            let resource = crate::resource::test_texture_shaped(N as u64, N as u32, 2, 1, 4, 4, 1);
            crate::metal::texture::texture(resource).expect("RGBA32F array")
        });
        for (i, t) in textures.iter().enumerate() {
            let view = t.view((t.format, crate::metal::texture::kind::TWO_ARRAY, 0, 1, 1, 2, 0)).expect("middle slices");
            // SAFETY: slots 1–3 of a new 64 KiB heap.
            unsafe { (heap.cpu as *mut Entry).add(i + 1).write(Entry { gpu: 0, view: view.resource_id, metadata: 0 }) };
        }
        let given: Vec<[f32; 4]> = (0..IMAGES * TEXELS).map(|i| std::array::from_fn(|c| (4 * i + c + 1) as f32)).collect();
        // SAFETY: twelve RGBA32F images total 48 KiB. The GPU has not used this buffer yet.
        unsafe { std::ptr::copy_nonoverlapping(given.as_ptr(), from.cpu as *mut [f32; 4], given.len()) };
        let programs = [false, true].map(|own| test_programs::reads_its_own_texture_array(own, 1));
        assert!(programs[0] != programs[1], "the array read was not rewritten");
        for (j, program) in programs.iter().enumerate() {
            let container = with_root_signature(program, &layout.serialize()).expect("root signature");
            let pipe = m.compute_pipeline(&container).expect("array pipeline");
            let mut s = crate::metal::Stream::default();
            for i in 0..IMAGES {
                s.upload(from.handle, i as u64 * image, row, image, textures[i / 4].handle, 0, (i % 4) as u32, [0; 3], size);
            }
            s.dispatch(pipe.handle, pipe.threads, (heap.handle, 0), &[0; 16], [N as u32 / 8, N as u32 / 8, 1]);
            s.barrier();
            for i in 0..IMAGES {
                s.download(textures[i / 4].handle, 0, (i % 4) as u32, [0; 3], size, out.handle, i as u64 * image, row, image);
            }
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            assert_eq!(m.errors(), 0, "GPU errors");
            // SAFETY: the GPU has finished. This borrow of the 48 KiB ends before the next submission.
            let got = unsafe { std::slice::from_raw_parts(out.cpu as *const [f32; 4], given.len()) };
            for i in 0..TEXELS {
                let (x, y) = ((i % N) as f32, (i / N) as f32);
                let place = [x, y, x, y];
                let old = given[6 * TEXELS + i];
                let new = std::array::from_fn(|c| old[c] * 0.5 + place[c]);
                let sum = std::array::from_fn(|c| old[c] + new[c]);
                for image in 0..IMAGES {
                    let k = image * TEXELS + i;
                    let want = match image {
                        2 => place,
                        6 => new,
                        10 => sum,
                        _ => given[k],
                    };
                    assert_eq!(got[k], want, "array program {j}, image {image}, texel {i}");
                }
            }
            m.release(pipe.handle);
        }
        for h in [from.handle, out.handle, heap.handle] {
            m.release(h);
        }
    }

    /// What a compute program writes to an R8G8B8A8_UNORM texture is D3D12's:
    /// a NaN 0, past 1 the most, below 0 nothing. With
    /// `VICTORY_MSC_STAGE_FLAGS=1` only `VICTORY_MSC_COMPUTE_UNORM=1` asks the
    /// converter for it; without, this says what the GPU makes of them.
    #[test]
    fn what_compute_writes_to_a_normalized_texture_is_held_to_it() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "what_compute_writes_to_a_normalized_texture_is_held_to_it";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let on = |name: &str| std::env::var(name).is_ok_and(|v| v == "1");
        let asked = !on("VICTORY_MSC_STAGE_FLAGS") || on("VICTORY_MSC_COMPUTE_UNORM");
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let program = victory_shader::emit::test_programs::reads_its_own_texture(false);
        let pipeline = m.compute_pipeline(&with_root_signature(&program, &layout.serialize()).expect("root signature")).expect("pipeline");
        // SAFETY: a fresh allocation of ours, of a heap's first entries.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let heap = m.wrap(at as *const u8, 1 << 16).expect("wrap the heap");
        let (from, out) = (m.new_buffer(1 << 16).expect("buffer"), m.new_buffer(1 << 16).expect("buffer"));
        const N: u32 = 64;
        // The third texture, normalized, takes 1.5 of what the second held and
        // the place (its `old` plus half of it plus (x, y, x, y)).
        let textures = [2, 2, 28].map(|format| crate::metal::texture::texture(crate::resource::test_texture_written(N.into(), N, format)).expect("a texture"));
        let kind = crate::metal::texture::kind::TWO;
        for (k, t) in textures.iter().enumerate() {
            let view = t.view((t.format, kind, 0, 1, 0, 1, 0)).expect("a view");
            // SAFETY: entries 1 to 3 of the heap.
            unsafe { (at as *mut Entry).add(k + 1).write(Entry { gpu: 0, view: view.resource_id, metadata: 0 }) };
        }
        let cases = [(f32::NAN, 0u8), (-f32::NAN, 0), (4.0 / 3.0, 255), (2.0, 255), (f32::INFINITY, 255), (-1.0, 0), (f32::NEG_INFINITY, 0), (0.0, 0)];
        // The first row's texels alone: the place is (x, 0).
        // SAFETY: the GPU is idle; the first row's 64 texels of 16 bytes.
        let given = unsafe { std::slice::from_raw_parts_mut(from.cpu as *mut [f32; 4], N as usize) };
        for (x, v) in given.iter_mut().enumerate() {
            *v = [0.0, cases[x % cases.len()].0, 0.0, cases[x % cases.len()].0];
        }
        let (row, size) = (16 * u64::from(N), [N, 1, 1]);
        let mut s = crate::metal::Stream::default();
        s.upload(from.handle, 0, row, row, textures[1].handle, 0, 0, [0; 3], size);
        s.dispatch(pipeline.handle, pipeline.threads, (heap.handle, 0), &[0; 16], [N / 8, 1, 1]);
        s.barrier();
        s.download(textures[2].handle, 0, 0, [0; 3], size, out.handle, 0, 256, 256);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "{name}: the GPU did not finish");
        assert_eq!(m.errors(), 0, "{name}: GPU errors");
        // SAFETY: the GPU is done; 64 texels of 4 bytes.
        let got = unsafe { std::slice::from_raw_parts(out.cpu as *const [u8; 4], N as usize) };
        let wrong: Vec<_> = got.iter().enumerate().filter(|(x, t)| [t[1], t[3]] != [cases[x % cases.len()].1; 2]).map(|(x, t)| (cases[x % cases.len()].0, [t[1], t[3]])).collect();
        println!("{name}: asked of the converter: {asked}; other than D3D12's: {wrong:?}");
        assert!(wrong.is_empty() || !asked, "{wrong:?}");
        m.release(pipeline.handle);
        for h in [from.handle, out.handle, heap.handle] {
            m.release(h);
        }
    }

    /// `VICTORY_METAL_NOBOUNDS_ALL`: writes to textures are not guarded as
    /// those to buffers are. A program built without the converter's bounds
    /// checks, run over more threads than its textures have texels, writes
    /// through views of a second level: past the level's edge, and past the
    /// whole texture's. What is asked of Metal: the level is written as far as
    /// it goes, the level above it and a texture beside it stay as they were,
    /// and no command buffer fails. (Not promised by a document: this says
    /// what the GPU here does. Review of 17 December.)
    #[test]
    fn texture_writes_past_a_level_without_bounds_checks_change_nothing_else() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "texture_writes_past_a_level_without_bounds_checks_change_nothing_else";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let flags = std::env::var("VICTORY_METAL_MSC_FLAGS").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok());
        if flags.is_some_and(|f| f & 1 == 0) {
            println!("SKIPPED {name}: the converter's mask leaves every bounds check out");
            return;
        }
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let program = victory_shader::emit::test_programs::reads_its_own_texture(false);
        let container = with_root_signature(&program, &layout.serialize()).expect("root signature");
        // SAFETY: a fresh allocation of ours, of a heap's first entries.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let heap = m.wrap(at as *const u8, 1 << 16).expect("wrap the heap");
        // 64 x 64 and 32 x 32, of RGBA32F: the program's three through their second levels, and one beside them.
        const N: usize = 64;
        let (from, out) = (m.new_buffer(1 << 20).expect("buffer"), m.new_buffer(8 << 20).expect("buffer"));
        let textures = [(); 4].map(|_| crate::metal::texture::texture(crate::resource::test_texture_written_mips(N as u64, N as u32, 2, 2)).expect("a texture"));
        let kind = crate::metal::texture::kind::TWO;
        for (k, t) in textures[..3].iter().enumerate() {
            let view = t.view((t.format, kind, 1, 1, 0, 1, 0)).expect("a view of the second level");
            // SAFETY: entries 1 to 3 of the heap.
            unsafe { (at as *mut Entry).add(k + 1).write(Entry { gpu: 0, view: view.resource_id, metadata: 0 }) };
        }
        // What every level holds before: 7 and its place in the buffer.
        // SAFETY: the GPU is idle when they are looked at; 64 x 64 texels of 16 bytes, and five such images.
        let (given, got) = unsafe { (std::slice::from_raw_parts_mut(from.cpu as *mut f32, N * N * 4), std::slice::from_raw_parts(out.cpu as *const f32, 8 * N * N * 4)) };
        for (i, v) in given.iter_mut().enumerate() {
            *v = 7.0 + (i % 4096) as f32;
        }
        let image = |level: u32| (16 * (N as u64 >> level), 16 * ((N * N) as u64 >> (2 * level)), [N as u32 >> level, N as u32 >> level, 1]);
        for (checked, pipeline) in [(true, m.compute_pipeline(&container)), (false, m.compute_pipeline_unchecked(&container))] {
            let pipeline = pipeline.expect("pipeline");
            let mut s = crate::metal::Stream::default();
            for t in &textures {
                for level in 0..2 {
                    let (row, bytes, size) = image(level);
                    s.upload(from.handle, 0, row, bytes, t.handle, level, 0, [0; 3], size);
                }
            }
            s.barrier();
            // 80 x 80 threads over levels of 32 x 32, in textures of 64 x 64.
            s.dispatch(pipeline.handle, pipeline.threads, (heap.handle, 0), &[0; 16], [10, 10, 1]);
            s.barrier();
            for (i, t) in textures.iter().enumerate() {
                for level in 0..2 {
                    let (row, bytes, size) = image(level);
                    s.download(t.handle, level, 0, [0; 3], size, out.handle, (2 * i as u64 + u64::from(level)) * image(0).1, row, bytes);
                }
            }
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "{name}: the GPU did not finish");
            let errors = m.errors();
            let texel = |texture: usize, level: usize, x: usize, y: usize| -> [f32; 4] {
                let at = (2 * texture + level) * N * N * 4 + (y * (N >> level) + x) * 4;
                [got[at], got[at + 1], got[at + 2], got[at + 3]]
            };
            let before = |level: usize, x: usize, y: usize| -> [f32; 4] { std::array::from_fn(|c| given[(y * (N >> level) + x) * 4 + c]) };
            // The levels above the written ones, and the texture beside them.
            let mut changed = 0;
            for texture in 0..4 {
                for level in 0..2 {
                    if texture < 3 && level == 1 {
                        continue;
                    }
                    for y in 0..N >> level {
                        for x in 0..N >> level {
                            changed += usize::from(texel(texture, level, x, y) != before(level, x, y));
                        }
                    }
                }
            }
            // The written levels, all of them.
            let mut wrong = 0;
            for y in 0..N / 2 {
                for x in 0..N / 2 {
                    let place = [x as f32, y as f32, x as f32, y as f32];
                    let old = before(1, x, y);
                    let new: [f32; 4] = std::array::from_fn(|c| 0.5 * old[c] + place[c]);
                    let sum: [f32; 4] = std::array::from_fn(|c| old[c] + new[c]);
                    wrong += usize::from([texel(0, 1, x, y), texel(1, 1, x, y), texel(2, 1, x, y)] != [place, new, sum]);
                }
            }
            println!("{name}: bounds checks {checked}: {changed} texels changed outside the levels written, {wrong} wrong inside them, GPU errors {errors}");
            assert_eq!((changed, wrong, errors), (0, 0, 0), "bounds checks {checked}");
            m.release(pipeline.handle);
        }
        for h in [from.handle, out.handle, heap.handle] {
            m.release(h);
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
        others.iter().for_each(|&p| m.second_pipeline(&second, p, which, 0xB, false).expect("a second pipeline"));
        let (.., first, _) = past_views_program(m, true);
        m.time_chain(first.handle, 1);
        m.second_pipeline(&second, first.handle, which, 0xA, false).expect("a second pipeline");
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

    /// `VICTORY_MED3_NAN=1` (`Options::med3_nan`) with the host's own
    /// medians, as Metal compiles them: of a NaN the least of the others in
    /// every order, of numbers the median; and 1 over the greater of +0 and
    /// -0 is +inf, over the lesser -inf.
    #[test]
    fn a_median_of_a_nan_is_the_least_and_a_zero_keeps_its_sign() {
        use victory_shader::emit::root::{Visibility, with_root_signature};
        use victory_shader::emit::{Options, test_programs, test_programs::Medians};
        let name = "a_median_of_a_nan_is_the_least_and_a_zero_keeps_its_sign";
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED {name}: no Metal bridge or converter");
            return;
        };
        let views = PastViews::new(m);
        let xs: [f32; 16] = [
            f32::NAN, -f32::NAN, 0.0, -0.0, 1.0, -1.0, 65504.0, 1.0e9, -1.0e9, f32::INFINITY, f32::NEG_INFINITY, 12.5, 39.0, 41.0, 100.0, f32::NAN,
        ];
        // SAFETY: the GPU is idle; the raw view's 16 dwords.
        unsafe { std::ptr::copy_nonoverlapping(xs.as_ptr(), views.memory[0] as *mut f32, 16) };
        let of = |x: f32, a: f32, b: f32| if x.is_nan() { a.min(b) } else { x.clamp(a.min(b), a.max(b)) };
        for which in [Medians::Between, Medians::BetweenTurned, Medians::Unknown, Medians::Zeros] {
            let options = Options { host_daz: true, fast_minmax: true, med3_nan: true, store_guard: true, ..Options::default() };
            let host = test_programs::medians(which, options).expect("translated");
            let layout = crate::pipeline::layout::layout(&[(&host, Visibility::All)], true, true);
            assert!(layout == views.layout);
            let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
            let pipeline = m.compute_pipeline(&container).expect("pipeline").handle;
            for (t, (&x, [_, got @ ..])) in xs.iter().zip(&views.run(pipeline, 0, 0)).enumerate() {
                match which {
                    Medians::Zeros if x == 0.0 => {
                        let least = if x.is_sign_negative() { f32::NEG_INFINITY } else { f32::INFINITY };
                        assert_eq!(got[..2], [f32::INFINITY, least], "{x:?}");
                    }
                    Medians::Zeros => {}
                    Medians::Unknown => assert_eq!(*got, [of(x, t as f32, 40.0); 3], "{x:?}, {t} and 40"),
                    _ => assert_eq!(*got, [of(x, 0.0, 65504.0); 3], "{which:?} of {x:?}"),
                }
            }
            m.release(pipeline);
        }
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
        // (With the check on for the process no slot is written from what was kept: what this tells apart
        // by a mark on what is kept cannot be seen. The check has its part at the end.)
        if made::checking() {
            println!("SKIPPED {name}: VICTORY_HEAP_SYNC_CACHE_CHECK=1 makes every slot the usual way");
            return;
        }
        // (And with the threads' tables on for the process its first parts, which are the shared table's.)
        if made::by_threads() {
            println!("SKIPPED {name}: VICTORY_HEAP_SYNC_CACHE=thread keeps the records by thread");
            return;
        }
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
        // (As a list's recording has it: what its lookups pin is collected. The slot written from what
        // was kept asks no lookup, and pins the wrap all the same.)
        let wrap = crate::metal::memory::translate(data + 0x100, 1).expect("wrapped").handle;
        assert_eq!(kept.wrap_handle, wrap);
        let ((), pins) = crate::metal::memory::collecting(|| {
            sync();
        });
        assert!(pins.holds(wrap), "the wrap of a slot written from what was kept is not pinned");
        drop(pins);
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

        // `VICTORY_HEAP_SYNC_CACHE_CHECK=1`: a slot found kept is made the usual way and compared with
        // what was kept. What is kept right: no difference. What is kept wrong (the mark): the slot is
        // right all the same, one difference is counted, and the record is kept anew as made.
        // (Slots 3 and 4 were written above: emptied first, so that naming the record changes them.)
        for slot in [3, 4] {
            // SAFETY: the tag of a record inside `records`.
            unsafe { ((records + slot * 16) as *mut u32).write(0) };
        }
        sync();
        assert_eq!((heap.keys[3].load(Ordering::Acquire), heap.keys[4].load(Ordering::Acquire)), (0, 0));
        made::TEST_CHECK.store(true, Ordering::Relaxed);
        let [.., before] = made::take_checked();
        record(3);
        sync();
        assert_eq!(entry_at(3), again);
        let [.., same] = made::take_checked();
        assert_eq!(same, before, "what was kept right differed");
        made::put(made::Made { entry: Entry { metadata: 64, ..kept.entry }, ..kept });
        record(4);
        sync();
        assert_eq!(entry_at(4), again, "written from what was kept, with the check on");
        let [.., after] = made::take_checked();
        assert_eq!(after, before + 1, "the wrong record kept was not counted");
        assert_eq!(made::get(key, &mut stale).expect("kept anew by the usual way").entry, again);
        made::TEST_CHECK.store(false, Ordering::Relaxed);
        let line = made::line(10.0, 25, [30, 640], Some([400, 1, 2, 3]));
        assert_eq!(
            line,
            "heap sync cache (VICTORY_HEAP_SYNC_CACHE=1): slots written from what was kept pinned 2.5 wraps a frame that their segment had \
             not pinned; places may have moved 3.0 times a frame, wraps or spans went 64.0 times a frame; check \
             (VICTORY_HEAP_SYNC_CACHE_CHECK=1): 40 slots a frame found kept and made the usual way, 1 of them not as kept (3 since the start), \
             2 the same memory by another span"
        );
        assert!(made::line(10.0, 0, [0, 0], None).ends_with("wraps or spans went 0.0 times a frame"));

        // `VICTORY_HEAP_SYNC_CACHE=thread`: the record is kept by this thread when its slot is made, a
        // slot that names it again is written from that (the mark), and once a wrap has gone nothing
        // the thread kept is written: the slot is made from the wrap that came.
        made::TEST_THREAD.store(true, Ordering::Relaxed);
        record(5);
        sync();
        assert_eq!(entry_at(5), again);
        let by_thread = made::get(key, &mut stale).expect("kept by the thread that made the slot");
        // (The wrap that came after the first was released.)
        let wrap_now = crate::metal::memory::translate(data + 0x100, 1).expect("wrapped").handle;
        assert_eq!((by_thread.entry, by_thread.wrap_handle), (again, wrap_now));
        // (Another test's wrap released or resource freed between the keeping and the sync lets go
        // all this thread keeps, by the switch's own rule: tried again then, in a heap of its own.)
        let made_in_a_new_heap = || {
            let heap = MetalHeap::new(false, 8).expect("a view heap");
            heap.sync_ranges(&[(0, 8)], records, 16);
            // SAFETY: inside the heap's entries, its first slot.
            unsafe { heap.entries.read() }
        };
        let written_marked = |mark: u64| {
            (0..8).any(|_| {
                let mut stale = 0;
                let Some(kept) = made::get(key, &mut stale) else {
                    made_in_a_new_heap();
                    return false;
                };
                let marked = Entry { metadata: mark, ..kept.entry };
                made::put(made::Made { entry: marked, ..kept });
                made_in_a_new_heap() == marked
            })
        };
        assert!(written_marked(32), "not written from what the thread kept");
        crate::metal::memory::unwrap(data as usize, 0);
        crate::metal::memory::wrap(data as usize, 1 << 16);
        record(7);
        sync();
        assert_eq!((entry_at(7).gpu, entry_at(7).metadata), (gpu_now(), 256), "written from what the thread kept of a wrap released");
        made::TEST_THREAD.store(false, Ordering::Relaxed);

        // `VICTORY_HEAP_SYNC_CACHE=thread2`: the same by the ring of wraps released: kept when the slot
        // is made, written from what is kept (the mark), and made anew once its own wrap has gone.
        made::TEST_THREAD2.store(true, Ordering::Relaxed);
        let usual = made_in_a_new_heap();
        assert_eq!((usual.gpu, usual.metadata), (gpu_now(), 256));
        assert!(written_marked(48), "not written from what the thread kept");
        crate::metal::memory::unwrap(data as usize, 0);
        crate::metal::memory::wrap(data as usize, 1 << 16);
        assert_eq!(made::get(key, &mut stale), None, "kept after its wrap was released");
        let anew = made_in_a_new_heap();
        assert_eq!((anew.gpu, anew.metadata), (gpu_now(), 256), "written from what the thread kept of a wrap released");
        made::TEST_THREAD2.store(false, Ordering::Relaxed);

        drop(heap);
        crate::metal::memory::unwrap(data as usize, 0);
        for at in [data, records] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// The tests of `VICTORY_HEAP_SYNC_TYPED=1`: the records kept by thread by
    /// the ring of wraps released, typed views too, for the process while
    /// this lives (and `made::RING_TESTS` held); then as it was. A wrap of
    /// ours over the first half of `data`'s 128 KiB; `bare` has none.
    struct TypedRig {
        _alone: std::sync::MutexGuard<'static, ()>,
        was_on: bool,
        data: u64,
        records: u64,
        bare: u64,
    }

    impl TypedRig {
        fn new(name: &str) -> Option<Self> {
            if crate::metal::metal().is_none() {
                println!("SKIPPED {name}: no Metal bridge");
                return None;
            }
            let alone = made::RING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
            if made::checking() || made::by_thread() {
                println!("SKIPPED {name}: another mode of VICTORY_HEAP_SYNC_CACHE is on for the process");
                return None;
            }
            // SAFETY: fresh allocations of ours.
            let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 2 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
            let (data, records, bare) = (alloc(), alloc(), alloc());
            crate::metal::memory::wrap(data as usize, 1 << 16);
            let was_on = made::TEST_ON.swap(true, Ordering::Relaxed);
            made::TEST_THREAD2.store(true, Ordering::Relaxed);
            made::TEST_TYPED.store(2, Ordering::Relaxed);
            Some(Self { _alone: alone, was_on, data, records, bare })
        }

        /// The record of a typed view of `count` texels of `format` from the
        /// `first` one, of a placed buffer at `at`, written for slot `slot`:
        /// its key.
        fn record(&self, slot: u64, at: u64, unordered: bool, format: u32, first: u32, count: u32) -> u64 {
            let mut resource = [0u32; 14];
            (resource[0], resource[4]) = (1, 0x8000);
            let mut desc = [0u32; 16];
            (desc[0], desc[1]) = (format, 1);
            if unordered {
                (desc[2], desc[4]) = (first, count);
            } else {
                (desc[2], desc[4], desc[6]) = (0x1688, first, count);
            }
            (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
            let [i, generation] = super::super::inline::words(&View::Placed(unordered, resource, desc), true).expect("named whole in its record");
            // SAFETY: inside `records`, 16 bytes a record.
            unsafe { ((self.records + slot * 16) as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
            u64::from(generation) << 32 | u64::from(i)
        }

        /// A new heap whose eight slots are made from the records.
        fn heap(&self) -> Arc<MetalHeap> {
            let heap = MetalHeap::new(false, 8).expect("a view heap");
            heap.sync_ranges(&[(0, 8)], self.records, 16);
            heap
        }
    }

    impl Drop for TypedRig {
        fn drop(&mut self) {
            made::TEST_TYPED.store(0, Ordering::Relaxed);
            made::TEST_THREAD2.store(false, Ordering::Relaxed);
            made::TEST_CHECK.store(false, Ordering::Relaxed);
            made::TEST_ON.store(self.was_on, Ordering::Relaxed);
            crate::metal::memory::unwrap(self.data as usize, 0);
            for at in [self.data, self.records, self.bare] {
                // SAFETY: ours, no longer used.
                unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
            }
        }
    }

    /// What is written of slot `slot`: its entry, address words, stride,
    /// key, wrap and stand-in.
    fn slot_written(heap: &MetalHeap, slot: usize) -> (Entry, [u32; 4], u32, u64, u64, u64) {
        // SAFETY: inside the heap's entries and tables, a slot of the eight.
        unsafe {
            (
                heap.entries.add(slot).read(),
                heap.memory.as_ref().expect("tables").1.at.cast::<[u32; 4]>().add(slot).read(),
                heap.strides.as_ref().expect("strides").at.cast::<u32>().add(slot).read(),
                heap.keys[slot].load(Ordering::Acquire),
                heap.slot_wraps[slot].load(Ordering::Relaxed),
                heap.slot_nulls[slot].load(Ordering::Relaxed),
            )
        }
    }

    /// `step` until it answers, for up to ten seconds: another test's
    /// resource released meanwhile lets go all a thread keeps, by the
    /// switch's own rule.
    fn until_kept<T>(mut step: impl FnMut() -> Option<T>) -> Option<T> {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(done) = step() {
                return Some(done);
            }
            if std::time::Instant::now() >= until {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    const RGBA32_FLOAT: u32 = 2;
    const RGBA32_UINT: u32 = 3;
    const RGB32_FLOAT: u32 = 6;
    const R32_FLOAT: u32 = 41;

    /// mac (`VICTORY_HEAP_SYNC_TYPED=1`): a typed view all of which one wrap
    /// holds is kept by its record, and a slot of the same record is written
    /// from that (told by a mark on what is kept), its wrap pinned and all
    /// else as the usual way writes it; one address in two formats is two
    /// records. Once the wrap is released what was kept is found no more,
    /// and the slot is made from the wrap that came to the same address.
    #[test]
    fn a_typed_view_is_written_from_what_its_record_was_made_until_its_wrap_goes() {
        let name = "a_typed_view_is_written_from_what_its_record_was_made_until_its_wrap_goes";
        let Some(rig) = TypedRig::new(name) else { return };
        let keys = [
            rig.record(0, rig.data + 0x1000, false, RGBA32_FLOAT, 4, 32),
            rig.record(1, rig.data + 0x1000, false, RGBA32_UINT, 4, 32),
            rig.record(2, rig.data + 0x2000, true, RGBA32_UINT, 2, 16),
        ];
        assert!(keys[0] != keys[1] && keys[1] != keys[2], "{name}: one record for two views");
        let place = |at: u64| crate::metal::memory::translate(at, 1).expect("wrapped");
        let mut stale = 0;
        for (slot, (key, at, bytes)) in keys.into_iter().zip([(0x1040u64, 512u64), (0x1040, 512), (0x2020, 256)]).map(|(k, (a, b))| (k, a, b)).enumerate() {
            let stand = stand_in(if slot == 0 { RGBA32_FLOAT } else { RGBA32_UINT }).expect("a stand-in");
            let written = until_kept(|| {
                let usual = slot_written(&rig.heap(), slot);
                let kept = made::get(key, &mut stale)?;
                assert_eq!((usual.0.gpu, usual.0.metadata), (place(rig.data + at).gpu, bytes), "{name}: slot {slot}");
                assert!(usual.0.view != 0 && usual.0.view != stand, "{name}: slot {slot} has no texture buffer of its own");
                assert_eq!((kept.entry, kept.words, kept.stride, kept.key, kept.wrap_id, kept.null_view), usual, "{name}: slot {slot}");
                assert!(kept.typed && kept.wrap_id != 0);
                assert_eq!((kept.named, kept.wrap_handle), ((rig.data + at, bytes), place(rig.data + at).handle));
                assert_eq!(kept.null_view, stand, "{name}: slot {slot}: the stand-in of its format's kind");
                made::put(made::Made { entry: Entry { metadata: 48, ..kept.entry }, ..kept });
                let (heap, pins) = crate::metal::memory::collecting(|| rig.heap());
                let marked = slot_written(&heap, slot);
                if marked.0.metadata != 48 {
                    return None;
                }
                assert!(pins.holds(kept.wrap_handle), "{name}: slot {slot}: the wrap is not pinned");
                assert_eq!((marked.0.gpu, marked.0.view), (usual.0.gpu, usual.0.view));
                assert_eq!((marked.1, marked.2, marked.3, marked.4, marked.5), (usual.1, usual.2, usual.3, usual.4, usual.5), "{name}: slot {slot}");
                Some(usual)
            });
            assert!(written.is_some(), "{name}: slot {slot} is not written from what was kept");
        }
        // Two formats at one address: two texture buffers.
        let both = rig.heap();
        assert_ne!(slot_written(&both, 0).0.view, slot_written(&both, 1).0.view, "{name}: one texture buffer for two formats");

        // The wrap goes, and another comes to the same address: the marked records are found no more.
        let old = until_kept(|| {
            rig.heap();
            let kept = made::get(keys[0], &mut stale)?;
            made::put(made::Made { entry: Entry { metadata: 48, ..kept.entry }, ..kept });
            made::get(keys[0], &mut stale)
        })
        .expect("kept");
        crate::metal::memory::unwrap(rig.data as usize, 0);
        assert_eq!(slot_written(&both, 0).3, FORGOTTEN_KEY, "{name}: a slot still names the wrap released");
        assert_ne!(slot_written(&both, 0).0.view, old.entry.view, "{name}: a slot names a texture buffer given back");
        assert!(!wrap_has_views(old.wrap_id), "{name}: the wrap's texture buffers are not given back with it");
        for key in keys {
            assert_eq!(made::get(key, &mut stale), None, "{name}: kept after its wrap was released");
        }
        // No wrap there: the stand-in, not kept.
        let none = slot_written(&rig.heap(), 0);
        assert_eq!((none.0.view, none.4), (stand_in(RGBA32_FLOAT).expect("a stand-in"), 0));
        assert_eq!(made::get(keys[0], &mut stale), None);
        crate::metal::memory::wrap(rig.data as usize, 1 << 16);
        let anew = slot_written(&rig.heap(), 0);
        assert_eq!((anew.0.gpu, anew.0.metadata), (place(rig.data + 0x1040).gpu, 512), "{name}: written from what was kept of a wrap released");
        assert_ne!(anew.4, old.wrap_id);
        assert_ne!(anew.4, 0);
    }

    /// mac (`VICTORY_HEAP_SYNC_TYPED=1`): a typed view read through a shadow
    /// copy (three channels, or an offset Metal does not take), one its wrap
    /// ends inside, one with no wrap and one no texture buffer is made for
    /// are not kept, and counted by why. A shadow's slot made again copies
    /// the title's memory again (`VICTORY_SHADOW_TYPED_REFILL=1`).
    #[test]
    fn a_typed_view_of_a_shadow_or_part_of_a_wrap_is_not_kept() {
        let name = "a_typed_view_of_a_shadow_or_part_of_a_wrap_is_not_kept";
        let Some(rig) = TypedRig::new(name) else { return };
        let floats = (rig.data + 0x3000) as *mut f32;
        // SAFETY: inside `data`, twelve floats of ours.
        let fill = |from: f32| (0..12).for_each(|i| unsafe { floats.add(i).write_volatile(from + i as f32) });
        fill(100.0);
        let keys = [
            rig.record(0, rig.data + 0x3000, false, RGB32_FLOAT, 0, 4),
            rig.record(1, rig.data + 0x3000, false, R32_FLOAT, 1, 8),
            rig.record(2, rig.data + 0xff00, false, RGBA32_FLOAT, 0, 32),
            rig.record(3, rig.bare + 0x1000, false, RGBA32_FLOAT, 0, 32),
            // (A three-channel format is not taken for a view that is written.)
            rig.record(4, rig.data + 0x3000, true, RGB32_FLOAT, 0, 4),
        ];
        let _ = made::take_typed();
        let heap = rig.heap();
        let counts = made::take_typed()[0].1;
        for (n, least) in [(made::typed::SHADOW, 2), (made::typed::CUT, 1), (made::typed::NO_WRAP, 1), (made::typed::REFUSED, 1)] {
            // (Other tests' heaps may make slots meanwhile: at least these.)
            assert!(counts[made::TYPED_LEFT + usize::from(n - made::typed::WHOLE)] >= least, "{name}: why {n}: {counts:?}");
        }
        let mut stale = 0;
        for (slot, key) in keys.into_iter().enumerate() {
            assert_eq!(slot_written(&heap, slot).3, key, "{name}: slot {slot} is not written");
            assert_eq!(made::get(key, &mut stale), None, "{name}: slot {slot} is kept");
        }
        // What the shaders read of the two shadows: their buffers' memory.
        let shadow = |slot: usize| {
            let (view, wrap) = (slot_written(&heap, slot).0.view, slot_written(&heap, slot).4);
            let guard = SHADOW_TYPED.read().unwrap_or_else(|e| e.into_inner());
            let s = guard.as_ref().and_then(|m| m.get(&wrap)).and_then(|w| w.values().find(|s| s.resource_id == view)).expect("a shadow");
            let cpu = s.buf_cpu.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: a live shared buffer of at least 64 KiB. Refills are excluded.
            unsafe { (*cpu as *const [f32; 8]).read_volatile() }
        };
        assert_eq!(shadow(0), [100.0, 101.0, 102.0, 1.0, 103.0, 104.0, 105.0, 1.0]);
        assert_eq!(shadow(1), std::array::from_fn(|i| 101.0 + i as f32));
        if !shadow_refill() {
            println!("{name}: VICTORY_SHADOW_TYPED_REFILL is off: the second copy is not looked at");
            return;
        }
        fill(500.0);
        rig.heap();
        assert_eq!(shadow(0), [500.0, 501.0, 502.0, 1.0, 503.0, 504.0, 505.0, 1.0], "{name}: old data in a slot made again");
        assert_eq!(shadow(1), std::array::from_fn(|i| 501.0 + i as f32), "{name}: old data in a slot made again");
    }

    /// mac (`VICTORY_HEAP_SYNC_TYPED=1` with
    /// `VICTORY_HEAP_SYNC_CACHE_CHECK=1`): a typed record kept right differs
    /// in nothing; one kept wrong is told, and the slot is right all the same.
    #[test]
    fn the_check_tells_a_typed_view_kept_wrong() {
        let name = "the_check_tells_a_typed_view_kept_wrong";
        let Some(rig) = TypedRig::new(name) else { return };
        let key = rig.record(0, rig.data + 0x1000, false, RGBA32_FLOAT, 4, 32);
        let mut stale = 0;
        let told = until_kept(|| {
            made::TEST_CHECK.store(false, Ordering::Relaxed);
            let usual = slot_written(&rig.heap(), 0);
            let kept = made::get(key, &mut stale)?;
            made::TEST_CHECK.store(true, Ordering::Relaxed);
            let [.., before] = made::take_checked();
            assert_eq!(slot_written(&rig.heap(), 0), usual);
            let [checked, .., same] = made::take_checked();
            assert_eq!(same, before, "{name}: what was kept right differed");
            // (Another texture buffer's number, as a record kept past its wrap would have.)
            made::put(made::Made { entry: Entry { view: kept.null_view, ..kept.entry }, ..kept });
            assert_eq!(slot_written(&rig.heap(), 0), usual, "{name}: written from what was kept, with the check on");
            let [.., after] = made::take_checked();
            (checked >= 1 && after == before + 1).then_some(())
        });
        assert!(told.is_some(), "{name}: the wrong record kept was not counted");
    }

    /// mac (`VICTORY_HEAP_SYNC_CACHE_CHECK=1`): a range across wraps kept by
    /// one span and found through a nearer one later is the same memory while
    /// the first is there: counted apart, not as a record kept wrong. With
    /// the first span its record goes.
    #[test]
    fn the_check_counts_another_span_of_the_same_memory_apart() {
        let name = "the_check_counts_another_span_of_the_same_memory_apart";
        let Some(rig) = TypedRig::new(name) else { return };
        const PART: u64 = 1 << 16;
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 4 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        for i in 0..4 {
            crate::metal::memory::wrap((at + i * PART) as usize, PART as usize);
        }
        let place_of = |va: u64, len: u64| crate::metal::memory::translate(va, len).expect("wrapped");
        // A span over the first three wraps, and 512 bytes across the second and the third.
        let first = place_of(at, 3 * PART);
        let (va, len) = (at + 2 * PART - 0x100, 512u32);
        let [i, generation] = super::super::inline::words(&View::Constant(va, len), false).expect("a constant buffer view named whole");
        // SAFETY: inside `records`, 16 bytes a record.
        unsafe { (rig.records as *mut [u32; 3]).write([VIEW_TAG, i, generation]) };
        let key = u64::from(generation) << 32 | u64::from(i);
        let mut stale = 0;
        let kept = until_kept(|| {
            rig.heap();
            made::get(key, &mut stale)
        })
        .expect("kept");
        assert_eq!((kept.wrap_id, kept.entry.gpu), (first.wrap_id, first.gpu + (va - at)), "{name}: not by the first span");
        // One over the last three begins nearer to it, and is what a lookup takes from now on.
        let nearer = place_of(at + PART, 3 * PART);
        assert_ne!((nearer.wrap_id, nearer.gpu + (va - at - PART)), (kept.wrap_id, kept.entry.gpu));
        assert_eq!(place_of(va, u64::from(len)).wrap_id, nearer.wrap_id);
        made::TEST_CHECK.store(true, Ordering::Relaxed);
        let apart = until_kept(|| {
            made::put(kept);
            let [.., before] = made::take_checked();
            assert_eq!(slot_written(&rig.heap(), 0).4, nearer.wrap_id);
            let [_, _, by_another, after] = made::take_checked();
            assert_eq!(after, before, "{name}: the same memory by another span counted as kept wrong");
            (by_another >= 1).then_some(())
        });
        assert!(apart.is_some(), "{name}: not counted");
        // The first wrap goes, the first span with it, and what was kept by that.
        made::put(kept);
        crate::metal::memory::unwrap(at as usize, PART as usize);
        assert_eq!(crate::metal::memory::named_by(kept.wrap_id, va as usize, len as usize), None);
        assert_eq!(made::get(key, &mut stale), None, "{name}: kept after its span went");
        crate::metal::memory::unwrap(at as usize, 4 << 16);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// mac: without `VICTORY_HEAP_SYNC_TYPED=1` (and in half A of
    /// `VICTORY_METAL_AB=typed`) a typed view is not kept, one kept before is
    /// not taken, and the slot is the same.
    #[test]
    fn without_the_switch_no_typed_view_is_kept_or_taken() {
        let name = "without_the_switch_no_typed_view_is_kept_or_taken";
        let Some(rig) = TypedRig::new(name) else { return };
        let key = rig.record(0, rig.data + 0x1000, false, RGBA32_FLOAT, 4, 32);
        let mut stale = 0;
        let (usual, kept) = until_kept(|| Some((slot_written(&rig.heap(), 0), made::get(key, &mut stale)?))).expect("kept with the switch");
        made::put(made::Made { entry: Entry { metadata: 48, ..kept.entry }, ..kept });
        made::TEST_TYPED.store(1, Ordering::Relaxed);
        assert_eq!(made::get(key, &mut stale), None, "{name}: a record kept before is taken");
        // (A sync first: what this thread counted for the findings above is poured out at its end.)
        rig.heap();
        let _ = made::take_typed();
        assert_eq!(slot_written(&rig.heap(), 0), usual);
        let counts = made::take_typed()[0].1;
        assert_eq!((counts[made::TYPED_FOUND], counts[made::TYPED_KEPT]), (0, 0), "{name}: {counts:?}");
        assert!(counts[made::TYPED_LEFT] >= 1, "{name}: {counts:?}");
        // Nothing was kept in the place of the marked one: with the switch again it is still that, or let go.
        made::TEST_TYPED.store(2, Ordering::Relaxed);
        assert!(made::get(key, &mut stale).is_none_or(|m| m.entry.metadata == 48), "{name}: kept without the switch");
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

    /// mac (`VICTORY_HEAP_SYNC_STATS=1`): a heap sync makes the same slots with
    /// its counts of view records made lately and its timings of every 64th
    /// slot as without; with it it has counted and timed, without it not.
    #[test]
    fn a_heap_sync_makes_the_same_slots_with_its_detail_counted_and_without() {
        use crate::metal::upload_stats::{DETAIL_TEST, kind_timer};
        let name = "a_heap_sync_makes_the_same_slots_with_its_detail_counted_and_without";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        const SLOTS: u32 = 700;
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, records) = (alloc(), alloc());
        crate::metal::memory::wrap(data as usize, 1 << 16);
        // Constant buffer views, each 64 bytes further in; every seventh slot cleared, every eleventh no view.
        for slot in 0..u64::from(SLOTS) {
            let [i, generation] = super::super::inline::words(&View::Constant(data + slot * 64, 64), false).expect("named whole");
            let record = if slot % 7 == 3 { [VIEW_TAG, 0, 0] } else if slot % 11 == 5 { [0, i, generation] } else { [VIEW_TAG, i, generation] };
            // SAFETY: inside `records`, 16 bytes a record.
            unsafe { ((records + slot * 16) as *mut [u32; 3]).write(record) };
        }
        // (On a thread of its own: the switch and the count of makings are a thread's.)
        let made = |detail: bool| {
            std::thread::scope(|s| {
                s.spawn(move || {
                    DETAIL_TEST.set(Some(detail));
                    let heap = MetalHeap::new(false, 1024).expect("a view heap");
                    // Twice: the second finds every slot as it is.
                    heap.sync_ranges(&[(0, SLOTS)], records, 16);
                    heap.sync_ranges(&[(0, SLOTS)], records, 16);
                    // SAFETY: inside the heap's entries.
                    let slots: Vec<(Entry, u64, u64)> = (0..SLOTS as usize)
                        .map(|s| (unsafe { heap.entries.add(s).read() }, heap.keys[s].load(Ordering::Acquire), heap.slot_wraps[s].load(Ordering::Relaxed)))
                        .collect();
                    // Whether this thread's makings were counted for the timing: the next 64 have one timed.
                    (slots, (0..64).any(|_| kind_timer().is_some()))
                })
                .join()
                .unwrap()
            })
        };
        let (with, timed) = made(true);
        let (without, untimed) = made(false);
        assert!(timed && !untimed);
        assert_eq!(with, without);
        let views = with.iter().filter(|s| s.1 != 0).count();
        assert!(views > 500 && views < SLOTS as usize, "{views} views, the rest cleared");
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

    #[test]
    fn a_first_depth_writer_cannot_be_put_off_past_its_barrier() {
        if crate::metal::metal().is_none() {
            println!("SKIPPED a_first_depth_writer_cannot_be_put_off_past_its_barrier: no Metal bridge");
            return;
        }
        let map = crate::resource::test_texture_flags(16, 16, 55, 1, 6);
        let tex = crate::metal::texture::texture(map).unwrap();
        assert!(tex.twin_newer().is_none());
        assert!(MetalHeap::texture_uses(map, 0, false).is_ok());
        assert!(matches!(MetalHeap::texture_uses(map, 0, true), Err(crate::put_off::After::Texture)));
        assert!(tex.twin_newer().is_none(), "no allocation in the busy-lock probe");
        assert!(tex.depth_twin().is_some());
        let usage = MetalHeap::texture_uses(map, 0, true).ok().unwrap();
        let (existing, writes) = usage.depth.unwrap();
        assert!(writes && Arc::ptr_eq(&tex, &existing));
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

    /// Sampling a typed mip of a typeless texture can use an existing
    /// integer view. A missing, stale or cleared entry is not that view.
    #[test]
    fn glass_resolves_the_mirrored_integer_mip() {
        use crate::metal::{format::mtl, texture};
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED glass_resolves_the_mirrored_integer_mip: no Metal bridge");
            return;
        };
        let _alone = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let resource = crate::resource::test_texture_written_mips(640, 360, 60, 2);
        let desc = [62u32, 4, 0x1688, 0, 1, 1, 0, 0, 0, 0];
        let mut slot = [0u32; 8];
        let at = slot.as_mut_ptr() as u64;
        crate::descriptor::create_srv(std::ptr::null(), resource, &desc, at);
        let (_pin, key) = crate::descriptor::view_and_key(at).unwrap();
        assert_eq!(h.settled_view(2, key), None);
        assert_eq!(h.glass_slot(2), None);
        h.mirror(2, at);
        let id = h.settled_view(2, key).expect("settled");
        assert_eq!(h.glass_slot(2), Some(id));
        assert!(h.glass_slot(8).is_none());
        let tex = texture::texture_made(resource, 62).flatten().expect("existing backing");
        assert_eq!(texture::shadow_view(&tex, id), Some((mtl::R8_UINT, 1, 0)));
        use crate::list::metal::{glass_binding_for_test, glass_register};
        glass_register(&tex, id);
        let (token, width, height, bytes) = glass_binding_for_test(id).unwrap();
        assert_eq!((width, height, bytes), (320, 180, 1));
        assert_ne!(token, 0);
        glass_register(&tex, id);
        assert_eq!(glass_binding_for_test(id).unwrap().0, token);
        assert!(glass_binding_for_test(0).is_none());
        assert_eq!(texture::shadow_view(&tex, 0), None);
        assert_eq!(h.settled_view(2, key ^ 1), None);
        assert_eq!(h.glass_slot(2), Some(id));
        assert_eq!(h.settled_view(8, key), None);
        h.mirror(2, [0u32; 8].as_ptr() as u64);
        assert_eq!(h.settled_view(2, key), None);
        assert_eq!(h.glass_slot(2), None);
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
    fn a_delayed_shadow_lookup_preserves_a_newer_stamp() {
        let stamp = AtomicU64::new(3);
        let delayed_epoch = 4;
        // The slot the newer lookup will write was already scanned.
        mark_shadow_used(&stamp, 5);
        mark_shadow_used(&stamp, delayed_epoch);
        assert_eq!(stamp.load(Ordering::Acquire), 5);
        mark_shadow_used(&stamp, 5);
        mark_shadow_used(&stamp, 6);
        assert_eq!(stamp.load(Ordering::Acquire), 6);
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
    fn a_shadow_block_hint_never_replaces_the_normal_walk() {
        for count in [0usize, 1, 255, 256, 257, 513, 327_936, 1_245_184] {
            for hint in [None, Some(0), Some(1), Some(256), Some(327_680), Some(count), Some(usize::MAX)] {
                let mut blocks = shadow_blocks(count, hint);
                if let Some(at) = hint.filter(|&at| at < count && at.is_multiple_of(256)) {
                    assert_eq!(blocks.next(), Some((at, true)));
                }
                // Missing, moved or busy: no gap in the ordinary pass.
                assert!(blocks.eq((0..count).step_by(256).map(|at| (at, false))));
            }
        }
        let examined = shadow_blocks(1_245_184, Some(327_680)).next();
        assert_eq!(examined, Some((327_680, true)));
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

    /// The rig of the tests of `VICTORY_TYPED_VIEW_SWEEP`, and its wrap's
    /// number; none (said) where the switch itself is on for the process, for
    /// its sweeps would come between.
    fn sweep_rig(name: &str) -> Option<(TypedRig, u64)> {
        if typed_sweep::mode() != typed_sweep::Mode::Off {
            println!("SKIPPED {name}: VICTORY_TYPED_VIEW_SWEEP is on for the process");
            return None;
        }
        let rig = TypedRig::new(name)?;
        let wrap_id = crate::metal::memory::translate(rig.data, 1).expect("wrapped").wrap_id;
        Some((rig, wrap_id))
    }

    /// mac (`VICTORY_TYPED_VIEW_SWEEP`): a thread looks a typed view up and
    /// stands before it keeps the record; a sweep begins; the thread keeps
    /// the record and writes its slot; the slot is written again; the sweep
    /// goes over the slots and lets the view go; the thread makes another
    /// slot of the same record. That slot names a view that is there. With
    /// the comparison at the keeping left out it names the one let go: that
    /// is what the comparison is for, and that this test would tell.
    #[test]
    fn a_record_looked_up_before_a_sweep_and_kept_in_it_names_no_view_let_go() {
        let name = "a_record_looked_up_before_a_sweep_and_kept_in_it_names_no_view_let_go";
        let Some((rig, wrap_id)) = sweep_rig(name) else { return };
        // (The maker stands with `BUILDING` held shared.)
        let _building = BUILDING_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        // One record, for slots 0 and 1.
        let keys = [0, 1].map(|slot| rig.record(slot, rig.data + 0x1000, false, RGBA32_FLOAT, 4, 32));
        assert_eq!(keys[0], keys[1]);
        let records = rig.records;
        /// The comparison back in, whatever the test's end.
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                made::TEST_KEEP_STALE.store(false, Ordering::Relaxed);
            }
        }
        let _back = Back;
        const LONG: std::time::Duration = std::time::Duration::from_secs(20);
        // The views of the first and the second slot, and whether the second's is there.
        let run = |keep_stale: bool| -> (u64, u64, bool) {
            use std::sync::mpsc::channel;
            made::TEST_KEEP_STALE.store(keep_stale, Ordering::Relaxed);
            let heap = MetalHeap::new(false, 8).expect("a view heap");
            let (found, is_found) = channel::<()>();
            let (go, may_go) = channel::<()>();
            let (wrote, is_written) = channel::<()>();
            let (again, may_again) = channel::<()>();
            let (began, has_begun) = channel::<()>();
            let (walk, may_walk) = channel::<()>();
            let first = std::thread::scope(|scope| {
                let of_maker = heap.clone();
                let maker = scope.spawn(move || {
                    *AT_ENTRY.lock().unwrap_or_else(|e| e.into_inner()) = Some((
                        std::thread::current().id(),
                        Box::new(move || {
                            let _ = found.send(());
                            let _ = may_go.recv_timeout(LONG);
                        }),
                    ));
                    of_maker.sync_ranges(&[(0, 1)], records, 16);
                    let _ = wrote.send(());
                    may_again.recv_timeout(LONG).expect("the sweep is over");
                    of_maker.sync_ranges(&[(1, 2)], records, 16);
                });
                // 1. The view is found; the thread stands under its slot's lock.
                is_found.recv_timeout(LONG).expect("the slot is being made");
                // 2. The sweep's first two steps.
                *typed_sweep::AT_FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
                    let _ = began.send(());
                    let _ = may_walk.recv_timeout(LONG);
                }));
                let sweeper = scope.spawn(move || typed_sweep::sweep(typed_sweep::Mode::Sweep(1), Some(wrap_id)));
                has_begun.recv_timeout(LONG).expect("the sweep has begun");
                // 3. The record is kept, or not, and the slot written; 4. the slot names it no more.
                go.send(()).expect("the maker");
                is_written.recv_timeout(LONG).expect("the slot is written");
                let first = heap.entry_at(0).view;
                assert!(typed_sweep::tests_state(wrap_id, first).0, "{name}: the first slot's view is not there before the walk");
                heap.set(0, Entry::default(), false, None);
                // 5. The walk, and what no slot names goes.
                walk.send(()).expect("the sweeper");
                let told = sweeper.join().expect("the sweep");
                assert!(told.gone >= 1, "{name}: {told:?}");
                assert!(!typed_sweep::tests_state(wrap_id, first).0, "{name}: the view no slot names is still there");
                // 6. Another slot of the same record, by the same thread.
                again.send(()).expect("the maker");
                maker.join().expect("the maker");
                first
            });
            let second = heap.entry_at(1).view;
            (first, second, typed_sweep::tests_state(wrap_id, second).0)
        };
        for _ in 0..20 {
            let (first, second, there) = run(false);
            assert!(there && second != first, "{name}: the second slot names a view let go");
        }
        // (Another test's resource released meanwhile lets the thread's record go too: asked again.)
        let named_gone = until_kept(|| {
            let (first, second, there) = run(true);
            (second == first && !there).then_some(())
        });
        assert!(named_gone.is_some(), "{name}: without the comparison nothing is told, so the test tells nothing");
    }

    /// mac (`VICTORY_TYPED_VIEW_SWEEP`): what a thread kept before a sweep is
    /// not taken after it; a view stays that is named by a slot, by what the
    /// GPU is yet to write alone, or looked up while the sweep runs; else it
    /// goes, once, and with its wrap if that goes first. `count` lets none go.
    #[test]
    fn a_typed_view_no_slot_names_is_swept_once() {
        let name = "a_typed_view_no_slot_names_is_swept_once";
        let Some((rig, wrap_id)) = sweep_rig(name) else { return };
        use typed_sweep::{Mode, sweep, tests_state};
        let records = rig.records;
        for slot in 0..8 {
            rig.record(slot, rig.data + 0x1000, false, RGBA32_FLOAT, 4, 32);
        }
        let h = MetalHeap::new(false, 8).expect("a view heap");
        let make = |slot: u32| {
            h.sync_ranges(&[(slot, slot + 1)], records, 16);
            h.entry_at(slot).view
        };
        let clear = |slot: u32| h.set(slot, Entry::default(), false, None);
        let gone = |mode: Mode| sweep(mode, Some(wrap_id)).gone;
        let id = make(0);
        assert!(tests_state(wrap_id, id).0, "{name}: not in the table");
        assert_eq!(gone(Mode::Sweep(1)), 0, "{name}: named by a slot");
        clear(0);
        assert_eq!((gone(Mode::Count), tests_state(wrap_id, id).0), (1, true), "{name}: counted, not let go");
        // Named by an entry the GPU is yet to write alone, then by one before such a slot's last.
        {
            let _held = crate::metal::queue::hold_late_alone();
            h.set(3, Entry { gpu: 0, view: id, metadata: 0 }, true, None);
            assert_eq!(gone(Mode::Sweep(1)), 0, "{name}: named by a late entry");
            clear(3);
            assert_eq!(gone(Mode::Sweep(1)), 0, "{name}: work may read it before the slot's last is written");
        }
        submit_late();
        assert!(settled(&h, 3));
        // Looked up while the sweep runs, by a slot it finds written with something else again.
        let of_hook = h.clone();
        *typed_sweep::AT_FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
            of_hook.sync_ranges(&[(2, 3)], records, 16);
            of_hook.set(2, Entry::default(), false, None);
        }));
        assert_eq!((gone(Mode::Sweep(1)), tests_state(wrap_id, id).0), (0, true), "{name}: looked up since the sweep began");
        // Named by none: it goes, and waits to be buried. This thread kept its record; it does not take it.
        assert_eq!((gone(Mode::Sweep(1)), tests_state(wrap_id, id)), (1, (false, vec![id])));
        assert_eq!(gone(Mode::Sweep(1)), 0, "{name}: gone once");
        let anew = make(1);
        assert!(anew != id && tests_state(wrap_id, anew).0, "{name}: a slot is written from what was kept before the sweep");
        // The wrap goes before it is buried: given back with it, once.
        assert!(wrap_has_views(wrap_id));
        let mut views = Vec::new();
        typed_sweep::wrap_gone(wrap_id, &mut views);
        typed_sweep::wrap_gone(wrap_id, &mut views);
        assert_eq!((views.len(), tests_state(wrap_id, id).1), (1, vec![]));
        views.into_iter().for_each(crate::metal::memory::bury_view);
        // And buried a few at a time, no more than asked.
        let ids: Vec<u64> = (0..5)
            .map(|k| {
                rig.record(4, rig.data + 0x2000 + 0x100 * k, false, RGBA32_FLOAT, 4, 32);
                make(4)
            })
            .collect();
        clear(1);
        clear(4);
        assert!(gone(Mode::Sweep(1)) >= ids.len());
        let waiting = tests_state(wrap_id, id).1.len();
        assert!(ids.iter().all(|id| tests_state(wrap_id, *id).1.contains(id)));
        // (Not before the next sweep has looked for them once more; one that a slot names then stays, and is told of.)
        typed_sweep::bury_some(1000);
        assert_eq!(tests_state(wrap_id, id).1.len(), waiting, "{name}: buried with no second look");
        // SAFETY: inside the heap's entries; no other thread writes them.
        unsafe { write_entry(h.entries.add(6), Entry { gpu: 0, view: ids[0], metadata: 0 }) };
        let told = sweep(Mode::Sweep(1), Some(wrap_id));
        assert_eq!((told.gone, told.still, told.kept), (0, 1, 1), "{name}: a slot that names one is not told of");
        typed_sweep::bury_some(1000);
        assert_eq!(tests_state(wrap_id, id).1, vec![ids[0]], "{name}: buried though a slot names it, or the others not");
        clear(6);
        for k in 0..4 {
            rig.record(4, rig.data + 0x3000 + 0x100 * k, false, RGBA32_FLOAT, 4, 32);
            make(4);
        }
        clear(4);
        assert_eq!(gone(Mode::Sweep(1)), 4);
        assert_eq!(gone(Mode::Sweep(1)), 0);
        let waiting = tests_state(wrap_id, id).1.len();
        assert_eq!(waiting, 5);
        typed_sweep::bury_some(2);
        assert_eq!(tests_state(wrap_id, id).1.len(), waiting - 2);
        typed_sweep::bury_some(1000);
        assert_eq!(tests_state(wrap_id, id).1.len(), 0);
    }

    /// mac (`VICTORY_TYPED_VIEW_SWEEP=hold`): six threads write their slots
    /// from 2,000 records while sweeps run one after another: no slot takes a
    /// view kept aside, and at the end each names a view of the table.
    #[test]
    fn no_slot_takes_a_view_kept_aside_while_sweeps_run() {
        let name = "no_slot_takes_a_view_kept_aside_while_sweeps_run";
        let Some((rig, wrap_id)) = sweep_rig(name) else { return };
        const THREADS: u32 = 6;
        const SLOTS: u32 = 32;
        const RECORDS: u64 = 2000;
        for k in 0..RECORDS {
            rig.record(k, rig.data, false, RGBA32_FLOAT, k as u32, 4);
        }
        // (Each thread's slots are of a stripe of their own, 256 slots each.)
        let heap = MetalHeap::new(false, 256 * THREADS).expect("a view heap");
        let met = typed_sweep::tests_met();
        let done = std::sync::atomic::AtomicBool::new(false);
        let gone = std::thread::scope(|scope| {
            for t in 0..THREADS {
                let (heap, done, records) = (&heap, &done, rig.records);
                scope.spawn(move || {
                    let mut seed = 0x2545_F491_4F6C_DD1Du64 ^ (u64::from(t) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    while !done.load(Ordering::Acquire) {
                        let mut changed: Vec<(u32, u64)> = (0..SLOTS)
                            .map(|s| {
                                seed ^= seed << 13;
                                seed ^= seed >> 7;
                                seed ^= seed << 17;
                                (256 * t + s, records + seed % RECORDS * 16)
                            })
                            .collect();
                        // (None put off, whatever the process's switch says: each is written here.)
                        heap.sync_indices_with(&mut changed, false);
                    }
                });
            }
            let (mut gone, mut still) = (0, 0);
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let told = typed_sweep::sweep(typed_sweep::Mode::Hold, Some(wrap_id));
                gone += told.gone;
                still += told.still;
            }
            done.store(true, Ordering::Release);
            assert_eq!(still, 0, "{name}: slots still name views kept aside");
            gone
        });
        assert!(gone > 0, "{name}: nothing went, so nothing is told");
        // And a sweep tells of a slot that does name one: written past the look at it, as no code does.
        let aside = typed_sweep::tests_state(wrap_id, 0).1[0];
        // SAFETY: inside the heap's entries; no thread writes them now.
        unsafe { write_entry(heap.entries.add(200), Entry { gpu: 0, view: aside, metadata: 0 }) };
        assert_eq!(typed_sweep::sweep(typed_sweep::Mode::Hold, Some(wrap_id)).still, 1, "{name}: a slot that names one is not told of");
        assert_eq!(typed_sweep::tests_met(), met, "{name}: slots took views kept aside ({gone} went)");
        for slot in (0..THREADS).flat_map(|t| 256 * t..256 * t + SLOTS) {
            let id = heap.entry_at(slot).view;
            assert!(typed_sweep::tests_state(wrap_id, id).0, "{name}: slot {slot} names a view that is not there");
        }
    }

    /// Reads typed views through a heap's slots on the GPU (typed-test.hlsl).
    #[cfg(victory_dxc_metal)]
    struct TexelReader {
        pipeline: crate::metal::ComputePipeline,
        data: u64,
        uav: u64,
        out: u64,
        slots: u32,
    }

    #[cfg(victory_dxc_metal)]
    impl TexelReader {
        /// For views of `data`; slots `slots` and the next of `heap` are the shader's own. None (said) without the
        /// shader converter.
        fn new(name: &str, data: u64, heap: &MetalHeap, slots: u32) -> Option<Self> {
            use victory_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
            let layout = RootLayout {
                params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
                samplers: Vec::new(),
                flags: RootLayout::flags_for(true),
            };
            let container = with_root_signature(TYPED, &layout.serialize()).expect("container");
            let m = crate::metal::metal()?;
            let pipeline = match m.compute_pipeline(&container) {
                Ok(p) => p,
                Err(e) if e.contains("VICTORY_MSC_LIB") => {
                    println!("SKIPPED {name}: {e}");
                    return None;
                }
                Err(e) => panic!("pipeline: {e}"),
            };
            // SAFETY: fresh allocations of ours.
            let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
            let (uav, out) = (alloc(), alloc());
            for at in [uav, out] {
                crate::metal::memory::wrap(at as usize, 1 << 16);
            }
            for at in [data, uav, out] {
                pages::name_buffer(at, 1 << 16);
            }
            let mut uav_desc = [0u32; 10];
            (uav_desc[0], uav_desc[1], uav_desc[4]) = (42, 1, 64);
            heap.set(slots, buffer_view(uav, 1 << 16, Some(&uav_desc), true, &mut SlotMeta::default()), false, None);
            heap.set(slots + 1, buffer(out, 1 << 16, &mut SlotMeta::default()), false, None);
            Some(Self { pipeline, data, uav, out, slots })
        }

        /// The first 16 texels, four floats each, of the view slot `slot` names.
        fn read(&self, heap: &MetalHeap, slot: u32) -> &[f32] {
            let m = crate::metal::metal().expect("asked");
            let arguments: Vec<u8> = [slot, self.slots, self.slots + 1, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
            // SAFETY: the output's first words; no work of ours is at the GPU.
            unsafe { std::ptr::write_bytes(self.out as *mut u8, 0xff, 256) };
            let mut s = crate::metal::Stream::default();
            s.dispatch(self.pipeline.handle, self.pipeline.threads, (heap.handle(), 0), &arguments, [1, 1, 1]);
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            // SAFETY: the same words; the GPU is done.
            unsafe { std::slice::from_raw_parts(self.out as *const f32, 64) }
        }

        fn end(self) {
            for at in [self.data, self.uav, self.out] {
                pages::buffer_released(at, 1 << 16);
            }
            for at in [self.uav, self.out] {
                crate::metal::memory::unwrap(at as usize, 0);
                // SAFETY: ours, no longer used.
                unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
            }
            crate::metal::metal().expect("asked").release(self.pipeline.handle);
        }
    }

    /// mac (`VICTORY_TYPED_VIEW_SWEEP=1`), with real releases: six threads
    /// write their slots again and again from 1,900 records, while on this
    /// one a sweep, burials of 64 and the releases go round. Eight slots of
    /// each thread are written once and stay. All the time each slot names a
    /// view of the table, that of the record it was written from; what is
    /// buried is named by no slot and is not in the table. At the end: as many
    /// buried as went, in the table what the slots name and no more, and the
    /// GPU reads through every slot the bytes of its own record.
    #[test]
    fn typed_views_are_released_beside_threads_that_write_slots() {
        use std::collections::{HashMap, HashSet};
        use typed_sweep::{Mode, sweep, tests_ready, tests_table};
        let name = "typed_views_are_released_beside_threads_that_write_slots";
        let Some((rig, wrap_id)) = sweep_rig(name) else { return };
        const THREADS: u32 = 6;
        const SLOTS: u32 = 32;
        const STEADY: u32 = 8;
        const RECORDS: u64 = 1900;
        const RGBA8: u32 = 28;
        // Texel i: bytes (i, i / 256, 7, 255). Record k: 64 texels from 4k on.
        for i in 0..8192u64 {
            // SAFETY: inside `data`'s first half.
            unsafe { ((rig.data + i * 4) as *mut [u8; 4]).write([i as u8, (i >> 8) as u8, 7, 255]) };
        }
        let start = crate::metal::memory::translate(rig.data, 1).expect("wrapped").offset;
        for k in 0..RECORDS {
            rig.record(k, rig.data, false, RGBA8, 4 * k as u32, 64);
        }
        // (Each thread's slots are of a stripe of their own, 256 slots each; the last 256 are the shader's.)
        let heap = MetalHeap::new(false, 256 * (THREADS + 1)).expect("a view heap");
        // What each of `slots` was written from against the table; `said` tells when.
        let look = |slots: &HashMap<u32, u64>, said: &str| {
            let table: HashMap<u64, usize> = tests_table(wrap_id).into_iter().map(|(id, key, _)| (id, key.1 as usize)).collect();
            for (slot, record) in slots {
                let id = heap.entry_at(*slot).view;
                assert_eq!(table.get(&id).copied(), Some(start as usize + 16 * *record as usize), "{name}: {said}: slot {slot}, record {record}");
            }
        };
        let done = std::sync::atomic::AtomicBool::new(false);
        let (mut gone, mut buried, mut released, mut most) = (0usize, 0usize, 0usize, 0usize);
        let mut beside = 0;
        let began = std::time::Instant::now();
        // One sweep, then up to `frames` frames' burials, each released at once: no work at the GPU reads them.
        let mut round = |frames: usize| {
            let told = sweep(Mode::Sweep(1), Some(wrap_id));
            assert_eq!(told.still, 0, "{name}: slots name views that left the table");
            (gone, most) = (gone + told.gone, most.max(told.views));
            for _ in 0..frames {
                let before = tests_ready(wrap_id);
                typed_sweep::bury_some(64);
                let after: HashSet<u64> = tests_ready(wrap_id).into_iter().map(|(_, id)| id).collect();
                let went: Vec<_> = before.into_iter().filter(|(_, id)| !after.contains(id)).collect();
                let handles: HashSet<_> = went.iter().map(|(view, _)| *view).collect();
                assert!(tests_table(wrap_id).iter().all(|(_, _, view)| !handles.contains(view)), "{name}: buried and in the table");
                let named: HashSet<u64> = (0..256 * THREADS).map(|slot| heap.entry_at(slot).view).collect();
                assert!(went.iter().all(|(_, id)| !named.contains(id)), "{name}: buried and named by a slot");
                buried += went.len();
                released += crate::metal::memory::tests_release_buried(&handles);
            }
            told.gone
        };
        let written: HashMap<u32, u64> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..THREADS)
                .map(|t| {
                    let (heap, done, look, records) = (&heap, &done, &look, rig.records);
                    scope.spawn(move || {
                        let mut seed = 0x2545_F491_4F6C_DD1Du64 ^ (u64::from(t) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                        let write = |slots: &[(u32, u64)]| {
                            let mut changed: Vec<(u32, u64)> = slots.iter().map(|(slot, k)| (*slot, records + k * 16)).collect();
                            // (None put off, whatever the process's switch says: each is written here.)
                            heap.sync_indices_with(&mut changed, false);
                        };
                        let steady: Vec<(u32, u64)> = (0..STEADY).map(|s| (256 * t + SLOTS + s, u64::from(40 * t + s))).collect();
                        write(&steady);
                        let mut written: HashMap<u32, u64> = steady.into_iter().collect();
                        while !done.load(Ordering::Acquire) {
                            let slots: Vec<(u32, u64)> = (0..SLOTS)
                                .map(|s| {
                                    seed ^= seed << 13;
                                    seed ^= seed >> 7;
                                    seed ^= seed << 17;
                                    (256 * t + s, seed % RECORDS)
                                })
                                .collect();
                            write(&slots);
                            written.extend(slots);
                            look(&written, "beside the sweeps");
                        }
                        written
                    })
                })
                .collect();
            // (A thread that fails leaves the rest to end: it is told at the join.)
            for n in 0..120 {
                std::thread::sleep(std::time::Duration::from_millis(3));
                round(if n % 3 == 0 { 0 } else { 40 });
                beside = n + 1;
                if began.elapsed() > std::time::Duration::from_secs(20) || threads.iter().any(|t| t.is_finished()) {
                    break;
                }
            }
            done.store(true, Ordering::Release);
            threads.into_iter().flat_map(|t| t.join().expect("a thread that writes slots")).collect()
        });
        // The threads are done: all that no slot names goes, is looked for once more and buried.
        let ended = std::time::Instant::now();
        while round(64) != 0 || !typed_sweep::tests_state(wrap_id, 0).1.is_empty() {
            assert!(ended.elapsed() < std::time::Duration::from_secs(20), "{name}: views wait still");
        }
        look(&written, "at the end");
        let named: HashSet<u64> = written.keys().map(|slot| heap.entry_at(*slot).view).collect();
        let there: HashSet<u64> = tests_table(wrap_id).into_iter().map(|(id, _, _)| id).collect();
        assert!(named == there, "{name}: {} views are named, {} are in the table", named.len(), there.len());
        assert!(gone > 1000, "{name}: only {gone} went in {beside} sweeps: that tells little");
        assert_eq!(buried, gone, "{name}: buried another number than went");
        assert!(released <= buried);
        println!("{name}: {gone} views went in {beside} sweeps beside the threads and after them, {buried} buried, {released} released here; {most} in the table at the most, {} at the end", there.len());
        #[cfg(victory_dxc_metal)]
        if let Some(reader) = TexelReader::new(name, rig.data, &heap, 256 * THREADS) {
            let errors = crate::metal::metal().expect("asked").errors();
            for (slot, record) in &written {
                let floats = reader.read(&heap, *slot);
                for k in 0..16 {
                    let i = 4 * *record as usize + k;
                    let want = [(i & 255) as f32 / 255.0, (i >> 8) as f32 / 255.0, 7.0 / 255.0, 1.0];
                    for (j, w) in want.iter().enumerate() {
                        assert!((floats[k * 4 + j] - w).abs() < 1e-3, "{name}: slot {slot}, record {record}, texel {k}, channel {j}: {} for {w}", floats[k * 4 + j]);
                    }
                }
            }
            assert_eq!(crate::metal::metal().expect("asked").errors(), errors);
            println!("{name}: the GPU read its own record's bytes through each of {} slots", written.len());
            drop(heap);
            reader.end();
        }
    }

    /// mac: with `VICTORY_TYPED_VIEW_SWEEP=<frames>` on for the process, and
    /// then alone: the sweeps the switch itself begins, by the frame's own
    /// call, over every wrap there is, so the other tests' too. Slots are
    /// written frame after frame; each names a view that is there, and in the
    /// end those that no slot names have gone and been buried.
    #[test]
    fn typed_views_go_frame_by_frame_with_the_switch_on() {
        let name = "typed_views_go_frame_by_frame_with_the_switch_on";
        let typed_sweep::Mode::Sweep(every) = typed_sweep::mode() else {
            println!("SKIPPED {name}: VICTORY_TYPED_VIEW_SWEEP is no number of frames for the process");
            return;
        };
        let Some(rig) = TypedRig::new(name) else { return };
        let wrap_id = crate::metal::memory::translate(rig.data, 1).expect("wrapped").wrap_id;
        const RECORDS: u64 = 1000;
        for k in 0..RECORDS {
            rig.record(k, rig.data, false, 28, 4 * k as u32, 64);
        }
        let heap = MetalHeap::new(false, 8).expect("a view heap");
        // (A slot never written names a stand-in.)
        heap.sync_ranges(&[(0, 8)], rig.records, 16);
        let there = |said: &str| {
            let table: std::collections::HashSet<u64> = typed_sweep::tests_table(wrap_id).into_iter().map(|(id, _, _)| id).collect();
            let named: std::collections::HashSet<u64> = (0..8).map(|slot| heap.entry_at(slot).view).collect();
            assert!(named.is_subset(&table), "{name}: {said}: a slot names a view that is not there");
            (named.len(), table.len())
        };
        let mut frame = 0;
        let mut a_frame = || {
            frame += every;
            typed_sweep::tick(frame);
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        for k in 0..2 * RECORDS {
            heap.sync_indices_with(&mut vec![((k % 8) as u32, rig.records + k % RECORDS * 16)], false);
            a_frame();
            there("beside the sweeps");
        }
        let began = std::time::Instant::now();
        loop {
            let (named, table) = there("at the end");
            if named == table && typed_sweep::tests_state(wrap_id, 0).1.is_empty() {
                break;
            }
            assert!(began.elapsed() < std::time::Duration::from_secs(20), "{name}: {named} views are named, {table} are in the table");
            a_frame();
        }
    }

    /// mac (`VICTORY_TYPED_VIEW_SWEEP`), on the GPU: typed-test.hlsl reads
    /// through slot 1, made in turn from the records of two places; after each
    /// run the slot is cleared, a sweep lets the view go and it is released,
    /// so that Metal gives its number to a later one. Every run reads its own
    /// place's bytes. Says so if no number came twice: then it told nothing.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn views_made_after_a_sweep_read_their_own_bytes_under_numbers_used_before() {
        let name = "views_made_after_a_sweep_read_their_own_bytes_under_numbers_used_before";
        let Some((rig, wrap_id)) = sweep_rig(name) else { return };
        let m = crate::metal::metal().expect("the rig asked");
        // Texel k of place p: bytes (k, p + 1, 7, 255), from element 16 of the place on.
        let place = |p: u64| rig.data + 0x1000 * (p + 1);
        for (p, k) in (0..2u64).flat_map(|p| (0..64u64).map(move |k| (p, k))) {
            // SAFETY: inside `data`'s first half.
            unsafe { ((place(p) + (16 + k) * 4) as *mut [u8; 4]).write([k as u8, p as u8 + 1, 7, 255]) };
        }
        let heap = MetalHeap::new(false, 8).expect("a view heap");
        let Some(reader) = TexelReader::new(name, rig.data, &heap, 2) else { return };
        let errors = m.errors();
        let mut numbers = std::collections::HashSet::new();
        let mut twice = 0;
        for run in 0..60u64 {
            let p = run % 2;
            rig.record(1, place(p), false, 28, 16, 64);
            heap.sync_ranges(&[(1, 2)], rig.records, 16);
            let id = heap.entry_at(1).view;
            assert!(typed_sweep::tests_state(wrap_id, id).0, "{name}: run {run}: the slot names a view that is not there");
            twice += usize::from(!numbers.insert(id));
            let floats = reader.read(&heap, 1);
            for k in 0..16 {
                let want = [k as f32 / 255.0, (p + 1) as f32 / 255.0, 7.0 / 255.0, 1.0];
                for (j, w) in want.iter().enumerate() {
                    assert!((floats[k * 4 + j] - w).abs() < 1e-3, "{name}: run {run}, texel {k}, channel {j}: {} for {w}", floats[k * 4 + j]);
                }
            }
            // The slot's record is another's, no slot names the view: it goes, and as the GPU is done it is released.
            // SAFETY: inside `records`, 16 bytes a record.
            unsafe { ((rig.records + 16) as *mut [u32; 3]).write([0; 3]) };
            heap.sync_ranges(&[(1, 2)], rig.records, 16);
            assert!(typed_sweep::sweep(typed_sweep::Mode::Sweep(1), Some(wrap_id)).gone >= 1, "{name}: run {run}: the view did not go");
            let mut views = Vec::new();
            typed_sweep::wrap_gone(wrap_id, &mut views);
            views.into_iter().for_each(|view| m.release(view));
        }
        assert_eq!(m.errors(), errors);
        if twice == 0 {
            println!("{name}: no number came twice in 60 runs: nothing is told of numbers used before");
        } else {
            println!("{name}: a number came again {twice} times in 60 runs");
        }
        drop(heap);
        reader.end();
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
        unsafe { write_entry(h.entries.add(3), e) };
        h.keys[3].store(77, Ordering::Release);
        h.slot_nulls[3].store(5, Ordering::Relaxed);
        h.slot_wraps[3].store(meta.wrap_id, Ordering::Relaxed);
        h.note_use_chunk(meta.wrap_id, 3 >> WRAP_CHUNK_SHIFT);
        let before = forgotten();
        // Prime this heap's empty-list check. The first 128 bytes of the
        // allocation are zeroed, separate from the buffer at offset 256.
        h.sync_forgotten(at, 16);
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: inside the entries.
        let after = unsafe { h.entries.add(3).read() };
        assert_eq!((after.gpu, after.view, after.metadata), (crate::metal::pages::null_gpu(false), 5, 0), "the slot is null, with its stand-in");
        assert_eq!(h.keys[3].load(Ordering::Acquire), FORGOTTEN_KEY, "marked forgotten and made again when next named");
        assert!(forgotten() > before);
        // Other tests can advance the global wrap epoch. Check the heap's
        // own invalidation and then let the real sync pick up the clear.
        assert_eq!(h.forgotten_epoch.load(Ordering::Acquire), u64::MAX);
        h.sync_forgotten(at, 16);
        assert_eq!(h.keys[3].load(Ordering::Acquire), 0, "the next sync missed the cleared slot");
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
    fn heap_anisotropy_clamps_the_floor_and_ignores_invalid_values() {
        assert_eq!(anisotropy_floor(None), 1);
        for s in ["", "0", "1", "-4", "+8", "2.5", "16x", "0x10", "4294967296", "on"] {
            assert_eq!(anisotropy_floor(Some(s)), 1, "{s:?}");
        }
        for (s, n) in [("2", 2), (" 8 ", 8), ("16", 16), ("17", 16), ("4294967295", 16)] {
            assert_eq!(anisotropy_floor(Some(s)), n, "{s:?}");
        }
    }

    #[test]
    fn heap_anisotropy_only_raises_ordinary_multisample_filters() {
        let original = [0x55, 3, 2, 1, (-1.5f32).to_bits(), 8, 1, 0, 0, 0, 0, 0, 13.0f32.to_bits()];
        let made = Entry { gpu: 17, view: 0, metadata: u64::from(original[4]) };
        for filter in [0x54, 0x55] {
            let mut words = original;
            words[0] = filter;
            for (least, count) in [(1, 8), (2, 8), (8, 8), (12, 12), (16, 16), (u32::MAX, 16)] {
                let mut expected = words;
                expected[5] = count;
                let entry = heap_sampler_with(words, || least, |got| {
                    assert_eq!(got, expected);
                    let args = sampler_args(&got);
                    assert_eq!((args.anisotropy, args.mip), (u64::from(count), 1 + u64::from(filter & 1)));
                    made
                });
                assert_eq!(entry, made);
            }
        }
        for filter in [0x00, 0x14, 0x15, 0x40, 0x54, 0x55, 0xd4, 0xd5, 0x155, 0x1d5, 0x255, u32::MAX] {
            for count in [0, 1, 4, 16, 17, u32::MAX] {
                if matches!(filter, 0x54 | 0x55) && count == 4 {
                    continue;
                }
                let mut words = original;
                words[0] = filter;
                words[5] = count;
                let entry = heap_sampler_with(words, || panic!(), |got| {
                    assert_eq!(got, words);
                    made
                });
                assert_eq!(entry, made);
            }
        }
    }

    #[test]
    fn heap_anisotropy_retries_only_a_refused_override() {
        let original = [0x55, 1, 1, 1, 0, 4, 1, 0, 0, 0, 0, 0, 0];
        let mut calls = Vec::new();
        let entry = heap_sampler_with(original, || 16, |got| {
            calls.push(got[5]);
            Entry { gpu: if got == original { 9 } else { 0 }, ..Entry::default() }
        });
        assert_eq!(entry.gpu, 9);
        assert_eq!(calls, [16, 4]);
        calls.clear();
        let entry = heap_sampler_with(original, || 1, |got| {
            calls.push(got[5]);
            Entry::default()
        });
        assert_eq!(entry.gpu, 0);
        assert_eq!(calls, [4]);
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
