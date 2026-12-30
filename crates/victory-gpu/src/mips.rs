//! Streamed mip levels held on the card only, under handles
//! (`VICTORY_MIPS_ON_CARD`, off unless set).
//!
//! From the WinMac port (525a124, GPL-3.0), without its switches for reusing a
//! shrunk texture, spreading a drain over frames and putting a trim off.
//!
//! The design: the handles and their generations, the changes of a handle's level set
//! and their order, the transient buffers and the holds storage requests
//! have on them, the landing of a read's pieces, which levels of a read lie
//! whole in it and where, the completion rule, the kept textures and their
//! ceiling, the premises counted and said once. Specific to Metal rather
//! than Direct3D 12: what a change's texture is and how bytes reach it
//! (`crate::metal::mipcard`), so the detiling here writes tight rows into
//! staging memory wrapped for the GPU, not footprints into an upload
//! buffer, and a card copy names title levels, not subresources.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/victory` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into staging memory and copied into a Metal texture by a blit, and the
//! title's views of the texture are views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor::inline` `MIP`). An index goes back to the end of a
//! queue at its handle's release and its generation moves on (never to 0),
//! so a handle used after its release names no record (counted), and
//! generation 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a texture of its own (`crate::metal::mipcard::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! staging memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened: at completion the levels it
//! keeps are copied on the card from the texture the handle shows, its
//! texture becomes the handle's (`crate::metal::mipcard::handle_shows`), and
//! the slots showing the handle are written again at the next drain, by the
//! GPU, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! Metal texture's levels do not come and go in place either.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring counts once, and is said. The
//! storage queue writes a request's status entry after that call, so a
//! change is complete, and its copies queued, before the title's poll can
//! see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued ([`take`], recorded by the submit thread ahead of
//! the frame's lists, `crate::metal::queue`): a change's uploads come before
//! its completion, which comes after the completion of the change before
//! it, so a card copy follows its source's uploads. Until the drain that
//! records a new texture's copies, a making of a slot showing the handle
//! finds the texture before it.
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the queue's, never under either. The detiling runs with no
//! lock; what it made is queued under the handles' lock, with the completion
//! that may follow.
//!
//! **Release.** The record goes, and the registry's entry with it: the slots
//! showing its texture keep it (each holds the texture), and the Metal
//! texture goes when no slot, kept entry or queued copy holds it, buried
//! until the GPU has run what could read it (`crate::metal::memory::bury`).
//! Buffers of a released handle are kept until their bytes have landed, and
//! dropped then. A buffer's memory is held by the buffer and by each storage
//! request that names memory in it, from the request's enqueue
//! ([`destination`], a [`Hold`]) to its end ([`landed`], or the request
//! dropped unrun).
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path, the texinfo's index in that
//! file, and the first title level it holds. The store ([`Store`]) indexes
//! every complete such texture on the card by its name, with its users; one
//! whose users are gone is kept, least recently kept dropped first past a
//! ceiling: a twenty-fourth of the governor's target between 128 and 512 MiB
//! (128 MiB while the governor reports none), or `VICTORY_KEPT_MIPS_MB`.
//! Kept textures are not dropped by texture heaps' free space against
//! what the card's budget asks; this line has no such figure for its
//! heaps, so only the ceiling is implemented. A change whose name is found takes
//! that texture with no buffer, read, detiling or upload ([`wants_reads`]).
//! With `VICTORY_MIP_REUSE_TAIL=1`, a miss can also be filled by copying
//! the requested levels from a matching, already recorded finer texture.
//! This uses the same destination shape as a read and the same queue as a
//! drop. Only a source recorded by a previous drain can serve another request.
//!
//! Optional bounded rereads of missing texture levels are described in [`gap`].
//!
//! **Loaded handles** (a third kind, a loaded texture's from its place
//! to its release) are stage two of the port and not built: their calls
//! here answer that there is none ([`hand_out_loaded`]).
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind, with the counts in the periodic line
//! ([`line`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

#[cfg(any(windows, test))]
#[path = "metal/mip_ahead.rs"]
pub(crate) mod mip_ahead;
#[cfg(any(windows, test))]
mod bands;
pub mod gap;
#[cfg(all(windows, test))]
mod gap_tests;
#[cfg(all(windows, test))]
mod gpu_tests;

use crate::metal::mipcard::{self, Hosted, Shape};
#[cfg(windows)]
use crate::metal::texture::Staging;

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`),
    /// whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// When it was opened.
    asked: std::time::Instant,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: BTreeSet<(u32, u32)>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// A ready, finer texture supplying all requested levels. Held only
    /// through recording the copy, never substituted for the destination.
    tail: Option<Arc<Hosted>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
    /// mac ([`gap`]): one of its reads failed or brought none of its levels:
    /// it will not hold them all.
    lost: bool,
    /// mac ([`gap`]): it was asked to bring levels again that the title
    /// counts as held.
    again: bool,
}

impl Change {
    /// Exact store hit, or the entire level set will be copied on the card.
    fn answered(&self) -> bool {
        self.found || self.tail.is_some()
    }
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`mipcard::desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The last requested first level, rebased to the retained texture
    /// when a rejected growth leaves no changes pending.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    gap: gap::Gap,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
struct Memory {
    at: *mut u8,
    len: usize,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: the box `zeroed` made, freed only here.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut g = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Mips::default))
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain records for the handles (`crate::metal::mipcard::drain`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: the staging memory (kept
    /// until the GPU has copied from it) and each piece's rows in it.
    #[cfg(windows)]
    Upload { into: Arc<Hosted>, buffer: crate::metal::Handle, staging: Staging, pieces: Vec<Piece> },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (title level, slice).
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, pieces: Vec<(u32, u32)> },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this are recorded ahead of it, and the slots showing the handle are
    /// written again by the GPU after them.
    Shows {
        handle: u64,
        hosted: Arc<Hosted>,
        /// Every (level, slice) was supplied. Only these textures can
        /// stand in for another handle on the card.
        whole: bool,
        /// When the title asked for the change, if it read.
        asked: Option<std::time::Instant>,
    },
}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());
/// Ops whose stream is not queued for submission yet ([`queued`]): counted
/// before they are in [`OPS`], so that none is there uncounted.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// `ops` behind those `queue` holds.
fn push(queue: &mut Vec<Op>, ops: impl IntoIterator<Item = Op>) {
    let before = queue.len();
    queue.extend(ops);
    PENDING.fetch_add((queue.len() - before) as u64, std::sync::atomic::Ordering::Release);
}

/// Whether a submission must drain first, or wait for another thread that
/// has taken ops and not queued their stream yet: its lists may read what
/// they fill (execute runs on several threads).
pub(crate) fn pending() -> bool {
    PENDING.load(std::sync::atomic::Ordering::Acquire) != 0
}

/// The stream that holds `taken` ops of [`take`]'s is queued.
pub(crate) fn queued(taken: u64) {
    PENDING.fetch_sub(taken, std::sync::atomic::Ordering::Release);
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    std::mem::take(&mut *OPS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change to the levels from `new.0` on, bringing `new`:
/// use the store's matching texture when possible, else describe one
/// from the shape already looked up for this level.
fn open_change_with(
    store: &mut Store,
    r: &mut Record,
    new: (u32, u32),
    shape: Option<Arc<Shape>>,
    describe: impl FnOnce(&Shape) -> Option<Arc<Hosted>>,
) {
    let first = new.0;
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(describe), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    // A cold miss, an unresolved earlier change or a drop still follows
    // its ordinary path. The check build must get the original file bytes.
    let tail = if !found && new.0 < new.1 && first > 0 && hosted.is_some() && !r.range.shifted
        && r.changes.is_empty() && !kept_check() && reuse_tail()
    {
        name.and_then(|name| store.finer_source(name, &r.key))
    } else {
        None
    };
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    r.gap.requested = first;
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        asked: std::time::Instant::now(),
        done: BTreeSet::new(),
        name,
        found,
        found_hashes,
        tail,
        hashes: Hashes::new(),
        lost: false,
        again: false,
    });
}

/// A shape already includes the original mip count. Look it up once,
/// before locking MIPS, even for a warm hand-out at a coarser base.
/// A missing or out-of-range shape still opens an empty interval.
fn first_shape(r: &Record) -> ((u32, u32), Option<Arc<Shape>>) {
    let first = r.range.first;
    let shape = mipcard::handle_shape(&r.key, first);
    let end = shape.as_ref().map_or(first, |s| s.layout().desc.mips);
    ((first, end), shape)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = mipcard::desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        gap: gap::Gap::new(),
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let (new, shape) = first_shape(&record);
    with_mips(|m| {
        open_change_with(&mut m.store, &mut record, new, shape, Hosted::for_handle);
        insert(m, record)
    })
}

/// The descriptor cache reserves zero for unknown content. Keep all
/// path bits even when the resident preview is disabled. The one pair
/// that cannot be encoded must miss rather than alias another asset.
fn texture_identity(content: Content) -> u64 {
    let id = u64::from(content.path) << 32 | u64::from(content.index);
    id.checked_add(1).unwrap_or(0)
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    // mac: which texture the levels are, for a slot that showed another level set of it (`mipcard`, `ident`).
    static PREVIEW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let preview = *PREVIEW.get_or_init(|| crate::switch::on("VICTORY_MIP_PREVIEW"));
    let ident = record.range.content.map_or(0, texture_identity);
    let ready = if preview && ident != 0 {
        record.changes.front().and_then(|c| {
            let name = c.name?;
            let levels = c.shape.as_ref()?.layout().desc.mips;
            // The hand-out called Store::find under this very lock. On
            // a ready exact hit, no second lookup or strong hold is needed.
            if c.found && name.first < levels
                && let Some(h) = c.hosted.as_ref()
                && h.recorded.load(Ordering::Acquire) && !h.unmade()
            {
                return Some((Arc::downgrade(h), true));
            }
            // The drain can publish the exact hit in the meantime.
            // Otherwise a neighbour may be the only complete chain.
            let h = m.store.preview(name, &record.key, levels)?;
            let exact = c.found && c.hosted.as_ref().is_some_and(|t| Arc::ptr_eq(t, h));
            Some((Arc::downgrade(h), exact))
        })
    } else {
        None
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    let handle = handle_of(index, slot.generation);
    mipcard::handle_made(handle, ident, ready);
    handle
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`mipcard::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    mipcard::handle_released(handle);
}

/// Whether a swap from a coarser set may already show its finer base.
/// For a single, read-only 2D block-compressed texture, require both the
/// complete record and that exact allocation published at the drain. The
/// swap caller owns the new handle until it releases the previous one.
/// Contention or any uncertainty keeps the usual delayed update.
pub fn ready_for_finer_view(handle: u64, texinfo: usize, first: u32, previous: u32) -> bool {
    let Ok(mut state) = MIPS.try_lock() else { return false };
    let Some(m) = state.as_mut() else { return false };
    let Ok(r) = mip_record(m, handle) else { return false };
    let Some((level, _, hosted)) = r.shown.as_ref() else { return false };
    r.range.texinfo == texinfo && r.range.content.is_some() && !r.range.shifted && !r.range.cpu_read
        && r.range.first == first && *level == first && r.target == first
        && r.changes.is_empty() && r.shown_whole
        && hosted.can_copy_tail(&r.key, first, previous)
        && mipcard::published(handle, hosted)
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
///
/// `Some(end)` (mac, `VICTORY_MIP_GAP_REPAIR=1`, [`gap`]): the handle will
/// not hold every level the title counts as held before this change, and the
/// change's reads are to bring the levels from `first` up to `end`: those of
/// a growth from the levels from `end` on. `None`: the reads as the title
/// cuts them.
pub fn set_levels(handle: u64, first: u32) -> Option<u32> {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            premise(kind, || format!("set_levels({handle:#x}, {first})"));
            return None;
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        set_levels_in(&mut m.store, r, first, Hosted::for_handle)
    })
}

/// [`set_levels`] of the record `r`, the change's own texture described by
/// `describe`.
fn set_levels_in(
    store: &mut Store,
    r: &mut Record,
    first: u32,
    describe: impl FnOnce(&Shape) -> Option<Arc<Hosted>>,
) -> Option<u32> {
    let before = if r.gap.on { r.gap.requested } else { r.target };
    add(if first < before { GROWN } else { SHRUNK }, 1);
    let end = if r.gap.on { gap::brought_to(r, first) } else { before.max(first) };
    let shape = mipcard::handle_shape(&r.key, first);
    open_change_with(store, r, (first, end), shape, describe);
    let c = r.changes.back_mut()?;
    // (A change answered from the store reads nothing.)
    c.again = end > before.max(first) && !c.answered();
    c.again.then_some(end)
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.answered()),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // mac (`VICTORY_MIPS_OUTSIDE_LOCK=1`): the buffer's memory is asked for
    // and zeroed here, before the handles' lock: a read may be of megabytes,
    // and the lock is one the recording threads take.
    let ahead = outside_lock().then(|| Memory::zeroed(len as usize));
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.answered() => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let memory = ahead.unwrap_or_else(|| Memory::zeroed(len as usize));
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            gap::released(r);
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = mipcard::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if mipcard::desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, resource, desc);
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`victory_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// A storage request into `into` ended, `ok` or failed (`victory_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    // A shifted description's layout and first level. mac
    // (`VICTORY_MIPS_OUTSIDE_LOCK=1`): under the handles' lock only its key
    // is taken, and the layout is worked out when the lock is let go.
    enum Shifted {
        Worked(Option<victory_formats::texture::Layout>),
        Key([u32; 14]),
    }
    type Image = Option<(Shifted, u32)>;
    let outside = outside_lock();
    let shifted = |key: &[u32; 14], first: u32| if outside { Shifted::Key(*key) } else { Shifted::Worked(shifted_layout(key, first)) };
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        // A single full request completes this buffer now. There is no
        // prior range to overlap and no later use for a one-node tree.
        let (added, twice) = if from == 0 && len == size && b.landed.is_empty() {
            (size, false)
        } else {
            cover(&mut b.landed, from, from + len)
        };
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted(&r.key, c.first), c.first));
            // The previous growth may still fail. A retry or a further
            // growth can land first and already contain the missing levels.
            // Detile only pieces wholly present in this read, into this
            // change's private texture. Keep c.new unchanged until complete
            // knows which source it will copy. Speculative level zero must
            // never become a CPU image or overwrite a shared store entry.
            let mut new = c.new;
            if !cpu && !c.found && r.shown_whole && let Some((first, ..)) = &r.shown {
                new.1 = new.1.max(*first);
            }
            return Some((b, Work::Change { id, shape, hosted, new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.lost = true;
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let worked = |shifted: Shifted, first: u32| match shifted {
        Shifted::Worked(layout) => layout,
        Shifted::Key(key) => shifted_layout(&key, first),
    };
    let shifted_image = |image: Image| match image.map(|(shifted, first)| (worked(shifted, first), first)) {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    // mac (`VICTORY_MIPS_TEXTURE_EARLY=1`): the texture the upload goes into
    // is made here, on this storage worker and before the handles' lock.
    #[cfg(windows)]
    if let Some(Op::Upload { into, .. }) = &d.upload
        && texture_early()
        && !into.asked()
    {
        let _ = into.texture();
        MADE_EARLY.fetch_add(1, Relaxed);
    }
    #[cfg(windows)]
    let mut start_ahead = false;
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        // Queued under the handles' lock, before a completion it allows.
        if let Some(upload) = d.upload {
            let mut ops = OPS.lock().unwrap_or_else(|e| e.into_inner());
            push(&mut ops, [upload]);
            #[cfg(windows)]
            if let Some(Op::Upload { into, .. }) = ops.last() {
                start_ahead = mip_ahead::note(into);
            }
        }
        for (slice, image) in d.cpu {
            r.cpu_slices.insert(slice, image);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.lost |= d.misplaced || d.done.is_empty();
        c.done.extend(d.done);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
    #[cfg(windows)]
    if start_ahead {
        mip_ahead::start();
    }
}

/// One piece of an upload: title level `level` of slice `slice` (a volume's
/// level whole, slice 0), its rows in the staging memory from `offset`,
/// `row` bytes apart and `image` bytes a depth slice, `size` texels.
pub(crate) struct Piece {
    pub(crate) level: u32,
    pub(crate) slice: u32,
    pub(crate) offset: u64,
    pub(crate) row: u64,
    pub(crate) image: u64,
    pub(crate) size: [u32; 3],
}

/// Pieces start at multiples of this in the staging memory (a block of any
/// format divides it).
const PLACEMENT: u64 = 256;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

/// A hash of a piece's detiled rows.
fn piece_hash(bytes: &[u8]) -> u64 {
    let hash = blake3::hash(bytes);
    u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// The width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<victory_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    mipcard::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &victory_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &victory_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> victory_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

/// The rows of level `level` (of `layout`, whose level 0 is the title's
/// `shift`) as an upload takes them: the bytes of a row, the bytes of a
/// depth slice, the depth slices.
fn rows_of(layout: &victory_formats::texture::Layout, level: u32) -> (u64, u64, u32) {
    let m = &layout.mips[level as usize];
    let row = u64::from(m.width) * u64::from(layout.desc.element_bytes);
    (row, row * u64::from(m.height), layout.subresource_depth(level))
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into staging memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(victory_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled {
    let mut d = Detiled { upload: None, done: Vec::new(), misplaced: false, cpu: Vec::new(), hashes: Vec::new() };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == victory_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                pieces.push((level, slice));
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        d.misplaced = true;
        return d;
    }
    // Each piece's rows in the staging memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        if !hosted.holds(level, slice) {
            d.misplaced = true;
            continue;
        }
        let (row, image, depth) = rows_of(layout, level - shift);
        if row == 0 || image == 0 {
            d.misplaced = true;
            continue;
        }
        total = total.next_multiple_of(PLACEMENT);
        parts.push((level, slice, total, row, image, depth));
        total += image * u64::from(depth);
    }
    if parts.is_empty() {
        return d;
    }
    #[cfg(windows)]
    let Some((buffer, data, staging)) = crate::metal::texture::stage(total as usize) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    // Native tests can detile into ordinary memory, but have no GPU to upload to.
    #[cfg(not(windows))]
    let mut scratch = vec![0u8; total as usize];
    #[cfg(windows)]
    let mut made = Vec::with_capacity(parts.len());
    let slices: BTreeSet<u32> = parts.iter().map(|p| p.1).collect();
    for slice in slices {
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.) A whole read uses the full layout as it stands.
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len, &pieces, shift);
            (&relocated_layout, 0)
        };
        for &(level, _, at, row, image, depth) in parts.iter().filter(|p| p.1 == slice) {
            let size = (image * u64::from(depth)) as usize;
            // SAFETY: inside the staging memory, `total` bytes from `data`,
            // which nothing else names yet.
            #[cfg(windows)]
            let linear = unsafe { std::slice::from_raw_parts_mut(data.add(at as usize), size) };
            #[cfg(not(windows))]
            let linear = &mut scratch[at as usize..][..size];
            #[cfg(any(windows, test))]
            let banded = if bands::enabled() {
                bands::try_detile(r, bytes, level - shift, in_layout, linear)
            } else {
                None
            };
            #[cfg(not(any(windows, test)))]
            let banded = None;
            let result = banded.unwrap_or_else(|| {
                r.detile(bytes, level - shift, in_layout, linear, row as usize, image as usize)
            });
            if result.is_err() {
                add(NOT_DETILED, 1);
                continue;
            }
            if banded.is_some() {
                add(BANDED_BYTES, size as u64);
            }
            d.done.push((level, slice));
            if hashes {
                d.hashes.push(((level, slice), piece_hash(linear)));
            }
            add(count, size as u64);
            #[cfg(windows)]
            made.push(Piece { level, slice, offset: at, row, image, size: hosted.texels(level, depth) });
        }
        // The title's CPU reads level 0: a plain image of it, tight rows.
        if cpu && shift == 0 && parts.iter().any(|p| p.1 == slice && p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    #[cfg(windows)]
    if !made.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, staging, pieces: made });
    }
    d
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    let bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    advance_with(store, handle, r, &mut exchange, &gap::SHORT);
}

/// [`advance`], a change's texture shown by `show` ([`exchange`]) and the
/// handles left short of levels counted in `counts` ([`gap::SHORT`]).
fn advance_with(store: &mut Store, handle: u64, r: &mut Record, show: &mut impl Show, counts: &gap::Counts) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        // (A change with no texture shows nothing, as before it.)
        let textured = c.shape.is_some() && c.hosted.is_some();
        let (first, brought, again) = (c.first, c.found || c.new.0 < c.new.1, c.again);
        complete(store, handle, r, c, show);
        if r.gap.on && textured {
            gap::completed(r, first, brought, again, counts);
        }
    }
}

/// What makes a texture a handle's: [`exchange`], or a test's.
trait Show: FnMut(u64, &Record, u32, Arc<Shape>, (Arc<Hosted>, bool), Option<std::time::Instant>, Option<Op>) {}
impl<F: FnMut(u64, &Record, u32, Arc<Shape>, (Arc<Hosted>, bool), Option<std::time::Instant>, Option<Op>)> Show for F {}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(store: &mut Store, handle: u64, r: &mut Record, c: Change, show: &mut impl Show) {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    // mac (`VICTORY_MIP_GAP_REPAIR=1`): a texture Metal did not make has no
    // level to show: a complete one shown before it stays.
    if hosted.unmade() && gap::stays(r, c.first, false, false, &hosted) {
        if let (true, Some(name)) = (c.found, c.name) {
            store.release(name, &hosted);
        }
        return;
    }
    if c.found {
        let Some(name) = c.name else { return };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(first, _, h)| *first == c.first && Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        show(handle, r, c.first, shape.clone(), (hosted.clone(), true), None, None);
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let slices = if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let from_tail = c.tail.is_some();
    let missing = if from_tail { 0 } else { gap::missing(layout, c.new, &c.done) };
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
    }
    // A queued change may assume a rejected growth supplied the levels
    // between its own reads and the actual copy source. Even a nominal
    // drop can then be a growth. Keep the complete chain and its store
    // reference until a change covers the gap or hits the store.
    if r.shown_whole
        && let Some((first, _, old)) = &r.shown
        && c.first < *first
        && !from_tail
        && (missing != 0 || c.new.1 < *first)
        && !old.unmade()
    {
        if let Some(next) = r.changes.front_mut() {
            // Count pieces the retry already detiled as well as any reads
            // still to land. A store hit or an issued drop needs no reads.
            if !next.found && (!next.issued || next.open != 0 || !next.done.is_empty()) && next.new.1 < *first {
                next.new.1 = *first;
            }
        } else {
            // Local implicit retries base their read span on the retained
            // texture. Keep the title request separately for explicit repair.
            r.target = *first;
        }
        return;
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    // mac (`VICTORY_MIP_GAP_REPAIR=1`): a drop to levels the complete texture
    // shown never got: there is nothing to copy them from, and it stays.
    if c.new.0 == c.new.1 && gap::stays(r, c.first, true, false, &hosted) {
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut whole = missing == 0;
    let mut hashes = c.hashes;
    let mut copy = None;
    // A resident source supplies every level, including any levels an
    // earlier growth failed to deliver. Queue the same whole-subresource
    // blits as a normal drop. The new texture keeps its original base.
    if let Some(from) = c.tail {
        let bytes = hosted.bytes().unwrap_or(0);
        let pieces: Vec<_> = (c.first..layout.desc.mips).map(|level| (level, 0)).collect();
        add(CARD_COPIES, pieces.len() as u64);
        add(CARD_BYTES, bytes);
        add(TAIL_HITS, 1);
        add(TAIL_BYTES, bytes);
        copy = Some(Op::Copy { from, into: hosted.clone(), pieces });
    }
    // The copy needs its pieces, but no separate list of their levels.
    let mut kept = (c.first..layout.desc.mips)
        .filter(|l| !(c.new.0..c.new.1).contains(l))
        .peekable();
    if !from_tail && kept.peek().is_some() {
        match &r.shown {
            Some((_, _, old)) => {
                // (mac: with the switch of [`gap`], one Metal did not make has no level to copy.)
                whole &= r.shown_whole && !(r.gap.on && old.unmade());
                let mut pieces = Vec::new();
                let mut lacking = 0;
                let mut bytes = 0;
                for level in kept {
                    for slice in 0..slices {
                        if old.holds(level, slice) && hosted.holds(level, slice) {
                            pieces.push((level, slice));
                            let (_, image, depth) = rows_of(layout, level);
                            bytes += image * u64::from(depth);
                            if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                hashes.insert((level, slice), h);
                            }
                        } else {
                            lacking += 1;
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                add(CARD_COPIES, pieces.len() as u64);
                add(CARD_BYTES, bytes);
                if !pieces.is_empty() {
                    copy = Some(Op::Copy { from: old.clone(), into: hosted.clone(), pieces });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    let kept: Vec<_> = kept.collect();
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    // mac (`VICTORY_MIP_GAP_REPAIR=1`): never a hole in the place of a complete
    // coarser texture. The title's level stays the handle's target: a later
    // change may still fill the hole or drop the fine levels.
    if gap::stays(r, c.first, false, whole, &hosted) {
        return;
    }
    show(handle, r, c.first, shape.clone(), (hosted.clone(), whole), (c.new.0 < c.new.1 && !from_tail).then_some(c.asked), copy);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after its optional copy: the registry entry and both ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`mipcard::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(
    handle: u64,
    r: &Record,
    first: u32,
    shape: Arc<Shape>,
    (hosted, whole): (Arc<Hosted>, bool),
    asked: Option<std::time::Instant>,
    copy: Option<Op>,
) {
    let shows = Op::Shows { handle, hosted: hosted.clone(), whole, asked };
    add(EXCHANGED, 1);
    let mut waiting = OPS.lock().unwrap_or_else(|e| e.into_inner());
    mipcard::handle_shows(handle, r.key, first, shape, hosted);
    // A change copies either a resident tail or the previous texture,
    // never both. Append the entire exchange under the same lock and
    // advertise the resulting count once, with no temporary heap buffer.
    match copy {
        Some(copy) => push(&mut waiting, [copy, shows]),
        None => push(&mut waiting, [shows]),
    }
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// A texture of the store.
struct Stored {
    hosted: Arc<Hosted>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
#[derive(Default)]
struct Store {
    by_name: HashMap<Name, Stored>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: Option<u64>,
    /// The kept-side ceiling at that look (zero without a budget).
    limit: u64,
}

#[cfg(test)]
thread_local! {
    static TEST_REUSE_TAIL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn reuse_tail() -> bool {
    #[cfg(test)]
    if let Some(use_tail) = TEST_REUSE_TAIL.get() {
        return use_tail;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_MIP_REUSE_TAIL").is_ok_and(|v| v.trim() == "1"))
}

impl Store {
    /// `find` had no exact hit. Only consider a strict superset. Prefer
    /// the smallest matching texture and leave the store's ownership and
    /// eviction order alone. The queue holds it just as for a normal drop.
    fn finer_source(&self, name: Name, key: &[u32; 14]) -> Option<Arc<Hosted>> {
        if name.first == 0 || name.first >= 16
            || self.by_name.get(&name).is_some_and(|s| s.key != *key || !s.hosted.unmade())
        {
            return None;
        }
        (0..name.first).rev().find_map(|first| {
            let s = self.by_name.get(&Name { first, ..name })?;
            (s.key == *key && s.hosted.can_copy_tail(key, first, name.first)).then(|| s.hosted.clone())
        })
    }

    /// Only whole textures are indexed. A cache hit alone is insufficient:
    /// its upload may still be waiting for the first ordered drain.
    /// Prefer the requested chain, then a finer one, then a coarser one.
    fn preview(&self, name: Name, key: &[u32; 14], levels: u32) -> Option<&Arc<Hosted>> {
        if name.first >= levels {
            return None;
        }
        (0..=name.first).rev().chain(name.first + 1..levels).find_map(|first| {
            let s = self.by_name.get(&Name { first, ..name })?;
            (s.key == *key && s.hosted.recorded.load(Ordering::Acquire) && !s.hosted.unmade()).then_some(&s.hosted)
        })
    }

    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        Some((s.hosted.clone(), s.hashes.clone()))
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed).
    /// A held allocation that permanently failed at the drain may be
    /// replaced by a retry of the same shape. Outstanding handles own their
    /// Arcs, and release checks the pointer before changing user counts.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<Hosted>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                if s.key != key || !s.hosted.unmade() || hosted.unmade() {
                    add(NOT_INDEXED, 1);
                    return false;
                }
            } else {
                self.kept.remove(&s.since);
                self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            }
            add(SUPERSEDED, 1);
        }
        self.by_name.insert(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes });
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    /// Drops kept textures, least recently kept first, down to the
    /// ceiling (module comment, "Kept textures"). The governor's figures
    /// are asked once a frame; the ceiling is enforced at every keep because
    /// a frame can release tens of textures.
    fn trim(&mut self) {
        if self.kept.is_empty() {
            return;
        }
        let frame = crate::frame::current();
        if self.looked != Some(frame) {
            self.looked = Some(frame);
            // (No target for the card's memory here: the least ceiling.)
            self.limit = kept_limit(0, kept_cap());
        }
        self.trim_to_limit(frame);
    }

    fn trim_to_limit(&mut self, frame: u64) {
        while self.kept_bytes > self.limit {
            if self.drop_oldest(frame).is_none() {
                break;
            }
        }
    }

    /// The least recently kept texture leaves the store (counted): its
    /// bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64) -> Option<u64> {
        let (_, name) = self.kept.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        let _ = frame;
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        Some(s.bytes)
    }
}

/// An explicit launch limit takes precedence over the target-based ceiling.
fn kept_limit(target: u64, cap: Option<u64>) -> u64 {
    cap.unwrap_or_else(|| (target / 24).clamp(128 << 20, 512 << 20))
}

/// `VICTORY_KEPT_MIPS_MB=<n>`: an optional override of [`kept_limit`], in MiB.
fn kept_cap() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = parse_kept_cap(std::env::var("VICTORY_KEPT_MIPS_MB").ok().as_deref());
        if let Some(bytes) = cap {
            tracing::info!(mb = bytes >> 20, "kept mip levels: no more than this kept (VICTORY_KEPT_MIPS_MB)");
        }
        cap
    })
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    Some(mb.min(1 << 20) << 20)
}

#[cfg(test)]
mod kept_cap_tests {
    use super::{kept_limit, parse_kept_cap};

    #[test]
    fn the_mip_ceiling_scales_with_the_target_and_honours_explicit_limits() {
        assert_eq!(kept_limit(0, None), 128 << 20);
        assert_eq!(kept_limit(7680 << 20, None), 320 << 20);
        assert_eq!(kept_limit(u64::MAX, None), 512 << 20);
        assert_eq!(kept_limit(7680 << 20, Some(0)), 0);
        assert_eq!(kept_limit(7680 << 20, Some(1024 << 20)), 1024 << 20);
    }

    #[test]
    fn the_cap_is_megabytes_and_unset_or_unreadable_is_no_cap() {
        assert_eq!(parse_kept_cap(None), None);
        assert_eq!(parse_kept_cap(Some("")), None);
        assert_eq!(parse_kept_cap(Some("lots")), None);
        assert_eq!(parse_kept_cap(Some("-1")), None);
        assert_eq!(parse_kept_cap(Some(" 512 ")), Some(512 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        // Never overflows.
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }
}

/// The store's look at the card's memory once a drain
/// (`crate::metal::mipcard::drain`).
pub(crate) fn submission() {
    with_mips(|state| state.store.trim());
}

/// Diagnostics builds with `VICTORY_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}


// ---------------------------------------------------------------------------
// Loaded handles: stage two of the port, not built. The front end's
// replacements of the loaded textures' functions are ported and are not
// placed (`apps/victory` `mips.rs`, `install`), so none of these is reached
// in a run; each answers that there is no loaded handle.

/// A loaded texture at its place (`tex_init_loaded_q`): what
/// [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
    /// Maximum prefix the title's CPU row reader can address for this width.
    pub row_prefix_len: usize,
}

/// A loaded handle's own part of its record (stage two: never made).
struct Loading;

/// Stage two, not built: no handle (0), said once.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let texture = l.texture;
    premise(OTHER_KIND, || format!("a loaded handle asked for texture {texture:#x}: stage two of the port is not built"));
    0
}

/// Whether `handle` is a loaded texture's: never (stage two).
pub fn is_loaded(handle: u64) -> bool {
    let _ = handle;
    false
}

/// The texture's memory field names the loaded handle or no longer does:
/// nothing to do (stage two).
pub fn field_names(handle: u64, names: bool) {
    let _ = (handle, names);
}

/// A plain image of level `level` of a loaded handle's texture: none (stage
/// two).
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _ = (handle, level);
    None
}

/// The first bytes of a loaded texture as placed, for the title's row
/// reader: none (stage two).
pub fn placed_row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    let _ = (handle, len);
    None
}

/// The start of a loaded texture's memory as it was placed: none (stage
/// two).
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _ = (handle, len);
    None
}

/// What a resource object asked for at a handle is (`crate::resource`,
/// `create_placed`).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: the title gets no object.
    Mip,
}

/// An object of description `words` asked for at `handle`: counted; a mip
/// texture's views need none.
pub(crate) fn object_asked(handle: u64, words: &[u32; 14]) -> AtHandle {
    add(OBJECTS_ASKED, 1);
    with_mips(|m| {
        if let Err(kind) = record(m, handle).map(|_| ()) {
            premise(kind, || format!("a resource object asked for at {handle:#x} ({words:x?})"));
        }
    });
    AtHandle::Mip
}

/// The bytes of the handles handed out and not released, by what the title
/// asked its allocator for (what the mip ranges would take of the stream
/// pool), and their count.
pub fn outstanding() -> (u64, usize) {
    with_mips(|m| {
        let live = m.slots.iter().filter_map(|s| s.record.as_ref());
        live.fold((0, 0), |(bytes, n), r| (bytes + r.range.size, n + 1))
    })
}

/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
#[allow(dead_code)]
const LAYOUT: usize = 8;
#[allow(dead_code)]
const MAPPED: usize = 9;
#[allow(dead_code)]
const ARENA: usize = 10;
#[allow(dead_code)]
const READ_OBJECT: usize = 11;
#[allow(dead_code)]
const NOT_READ: usize = 12;
#[allow(dead_code)]
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
#[allow(dead_code)]
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (VICTORY_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Counts since the last line. Those of the loaded handles are stage two's.
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
#[allow(dead_code)]
const LOADED_HANDED: usize = 17;
#[allow(dead_code)]
const LOADED_RELEASED: usize = 18;
#[allow(dead_code)]
const LOADED_BYTES: usize = 19;
#[allow(dead_code)]
const UNNAMED: usize = 20;
#[allow(dead_code)]
const OBJECTS_MADE: usize = 21;
#[allow(dead_code)]
const IMAGES_UPLOAD: usize = 22;
#[allow(dead_code)]
const IMAGES_CARD: usize = 23;
#[allow(dead_code)]
const WAIT_US: usize = 24;
#[allow(dead_code)]
const DISCARDED_BYTES: usize = 25;
#[allow(dead_code)]
const RESET_BYTES: usize = 26;
#[allow(dead_code)]
const SHARED_BYTES: usize = 27;
#[allow(dead_code)]
const OUTSIDE_ARENA: usize = 28;
#[allow(dead_code)]
const OUTSIDE_BYTES: usize = 29;
#[allow(dead_code)]
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const BANDED_BYTES: usize = 44;
const TAIL_HITS: usize = 45;
const TAIL_BYTES: usize = 46;
const COUNTS: usize = 47;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counted in every build, not only a diagnostics build:
/// the line is what a measured run goes by.
#[inline]
fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

/// The drain wrote `n` slots showing a handle again.
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

/// The periodic line (`crate::metal::mipcard::drain`, every so many frames,
/// `frames` since the last): the handles' counts since the last line, what
/// stands now, the kept textures; and the premises found wrong since the
/// start, when one of the counts moved since the line last said them.
pub(crate) fn line(frames: u64) {
    #[cfg(windows)]
    mip_ahead::line(frames);
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let mb = |i: usize| c[i] as f64 / (1 << 20) as f64;
    let (live, buffers, kept, kept_bytes, stored) = with_mips(|m| {
        (
            m.slots.iter().filter(|s| s.record.is_some()).count(),
            m.buffers.len(),
            m.store.kept.len(),
            m.store.kept_bytes,
            m.store.by_name.len(),
        )
    });
    let (outstanding, _) = outstanding();
    #[cfg(any(windows, test))]
    if bands::enabled() {
        tracing::info!("mip bands, {frames} frames: {:.1} MiB detiled in parallel", mb(BANDED_BYTES));
    }
    tracing::info!(
        "mip handles, {frames} frames: handed out {} whole, {} in place; level sets grown {}, shrunk {}; released {}; \
         reads {} ({:.1} MiB), detiled {:.1} MiB (no staging memory {}, not detiled {}); card copies {} ({:.1} MiB); \
         views {} (through device 0x230 {}); textures exchanged {}, slots written again {}; objects asked for at a handle \
         {}; now {live} handles standing for {:.0} MiB of the title's ranges, {buffers} buffers waiting for bytes",
        c[HANDED_WHOLE],
        c[HANDED_IN_PLACE],
        c[GROWN],
        c[SHRUNK],
        c[RELEASED],
        c[READS],
        mb(READ_BYTES),
        mb(DETILED_BYTES),
        c[NO_UPLOAD],
        c[NOT_DETILED],
        c[CARD_COPIES],
        mb(CARD_BYTES),
        c[VIEWS],
        c[VIEWS_DEVICE],
        c[EXCHANGED],
        c[SLOTS_REMADE],
        c[OBJECTS_ASKED],
        outstanding as f64 / (1 << 20) as f64,
    );
    tracing::info!(
        "kept mip textures, {frames} frames: changes answered from a shown texture {}, from a kept one {}, not found {}; \
         reads not made {} ({:.1} MiB); textures kept {}, dropped for the ceiling {} ({:.1} MiB), kept ones replaced {}, \
         not indexed {}; now {kept} kept, {:.1} MiB, {} shown; {}",
        c[FROM_SHOWN],
        c[FROM_KEPT],
        c[NOT_FOUND],
        c[READS_SAVED],
        mb(READ_BYTES_SAVED),
        c[KEPT_ENTERED],
        c[DROPPED],
        mb(DROPPED_BYTES),
        c[SUPERSEDED],
        c[NOT_INDEXED],
        kept_bytes as f64 / (1 << 20) as f64,
        stored - kept,
        mipcard::figures(),
    );
    #[cfg(windows)]
    {
        let [nulls, kept, stood] = crate::descriptor::metal::take_mip_slots();
        let w = mipcard::take_null_waits();
        let (late, missed) = crate::descriptor::metal::late_writes();
        tracing::info!(
            "mip handle slots, {frames} frames: made at a handle showing no texture yet {nulls}, {kept} of them kept the same \
             texture's other levels; another handle's levels of the same texture shown for {stood}; handles that then \
             showed one, by frames null: 0 {}, 1 {}, 2-3 {}, 4-15 {}, 16+ {}; since the start, entries the GPU writes \
             {late}, left to the CPU {missed} (expected 0)",
            w[0],
            w[1],
            w[2],
            w[3],
            w[4],
        );
    }
    if reuse_tail() {
        tracing::info!(
            "mip tail reuse, {frames} frames: {} exact misses filled on the card, {:.3} MiB copied",
            c[TAIL_HITS], mb(TAIL_BYTES),
        );
    }
    if c[CHECK_COMPARED] + c[CHECK_UNCOMPARED] > 0 {
        tracing::info!(
            "kept mip textures, the check: pieces compared {}, different {} (expected 0), with nothing to compare {}",
            c[CHECK_COMPARED],
            c[CHECK_DIFFERENT],
            c[CHECK_UNCOMPARED],
        );
    }
    // mac (`VICTORY_MIPS_TEXTURE_EARLY=1`): only where there were any.
    let early = MADE_EARLY.swap(0, Relaxed);
    if early != 0 {
        tracing::info!("mip handles, {frames} frames: textures made by the storage worker that detiled their read {early}");
    }
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
    // mac (`VICTORY_MIP_GAP_REPAIR=1`): levels that did not arrive.
    if let Some(line) = gap::line() {
        tracing::info!("{line}");
    }
}

/// mac: `VICTORY_MIPS_TEXTURE_EARLY=1` (off by default; series 5,
/// the delivery report D4), with `VICTORY_MIPS_ON_CARD`: the Metal
/// texture a read's upload goes into is made by the storage worker that
/// detiled the read ([`landed`]), outside the handles' lock, where it was
/// made by the drain on the submitting thread
/// (`crate::metal::mipcard::record`), which now finds it made. The same
/// texture, made once (`Hosted::texture`), some milliseconds sooner; for a
/// handle released before the drain it is made for nothing. With
/// `VICTORY_METAL_AB=tex_early` in every other 64 frames.
#[cfg(windows)]
fn texture_early() -> bool {
    static SET: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    let (on, halves) = *SET.get_or_init(|| {
        let on = std::env::var("VICTORY_MIPS_TEXTURE_EARLY").is_ok_and(|v| v.trim() == "1");
        let asked = std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "tex_early");
        if on {
            tracing::info!(halves = asked, "VICTORY_MIPS_TEXTURE_EARLY=1: a mip handle's texture is made by the storage worker that detiled its read");
        } else if asked {
            tracing::warn!("VICTORY_METAL_AB=tex_early does nothing: its switch (VICTORY_MIPS_TEXTURE_EARLY=1) is off");
        }
        (on, on && asked)
    });
    on && (!halves || crate::frame::half_b(crate::frame::current()))
}

/// mac: `VICTORY_MIPS_OUTSIDE_LOCK=1` (off by default; series 5,
/// the delivery report D7), with `VICTORY_MIPS_ON_CARD`: two things done
/// under the handles' lock are done outside it. A read's buffer is asked
/// for and zeroed before the lock is taken ([`read_into`]; megabytes at
/// times), and the layout of a shifted description is worked out after the
/// lock is let go ([`landed`]). The same memory and the same layout; the
/// lock is one the recording threads take for every view of a handle. With
/// `VICTORY_METAL_AB=mips_outside` in every other 64 frames.
fn outside_lock() -> bool {
    static SET: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    let (on, halves) = *SET.get_or_init(|| {
        let on = std::env::var("VICTORY_MIPS_OUTSIDE_LOCK").is_ok_and(|v| v.trim() == "1");
        let asked = std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "mips_outside");
        if on {
            tracing::info!(halves = asked, "VICTORY_MIPS_OUTSIDE_LOCK=1: a read's buffer is allocated and a shifted layout worked out outside the mip handles' lock");
        } else if asked {
            tracing::warn!("VICTORY_METAL_AB=mips_outside does nothing: its switch (VICTORY_MIPS_OUTSIDE_LOCK=1) is off");
        }
        (on, on && asked)
    });
    on && (!halves || crate::frame::half_b(crate::frame::current()))
}

/// Textures made by a storage worker ([`texture_early`]), since the line.
static MADE_EARLY: AtomicU64 = AtomicU64::new(0);

/// The switch was asked for and the front end placed nothing.
static NOT_APPLIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The fewest of the finest levels left out of textures from title memory
/// when the switch was asked for and is not applied: without it every level
/// of every texture took the card to 21.8 GiB and Metal's code 8.
const LEFT_OUT_WITHOUT: u32 = 2;

/// `VICTORY_METAL_TEX_MIP_DROP` as set (0 to 3; unset or no number: 0).
fn left_out_asked() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_METAL_TEX_MIP_DROP").ok().and_then(|v| v.parse().ok()).unwrap_or(0).min(3))
}

/// How many of the finest levels a large texture from title memory leaves
/// out: `VICTORY_METAL_TEX_MIP_DROP`, and no fewer than
/// [`LEFT_OUT_WITHOUT`] once [`not_applied`].
pub fn left_out() -> u32 {
    let asked = left_out_asked();
    if NOT_APPLIED.load(Relaxed) { asked.max(LEFT_OUT_WITHOUT) } else { asked }
}

/// The front end was asked for the switch and placed nothing, said before
/// the title runs (so before any texture is made): the levels left out as
/// set, and as they are from now on.
pub fn not_applied() -> (u32, u32) {
    NOT_APPLIED.store(true, Relaxed);
    (left_out_asked(), left_out())
}

/// Whether the switch is on (`VICTORY_MIPS_ON_CARD`, not 0; read once). The
/// front end places its replacements only then, so no handle exists
/// without it.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_MIPS_ON_CARD").is_some_and(|v| !v.is_empty() && v != "0");
        // A slot is written by a blit. A pass that may start its vertex stage
        // beside the one before without waiting for blits (levels 1 and 2 of
        // the bridge's `rr_frag_level`) could read it before that.
        let wait = std::env::var("VICTORY_METAL_RR_FRAG_WAIT").unwrap_or_default();
        let safe = matches!(wait.trim(), "" | "0" | "3");
        if on && !safe {
            tracing::error!(wait, "VICTORY_MIPS_ON_CARD=1 STAYS OFF: it needs VICTORY_METAL_RR_FRAG_WAIT unset, 0 or 3");
        }
        on && safe
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_identity_keeps_the_top_path_bit_and_reserves_zero() {
        let id = |path, index| texture_identity(Content { path, index });
        for index in [0, 1, 0x8000_0001, u32::MAX] {
            let low = id(7, index);
            let high = id(0x8000_0007, index);
            assert_ne!(low, high);
            assert!(low != 0 && high != 0);
        }
        assert_ne!(id(0, u32::MAX), id(1, 0));
        assert_eq!(id(u32::MAX, u32::MAX), 0);
    }

    /// A handle is bit 62, a generation and an index; a view's record
    /// carries its 40 low bits and gives the handle back; generation 0 and
    /// other shapes name no record.
    #[test]
    fn handles_keep_their_shape_through_a_record() {
        let handle = handle_of(0x12_3456, 0xBEEF);
        assert!(is_handle(handle));
        assert!(!is_handle(0xd_4950_0000));
        assert_eq!(parts(handle), Some((0x12_3456, 0xBEEF)));
        assert_eq!(from_record(to_record(handle)), handle);
        assert!(to_record(handle) >> RECORD_BITS == 0);
        // Bits between the record's and bit 62: no handle of ours.
        assert_eq!(parts(handle | 1 << 45), None);
        with_mips(|m| {
            assert_eq!(record(m, handle_of(0xFF_FFF0, 3)).err(), Some(UNKNOWN));
            assert_eq!(record(m, HANDLE).err(), Some(UNKNOWN));
        });
    }

    /// Pieces landed are joined where they meet or touch; a byte two
    /// requests bring counts once and is said.
    #[test]
    fn landed_pieces_join_and_count_once() {
        let mut landed = BTreeMap::new();
        assert_eq!(cover(&mut landed, 0, 16), (16, false));
        assert_eq!(cover(&mut landed, 32, 48), (16, false));
        // Touches both: one range, 16 new bytes.
        assert_eq!(cover(&mut landed, 16, 32), (16, false));
        assert_eq!(landed.iter().map(|(&a, &b)| (a, b)).collect::<Vec<_>>(), [(0, 48)]);
        // Overlaps what landed: 8 new bytes, said.
        assert_eq!(cover(&mut landed, 40, 56), (8, true));
        assert_eq!(cover(&mut landed, 0, 56), (0, true));
        assert_eq!(landed.iter().map(|(&a, &b)| (a, b)).collect::<Vec<_>>(), [(0, 56)]);
    }

    /// A 256x256 BC1 texture of nine levels, as the title's class
    /// description gives it.
    fn desc() -> [u32; 14] {
        [3, 0, 0, 0, 256, 0, 256, 1 | 9 << 16, 71, 1, 0, 0, 0, 0]
    }

    #[test]
    fn preview_requires_matching_content_description_and_recorded_upload() {
        let mut store = Store::default();
        let key = mipcard::desc_key(&desc());
        let name = Name { path: 5, index: 10, first: 1 };
        let make = |level| Hosted::for_handle(&mipcard::handle_shape(&key, level).unwrap()).unwrap();
        let coarse = make(3);
        assert!(store.enter(Name { first: 3, ..name }, key, &coarse, None));
        assert!(store.preview(name, &key, 9).is_none());
        coarse.recorded.store(true, Ordering::Release);
        assert!(Arc::ptr_eq(store.preview(name, &key, 9).unwrap(), &coarse));
        assert!(store.preview(Name { path: 0x8000_0005, ..name }, &key, 9).is_none());
        assert!(store.preview(Name { index: 9, ..name }, &key, 9).is_none());
        assert!(store.preview(name, &[0; 14], 9).is_none());
        assert!(store.preview(name, &key, 1).is_none());
        let exact = make(1);
        assert!(store.enter(name, key, &exact, None));
        assert!(Arc::ptr_eq(store.preview(name, &key, 9).unwrap(), &coarse));
        exact.recorded.store(true, Ordering::Release);
        assert!(Arc::ptr_eq(store.preview(name, &key, 9).unwrap(), &exact));
    }

    #[test]
    fn tail_reuse_requires_a_recorded_matching_read_only_chain() {
        let mut store = Store::default();
        let key = mipcard::desc_key(&desc());
        let source = Name { path: 0x8080_3142, index: 10, first: 1 };
        let request = Name { first: 3, ..source };
        let make = |key: &[u32; 14], first| Hosted::for_handle(&mipcard::handle_shape(key, first).unwrap()).unwrap();
        let resident = make(&key, 1);
        // No hit before the ordered drain, even with every piece in the store.
        assert!(store.enter(source, key, &resident, None));
        assert!(store.finer_source(request, &key).is_none());
        resident.recorded.store(true, Ordering::Release);
        assert!(Arc::ptr_eq(&store.finer_source(request, &key).unwrap(), &resident));
        assert_eq!(store.by_name[&source].users, 1);
        assert!(store.finer_source(Name { path: 0x0080_3142, ..request }, &key).is_none());
        assert!(store.finer_source(Name { index: 11, ..request }, &key).is_none());
        assert!(store.finer_source(request, &[0; 14]).is_none());
        for first in [0, 1, 9, u32::MAX] {
            assert!(store.finer_source(Name { first, ..request }, &key).is_none());
        }
        let nearer = make(&key, 2);
        nearer.recorded.store(true, Ordering::Release);
        assert!(store.enter(Name { first: 2, ..source }, key, &nearer, None));
        assert!(Arc::ptr_eq(&store.finer_source(request, &key).unwrap(), &nearer));
        let exact = make(&key, 3);
        assert!(store.enter(request, key, &exact, None));
        assert!(store.finer_source(request, &key).is_none(), "an exact hit stays on the normal path");
        for (index, value) in [(7, 2 | 9 << 16), (8, 28), (12, 1), (12, 2), (12, 4), (12, 8)] {
            let mut other = key;
            other[11] = 0x109;
            other[index] = value;
            let mut rejected = Store::default();
            let candidate = make(&other, 1);
            candidate.recorded.store(true, Ordering::Release);
            assert!(rejected.enter(source, other, &candidate, None));
            assert!(rejected.finer_source(request, &other).is_none(), "unsupported {index}:{value}");
        }
    }

    /// The op queue is one for the process: the tests that take from it run
    /// one at a time, and no submission of another test's drains it meanwhile.
    struct Alone(#[allow(dead_code)] Vec<std::sync::MutexGuard<'static, ()>>);

    fn alone() -> Alone {
        #[cfg(windows)]
        return Alone(vec![gpu_tests::ONE.lock().unwrap_or_else(|e| e.into_inner()), crate::metal::queue::hold_late_alone()]);
        #[cfg(not(windows))]
        {
            static QUEUE: Mutex<()> = Mutex::new(());
            Alone(vec![QUEUE.lock().unwrap_or_else(|e| e.into_inner())])
        }
    }

    /// [`super::take`], with no stream to wait for.
    fn take() -> Vec<Op> {
        #[cfg(windows)]
        let _burst = mip_ahead::seal();
        let ops = super::take();
        queued(ops.len() as u64);
        ops
    }

    fn range(kind: Kind, first: u32, size: u64) -> Range {
        Range { kind, texinfo: 0x1000, class: 7, desc: desc(), first, size, cpu_read: false, shifted: false, content: None }
    }

    #[cfg(not(windows))]
    #[test]
    fn native_detiling_keeps_cpu_data_without_a_gpu_upload() {
        let shape = mipcard::handle_shape(&desc(), 0).unwrap();
        let hosted = Hosted::for_handle(&shape).unwrap();
        let bytes = vec![0x5a; shape.layout().size as usize];
        let d = detile(&shape, &hosted, (0, 1), 0, &bytes, true, None, DETILED_BYTES, false);
        assert_eq!(d.done, [(0, 0)]);
        assert_eq!(d.cpu, [(0, vec![0x5a; 64 * 64 * 8])]);
        assert!(d.upload.is_none());
    }

    #[test]
    fn hand_out_uses_the_requested_shape_and_the_full_level_count() {
        let _alone = alone();
        for first in [0, 1, 3, 8, 9, 10] {
            let handle = hand_out(&range(Kind::Whole, first, 1 << 20));
            let expected = mipcard::handle_shape(&mipcard::desc_key(&desc()), first);
            with_mips(|m| {
                let c = mip_record(m, handle).unwrap().changes.front().unwrap();
                assert_eq!(c.new, (first, first.max(9)));
                match (&c.shape, &expected) {
                    (Some(a), Some(b)) => assert!(Arc::ptr_eq(a, b)),
                    (None, None) => assert!(c.hosted.is_none()),
                    _ => panic!("wrong shape for first level {first}"),
                }
            });
            release(handle);
        }
    }

    /// A change is complete only when it was issued and every byte of its
    /// reads has landed; a request's destination inside a buffer holds the
    /// buffer, one past it or at a handle is refused; a released handle
    /// names no record.
    #[test]
    fn a_change_waits_for_its_reads() {
        let _alone = alone();
        let layout = mipcard::placed_layout(&desc()).expect("the layout library knows BC1");
        let size = layout.size;
        let handle = hand_out(&range(Kind::Whole, 0, size));
        assert!(is_handle(handle));
        assert!(wants_reads(handle));
        let at = read_into(handle, 0, size) as usize;
        issued(handle);
        assert!(reads_pending(handle));
        assert!(matches!(destination(handle as usize, 16), Destination::Refused));
        assert!(matches!(destination(at + size as usize - 8, 16), Destination::Refused));
        let half = size as usize / 2;
        let first = destination(at, half);
        let second = destination(at + half, size as usize - half);
        assert!(matches!(first, Destination::Buffer(_)));
        landed(first, true);
        assert!(reads_pending(handle), "half of its bytes have landed");
        landed(second, true);
        assert!(!reads_pending(handle));
        // The exchange is queued for the drain (with the upload where Metal
        // is there to stage it).
        assert!(take().iter().any(|op| matches!(op, Op::Shows { handle: h, .. } if *h == handle)));
        release(handle);
        with_mips(|m| assert_eq!(record(m, handle).err(), Some(STALE)));
        assert!(!reads_pending(handle));
    }

    #[cfg(not(windows))]
    #[test]
    fn shrink_publishes_the_new_first_level() {
        let _alone = alone();
        let size = mipcard::placed_layout(&desc()).unwrap().size;
        let handle = hand_out(&range(Kind::InPlace, 0, size));
        let at = read_into(handle, 0, size) as usize;
        issued(handle);
        landed(destination(at, size as usize), true);
        let shown = |ops: &[Op], level| ops.iter().find_map(|op| match op {
            Op::Shows { handle: h, hosted, .. } if *h == handle && hosted.holds(level, 0) && (level == 0 || !hosted.holds(level - 1, 0)) => Some(hosted.clone()),
            _ => None,
        }).unwrap();
        let old = shown(&take(), 0);
        set_levels(handle, 2);
        issued(handle);
        let ops = take();
        assert!(!Arc::ptr_eq(&old, &shown(&ops, 2)));
        assert!(ops.iter().any(|op| matches!(op, Op::Copy { .. })));
        release(handle);
    }

    #[cfg(not(windows))]
    #[test]
    fn split_growth_retains_the_store_user_and_can_retry_the_same_level() {
        let _alone = alone();
        let layout = mipcard::placed_layout(&desc()).unwrap();
        let mut request = range(Kind::InPlace, 1, layout.size);
        let name = Name { path: 0x7157, index: 11, first: 1 };
        request.content = Some(Content { path: name.path, index: name.index });
        let handle = hand_out(&request);
        let at = read_into(handle, 0, layout.size) as usize;
        issued(handle);
        landed(destination(at, layout.size as usize), true);
        let initial = take();
        let [Op::Shows { hosted: old, .. }] = initial.as_slice() else { panic!("expected initial residency") };

        // Two independent buffers, not two requests into a single buffer.
        set_levels(handle, 0);
        let (a, b) = place(&layout, 0, 0);
        let mid = a + (b - a) / 2;
        let left = read_into(handle, a, mid - a) as usize;
        let right = read_into(handle, mid, b - mid) as usize;
        issued(handle);
        landed(destination(right, (b - mid) as usize), true);
        landed(destination(left, (mid - a) as usize), true);
        assert!(!reads_pending(handle));
        assert!(take().is_empty());
        with_mips(|m| {
            let stored = &m.store.by_name[&name];
            assert_eq!(stored.users, 1);
            assert!(Arc::ptr_eq(old, &stored.hosted));
            assert!(!m.store.by_name.contains_key(&Name { first: 0, ..name }));
        });

        set_levels(handle, 0);
        let at = read_into(handle, a, b - a) as usize;
        issued(handle);
        landed(destination(at, (b - a) as usize), true);
        assert!(matches!(take().as_slice(),
            [Op::Copy { from, into, .. }, Op::Shows { hosted, .. }]
                if Arc::ptr_eq(from, old) && Arc::ptr_eq(into, hosted) && hosted.holds(0, 0)));
        release(handle);
    }

    #[cfg(not(windows))]
    #[test]
    fn queued_retry_detiles_the_gap_after_a_failed_growth() {
        check_queued_retry(false);
    }

    #[cfg(not(windows))]
    #[test]
    fn queued_retry_keeps_fine_levels_that_landed_before_the_growth_failed() {
        check_queued_retry(true);
    }

    #[cfg(not(windows))]
    fn check_queued_retry(retry_first: bool) {
        let _alone = alone();
        let layout = mipcard::placed_layout(&desc()).unwrap();
        let handle = hand_out(&range(Kind::InPlace, 1, layout.size));
        let at = read_into(handle, 0, layout.size) as usize;
        issued(handle);
        landed(destination(at, layout.size as usize), true);
        let initial = take();
        let [Op::Shows { hosted: old, .. }] = initial.as_slice() else { panic!("expected initial residency") };

        let (a, b) = place(&layout, 0, 0);
        let request = || {
            set_levels(handle, 0);
            let at = read_into(handle, a, b - a) as usize;
            issued(handle);
            destination(at, (b - a) as usize)
        };
        let failed = (request(), false);
        let retry = (request(), true);
        let [(first, first_ok), (last, last_ok)] = if retry_first { [retry, failed] } else { [failed, retry] };
        landed(first, first_ok);
        assert!(reads_pending(handle));
        assert!(take().is_empty());
        landed(last, last_ok);
        assert!(!reads_pending(handle));
        assert!(matches!(take().as_slice(),
            [Op::Copy { from, into, pieces }, Op::Shows { hosted, .. }]
                if Arc::ptr_eq(from, old) && Arc::ptr_eq(into, hosted) && hosted.holds(0, 0)
                    && *pieces == (1..layout.desc.mips).map(|level| (level, 0)).collect::<Vec<_>>()));
        release(handle);
    }

    #[cfg(not(windows))]
    fn coarse_retry_handle() -> (u64, victory_formats::texture::Layout, Arc<Hosted>) {
        let layout = mipcard::placed_layout(&desc()).unwrap();
        let handle = hand_out(&range(Kind::InPlace, 2, layout.size));
        let at = read_into(handle, 0, layout.size) as usize;
        issued(handle);
        landed(destination(at, layout.size as usize), true);
        let initial = take();
        let [Op::Shows { hosted, .. }] = initial.as_slice() else { panic!("expected initial residency") };
        (handle, layout, hosted.clone())
    }

    #[cfg(not(windows))]
    fn queue_growth<const N: usize>(
        handle: u64, layout: &victory_formats::texture::Layout, first: u32, levels: [u32; N],
    ) -> ([Destination; N], Arc<Hosted>) {
        set_levels(handle, first);
        let reads = levels.map(|level| {
            let (a, b) = place(layout, level, 0);
            destination(read_into(handle, a, b - a) as usize, (b - a) as usize)
        });
        issued(handle);
        let texture = with_mips(|m| record(m, handle).unwrap().changes.back().unwrap().hosted.clone().unwrap());
        (reads, texture)
    }

    #[cfg(not(windows))]
    #[test]
    fn queued_retry_does_not_replace_a_successful_growth() {
        let _alone = alone();
        for retry_first in [true, false] {
            let (handle, layout, old) = coarse_retry_handle();
            let ([original], winner) = queue_growth(handle, &layout, 1, [1]);
            let ([retry], _) = queue_growth(handle, &layout, 1, [1]);
            let order = if retry_first { [retry, original] } else { [original, retry] };
            for read in order {
                landed(read, true);
            }
            assert!(!reads_pending(handle));
            assert!(matches!(take().as_slice(),
                [Op::Copy { from, into, .. }, Op::Shows { hosted, .. }]
                    if Arc::ptr_eq(from, &old) && Arc::ptr_eq(into, &winner) && Arc::ptr_eq(hosted, &winner)));
            release(handle);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn queued_drop_copies_from_the_successful_early_retry() {
        let _alone = alone();
        let (handle, layout, old) = coarse_retry_handle();
        let ([original], _) = queue_growth(handle, &layout, 0, [0]);
        let ([fine, middle], retry) = queue_growth(handle, &layout, 0, [0, 1]);
        set_levels(handle, 1);
        issued(handle);
        landed(middle, true);
        landed(fine, true);
        assert!(take().is_empty());
        landed(original, false);
        assert!(!reads_pending(handle));
        assert!(matches!(take().as_slice(),
            [Op::Copy { from, into, .. }, Op::Shows { hosted, .. },
             Op::Copy { from: source, into: dropped, pieces }, Op::Shows { hosted: last, .. }]
                if Arc::ptr_eq(from, &old) && Arc::ptr_eq(into, &retry) && Arc::ptr_eq(hosted, &retry)
                    && Arc::ptr_eq(source, &retry) && Arc::ptr_eq(dropped, last) && !last.holds(0, 0)
                    && *pieces == (1..layout.desc.mips).map(|l| (l, 0)).collect::<Vec<_>>()));
        release(handle);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_further_growth_can_supply_the_gap_left_by_a_failed_one() {
        let _alone = alone();
        let (handle, layout, old) = coarse_retry_handle();
        let ([first], _) = queue_growth(handle, &layout, 1, [1]);
        let ([fine, middle], winner) = queue_growth(handle, &layout, 0, [0, 1]);
        landed(fine, true);
        landed(middle, true);
        assert!(take().is_empty());
        landed(first, false);
        assert!(!reads_pending(handle));
        assert!(matches!(take().as_slice(),
            [Op::Copy { from, into, pieces }, Op::Shows { hosted, .. }]
                if Arc::ptr_eq(from, &old) && Arc::ptr_eq(into, &winner) && Arc::ptr_eq(hosted, &winner)
                    && *pieces == (2..layout.desc.mips).map(|l| (l, 0)).collect::<Vec<_>>()));
        release(handle);
    }

    #[cfg(not(windows))]
    #[test]
    fn an_early_duplicate_cannot_publish_the_cpu_copy_of_level_zero() {
        let _alone = alone();
        let layout = mipcard::placed_layout(&desc()).unwrap();
        let mut range = range(Kind::InPlace, 1, layout.size);
        range.cpu_read = true;
        let handle = hand_out(&range);
        let at = read_into(handle, 0, layout.size) as usize;
        issued(handle);
        landed(destination(at, layout.size as usize), true);
        let _ = take();
        assert!(cpu_image(handle).is_none());
        let ([original], _) = queue_growth(handle, &layout, 0, [0]);
        let ([early], _) = queue_growth(handle, &layout, 0, [0]);
        landed(early, true);
        assert!(cpu_image(handle).is_none());
        landed(original, true);
        assert!(cpu_image(handle).is_some());
        assert!(!reads_pending(handle));
        let _ = take();
        release(handle);
    }

    #[cfg(not(windows))]
    #[test]
    fn interleaved_growths_cannot_combine_partial_retries() {
        let _alone = alone();
        for complete in [false, true] {
            let (handle, layout, old) = coarse_retry_handle();
            let ([first], _) = queue_growth(handle, &layout, 1, [1]);
            let ([second], _) = queue_growth(handle, &layout, 0, [0]);
            let ([middle, fine], retry) = queue_growth(handle, &layout, 0, [1, 0]);
            // Two textures cover the gap between them. Neither is complete.
            landed(middle, true);
            landed(second, true);
            landed(first, false);
            assert!(reads_pending(handle));
            assert!(take().is_empty());
            landed(fine, complete);
            assert!(!reads_pending(handle));
            let ops = take();
            if complete {
                assert!(matches!(ops.as_slice(),
                    [Op::Copy { from, into, pieces }, Op::Shows { hosted, .. }]
                        if Arc::ptr_eq(from, &old) && Arc::ptr_eq(into, &retry) && Arc::ptr_eq(hosted, &retry)
                            && *pieces == (2..layout.desc.mips).map(|l| (l, 0)).collect::<Vec<_>>()));
            } else {
                assert!(ops.is_empty());
                with_mips(|m| {
                    let r = record(m, handle).unwrap();
                    assert!(r.shown_whole && r.target == 2 && Arc::ptr_eq(&r.shown.as_ref().unwrap().2, &old));
                });
            }
            release(handle);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn queued_drop_cannot_inherit_missing_levels_but_a_valid_drop_still_runs() {
        let _alone = alone();
        let size = mipcard::placed_layout(&desc()).unwrap().size;
        let handle = hand_out(&range(Kind::InPlace, 3, size));
        let at = read_into(handle, 0, size) as usize;
        issued(handle);
        landed(destination(at, size as usize), true);
        let initial = take();
        let [Op::Shows { hosted: old, .. }] = initial.as_slice() else { panic!("expected initial residency") };

        set_levels(handle, 1);
        let at = read_into(handle, 0, size) as usize;
        issued(handle);
        for first in [2, 4] {
            set_levels(handle, first);
            issued(handle);
        }
        assert!(take().is_empty());
        landed(destination(at, size as usize), false);
        assert!(matches!(take().as_slice(),
            [Op::Copy { from, into, .. }, Op::Shows { hosted, .. }]
                if Arc::ptr_eq(from, old) && Arc::ptr_eq(into, hosted)
                    && hosted.holds(4, 0) && !hosted.holds(3, 0)));
        release(handle);
    }

    #[test]
    fn two_drops_queue_each_copy_immediately_before_its_exchange() {
        let _alone = alone();
        let layout = mipcard::placed_layout(&desc()).unwrap();
        let handle = hand_out(&range(Kind::InPlace, 0, layout.size));
        let at = read_into(handle, 0, layout.size) as usize;
        issued(handle);
        landed(destination(at, layout.size as usize), true);
        let initial = take();
        let Some(Op::Shows { handle: h, hosted: base, whole: true, asked: Some(_) }) = initial.last() else {
            panic!("expected the initial exchange after any upload");
        };
        assert_eq!(*h, handle);

        // Both changes are ready before the next drain. The second must
        // read from the first destination, and never from the original.
        for first in [1, 3] {
            set_levels(handle, first);
            issued(handle);
        }
        let ops = take();
        let [
            Op::Copy { from, into, pieces },
            Op::Shows { handle: a, hosted: middle, whole: true, asked: None },
            Op::Copy { from: next, into: end, pieces: rest },
            Op::Shows { handle: b, hosted: last, whole: true, asked: None },
        ] = ops.as_slice() else {
            panic!("expected two copy/exchange pairs");
        };
        assert_eq!((*a, *b), (handle, handle));
        assert!(Arc::ptr_eq(from, base) && Arc::ptr_eq(into, middle));
        assert!(Arc::ptr_eq(next, middle) && Arc::ptr_eq(end, last));
        assert!(!Arc::ptr_eq(base, middle) && !Arc::ptr_eq(middle, last));
        assert!(pieces.iter().copied().eq((1..layout.desc.mips).map(|l| (l, 0))));
        assert!(rest.iter().copied().eq((3..layout.desc.mips).map(|l| (l, 0))));
        release(handle);
    }

    /// An in-place handle's changes complete in the order they were
    /// opened: a drop opened behind a growth waits for the growth's reads.
    #[test]
    fn changes_complete_in_their_order() {
        let _alone = alone();
        let layout = mipcard::placed_layout(&desc()).expect("the layout library knows BC1");
        let handle = hand_out(&range(Kind::InPlace, 3, layout.size));
        issued(handle);
        let shows = |ops: &[Op]| ops.iter().filter(|op| matches!(op, Op::Shows { handle: h, .. } if *h == handle)).count();
        // (Nothing read: the hand-out's change is complete at its issue.)
        assert_eq!(shows(&take()), 1);
        set_levels(handle, 2);
        let (a, b) = place(&layout, 2, 0);
        let at = read_into(handle, a, b - a) as usize;
        issued(handle);
        set_levels(handle, 4);
        issued(handle);
        assert_eq!(shows(&take()), 0, "the drop waits behind the growth");
        landed(destination(at, (b - a) as usize), true);
        assert_eq!(shows(&take()), 2);
        release(handle);
    }

    /// Where the layout puts a level, and a layout relocated to a read of
    /// that level alone.
    #[test]
    fn a_read_of_one_level_is_cut_at_its_place() {
        let layout = mipcard::placed_layout(&desc()).expect("the layout library knows BC1");
        let (a, b) = place(&layout, 0, 0);
        assert!(b > a && b <= layout.size);
        let r = relocated(&layout, 0, a, b - a, &[(0, 0)], 0);
        assert_eq!((r.slices, r.size, r.mips[0].offset), (1, b - a, 0));
        // 64 rows of 64 blocks of 8 bytes.
        assert_eq!(rows_of(&layout, 0), (512, 512 * 64, 1));
    }
}
