//! Mip streaming's functions that name memory, replaced whole.
//!
//! The title kept the address of a range of its memory where a texture's
//! levels lived: in the texture's memory field (+0x18) and in a job entry's
//! memory field (+8); it read the levels' bytes into the range, made its
//! views at the address, mapped and unmapped the range's pages and gave it
//! back to its allocator. The functions that did so are replaced whole here
//! (`victory_loader::replace`, no original kept, no byte edited): each is the
//! title's function transcribed branch for branch from its decompilation and
//! its disassembly, its slot, entry and texture writes and its calls as the
//! title's, and only the lines that named memory changed. Where the title
//! asked its allocator for a range, the layer hands out a handle
//! (`victory_gpu::mips`); a read's destination is the layer's buffer for the
//! handle's open change, and no read is made for a change the layer
//! answered from a texture it has on the card (the kept textures: the
//! handle's range names its content, [`At::content`]); a mapping command is
//! a change of the handle's level set or nothing; a free is the handle's
//! release; a view at a handle is the
//! layer's view. The functions run where the title's did: the mip functions
//! on the stream tick's thread under `g_tex_mip_lock`, the address getter and
//! the view writers on whatever thread makes or views a texture, the reader
//! where the title calls it.
//!
//! The count of the stream pool (`xmem_stream_pool_release`) is the title's,
//! except that a small range (one whose rounded size is not a multiple of
//! 64 KiB: the title's own test at its release) is counted at its size where
//! the console counted the bucket blocks the range lay in: added to the
//! residency update's counter when it is handed out, taken from it (or
//! released) when it is given back. The size each small handle was counted
//! at is kept until its release. A job sets pages aside by the console's
//! blocks, so its small ranges can come to more than that: with
//! `VICTORY_MIP_POOL_OWED=1` the count is then owed the difference, and the
//! next releases pay it ([`settle`]); without, the title stops itself.
//!
//! Loaded textures (a resource's, whole in title memory) are not handled
//! here: their functions stand, and their memory is the title's.
//!
//! From the WinMac port (525a124, GPL-3.0, apps/winmac/src/mips.rs), line
//! for line; its second part, the loaded textures, is not taken.
//!
//! Notation: `cur` the levels an entry holds now (qword 0 bits 0-2), `w` the
//! levels it wants (bits 61-63), `n` the class's count of levels that reload
//! whole (class dword +4 bits 24-26), `E` the class's level entries (dword +4
//! bits 0-2, one more when the class key is 0x10000000 or above); a count of
//! `k` levels starts at entry `E - k`. Branch labels are the title's addresses.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use victory_game::hooks::Function;
use victory_gpu::mips::{self as layer, Kind, Range};

/// The table of the build and where the image is.
struct At {
    m: &'static victory_game::mips::Mips,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("set before the replacements are placed")
}

/// The job entry's texinfo bits.
const TEXINFO: u64 = 0x1FFF_FFFF_FFFF_FFF8;

/// A value of `T` at `at` (title memory, any alignment).
///
/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

/// # Safety
/// `at` is writable for `T`.
unsafe fn put<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// A block handed to title code by address, as the title's own stack
/// blocks: 16-byte aligned, zeroed.
#[repr(C, align(16))]
struct Block<const N: usize>([u8; N]);

impl<const N: usize> Block<N> {
    fn new() -> Self {
        Self([0; N])
    }
    fn at(&self) -> usize {
        self.0.as_ptr() as usize
    }
    /// The address for title code that writes the block.
    fn at_mut(&mut self) -> usize {
        self.0.as_mut_ptr() as usize
    }
    fn u32(&mut self, offset: usize, value: u32) {
        self.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn u64(&mut self, offset: usize, value: u64) {
        self.0[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn f32(&mut self, offset: usize, value: f32) {
        self.u32(offset, value.to_bits());
    }
    fn get32(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.0[offset..offset + 4].try_into().expect("four bytes"))
    }
    fn get_u16(&self, offset: usize) -> u16 {
        u16::from_le_bytes(self.0[offset..offset + 2].try_into().expect("two bytes"))
    }
    fn u16(&mut self, offset: usize, value: u16) {
        self.0[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn get64(&self, offset: usize) -> u64 {
        u64::from_le_bytes(self.0[offset..offset + 8].try_into().expect("eight bytes"))
    }
    /// 16 bytes from title memory at `from`.
    ///
    /// # Safety
    /// `from` is readable for 16 bytes.
    unsafe fn copy16(&mut self, offset: usize, from: usize) {
        // SAFETY: by the caller.
        let bytes: [u8; 16] = unsafe { get(from) };
        self.0[offset..offset + 16].copy_from_slice(&bytes);
    }
}

/// The title's calls. Every argument goes as a full register or stack slot.
impl At {
    fn f(&self, rva: usize) -> usize {
        self.base.wrapping_add(rva)
    }
    fn g(&self, rva: usize) -> usize {
        self.base.wrapping_add(rva)
    }
    /// # Safety
    /// `rva` is a title function of no argument.
    unsafe fn call0(&self, rva: usize) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn() -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f()
    }
    /// # Safety
    /// `rva` is a title function of these arguments.
    unsafe fn call1(&self, rva: usize, a: u64) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a)
    }
    /// # Safety
    /// As [`At::call1`].
    unsafe fn call2(&self, rva: usize, a: u64, b: u64) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a, b)
    }
    /// # Safety
    /// As [`At::call1`].
    unsafe fn call3(&self, rva: usize, a: u64, b: u64, c: u64) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a, b, c)
    }
    /// # Safety
    /// As [`At::call1`].
    unsafe fn call4(&self, rva: usize, a: u64, b: u64, c: u64, d: u64) -> u64 {
        // SAFETY: by the caller.
        let f: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a, b, c, d)
    }

    fn pool_release(&self, bytes: u64) {
        // mac (`VICTORY_MIP_POOL_OWED=1`): less what the count is owed.
        let bytes = if owes() { settle(&POOL_OWED, i64::try_from(bytes).unwrap_or(i64::MAX)) } else { bytes };
        if bytes != 0 || !owes() {
            // SAFETY: `xmem_stream_pool_release(bytes)`.
            unsafe { self.call1(self.m.calls.pool_release, bytes) };
        }
    }
    /// What a job gives back as its reads are issued ([`job_gives`]).
    fn pool_after_job(&self, pages_in: i32, small: i32) {
        let gives = job_gives(pages_in, small);
        if gives < 0 {
            static SAID: AtomicU64 = AtomicU64::new(0);
            let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    "mips: a streaming job's small textures came to {} bytes more than it had set aside, {n} times so far: {}",
                    gives.unsigned_abs(),
                    if owes() {
                        "the next textures given back pay for them (VICTORY_MIP_POOL_OWED=1)"
                    } else {
                        "the title may stop itself at title+0x221c150 (VICTORY_MIP_POOL_OWED=1 has the next ones pay)"
                    }
                );
            }
        }
        if !owes() {
            // As it was: 32 bits of pages, and a difference below 0 as a huge count.
            self.pool_release(i64::from(pages_in.wrapping_shl(16)).wrapping_sub(i64::from(small)) as u64);
        } else if gives < 0 {
            settle(&POOL_OWED, gives);
        } else {
            self.pool_release(gives as u64);
        }
    }
    fn round_size(&self, bytes: u32) -> u32 {
        // SAFETY: `xmem_mip_round_alloc_size(bytes) -> bytes`.
        unsafe { self.call1(self.m.calls.round_size, u64::from(bytes)) as u32 }
    }
    fn name_hash(&self, texinfo: usize) -> u64 {
        // SAFETY: `tex_mip_texinfo_name_hash(texinfo)`.
        unsafe { self.call1(self.m.calls.name_hash, texinfo as u64) }
    }
    /// `xmem_stream_read_to_address_q` of level entry `entry` (from `extra`
    /// bytes into it) of the texinfo's file into `destination`.
    fn read(&self, texinfo: usize, entry: u32, extra: u32, destination: *mut u8, size: u32) {
        let c = &self.m.calls;
        // SAFETY: the title's texinfo; `tex_mip_file_offset_q(texinfo, entry)`,
        // `tex_mip_file_object_q(file index)` (byte +4), then the read of
        // (file, offset, destination, destination offset, size).
        unsafe {
            let offset = self.call2(c.file_offset, texinfo as u64, u64::from(entry)).wrapping_add(u64::from(extra));
            let file = self.call1(c.file_object, u64::from(get::<u8>(texinfo + 4)));
            let f: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = std::mem::transmute(self.f(c.read));
            f(file, offset, destination as u64, 0, u64::from(size));
        }
    }
    /// [`At::read`] of level entry `entry` (from `extra` bytes into it) into
    /// `handle`'s open change at `offset` of its range, `size` bytes; when
    /// `wants` is false (the layer answered the change from a texture on the
    /// card, `layer::wants_reads`) no read is made, and that is counted.
    #[allow(clippy::too_many_arguments)]
    fn read_for(&self, handle: u64, wants: bool, texinfo: usize, entry: u32, extra: u32, offset: u32, size: u32) {
        if wants {
            self.read(texinfo, entry, extra, layer::read_into(handle, u64::from(offset), u64::from(size)), size);
        } else {
            layer::not_read(u64::from(size));
        }
    }
    fn take_storage(&self, texture: u64, from: u64) {
        // SAFETY: `tex_take_storage_or_release_deferred_q(texture, from)`.
        unsafe { self.call2(self.m.calls.take_storage, texture, from) };
    }
    fn release_ref(&self, texture: u64) {
        // SAFETY: `tex_release_ref(texture)`.
        unsafe { self.call1(self.m.calls.release_ref, texture) };
    }
    /// The texture's view from level `first` on. A texture without a view has none to set, and the title's function reads
    /// the view without a look: with [`spares_views`] it is not called for one (a view made later does not get the level
    /// from here).
    fn set_min_mip(&self, texture: u64, first: u32) -> bool {
        // SAFETY: the title's texture object, its view's address in the word at +0x28.
        if spares_views() && (texture == 0 || unsafe { get::<u64>(texture as usize + 0x28) } == 0) {
            no_view(&format!("texture {texture:#x}, to be shown from level {first} on"));
            return false;
        }
        // SAFETY: `desc_texture_srv_set_min_mip(texture, 2, first)`.
        unsafe { self.call3(self.m.calls.set_min_mip, texture, 2, u64::from(first)) };
        true
    }
    fn slot_set_min_mip(&self, texinfo: usize, first: u32) {
        // SAFETY: `tex_mip_slot_srv_set_min_mip(slot index, first)`.
        unsafe { self.call2(self.m.calls.slot_set_min_mip, u64::from(get::<u16>(texinfo + 6)), u64::from(first)) };
    }
    /// `tex_create_thunk(owner, desc, cpu 1, mapping 2, placement, bind 8,
    /// gpu 0, clear, packed 0, existing 0)`, placed at `address` with a view
    /// of `view_size` bytes, as both mip sites build it.
    fn create_texture(&self, owner: u64, class: Class, address: u64, view_size: u64) -> u64 {
        let mut placement = Block::<48>::new();
        placement.u64(0x10, address);
        placement.u64(0x18, view_size);
        let clear = Block::<16>::new();
        // SAFETY: the title's function of ten arguments; the blocks live
        // through the call.
        unsafe {
            let f: extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> u64 =
                std::mem::transmute(self.f(self.m.calls.create_texture));
            f(owner, class.desc() as u64, 1, 2, placement.at() as u64, 8, 0, clear.at() as u64, 0, 0)
        }
    }
    /// `tex_desc_to_d3d_desc_thunk(out, desc, bind, 1)`.
    fn d3d_desc(&self, out: &mut Block<56>, desc: usize, bind: u16) {
        // SAFETY: the title's description at `desc`; `out` 56 bytes.
        unsafe { self.call4(self.m.calls.d3d_desc, out.at_mut() as u64, desc as u64, u64::from(bind), 1) };
    }
    fn tracked(&self, texture: usize) -> bool {
        // SAFETY: the title's texture and its global.
        unsafe { get::<u16>(texture + 0x12).wrapping_sub(1) < get::<u16>(self.g(self.m.globals.tracked)) }
    }
    fn class(&self, texinfo: usize) -> Class {
        // SAFETY: the title's texinfo.
        let key = unsafe { get::<u32>(texinfo) };
        Class(self.g(self.m.globals.classes) + 56 * (key as usize & 0xFFF))
    }
    /// What names the texinfo's content but its first level
    /// (`victory_gpu::mips::Content`): the hash of its file's path (the
    /// file record's +36) and its index in the file's texinfos, as
    /// `tex_mip_texinfo_name_hash` computes it. None with no
    /// record, or a texinfo before the record's texinfos.
    fn content(&self, texinfo: usize) -> Option<layer::Content> {
        // SAFETY: the title's texinfo and its array of file records.
        unsafe {
            let file = get::<usize>(self.g(self.m.globals.files) + 8 * usize::from(get::<u8>(texinfo + 4)));
            if file == 0 {
                return None;
            }
            let first = get::<usize>(file);
            let index = texinfo.checked_sub(first)? & 0x7_FFFF_FFF8;
            Some(layer::Content { path: get::<u32>(file + 36), index: (index / 8) as u32 })
        }
    }
    fn slot(&self, texinfo: usize) -> Slot {
        // SAFETY: the title's slot array (a pointer to it) and texinfo.
        unsafe { Slot(get::<usize>(self.g(self.m.globals.slots)) + 16 * usize::from(get::<u16>(texinfo + 6))) }
    }
}

/// A class table entry (56 bytes).
#[derive(Clone, Copy)]
struct Class(usize);

impl Class {
    fn word(self, offset: usize) -> u16 {
        // SAFETY: inside the title's class entry.
        unsafe { get(self.0 + offset) }
    }
    fn key(self) -> u32 {
        // SAFETY: as above.
        unsafe { get(self.0) }
    }
    fn d1(self) -> u32 {
        // SAFETY: as above.
        unsafe { get(self.0 + 4) }
    }
    fn n(self) -> u32 {
        (self.d1() >> 24) & 7
    }
    /// Description flag 0x8000000: the view of a whole swap moves at the
    /// release, not at the swap-in.
    fn late_view(self) -> bool {
        self.d1() & 0x800_0000 != 0
    }
    /// `E`: the class's level entries.
    fn entries(self) -> u32 {
        (self.d1() & 7) + u32::from(self.key() >= 0x1000_0000)
    }
    /// The entry where a count of `k` levels starts.
    fn first(self, k: u32) -> u32 {
        self.entries().wrapping_sub(k)
    }
    /// The level entry's offset and pages in the full layout (4 KiB units).
    fn offset(self, entry: u32) -> u16 {
        self.word(24 + 2 * entry as usize)
    }
    fn pages(self, entry: u32) -> u16 {
        self.word(32 + 2 * entry as usize)
    }
    fn slices(self) -> u16 {
        self.word(40)
    }
    fn stride(self) -> u16 {
        self.word(42)
    }
    /// The full texture's bytes (+44) and the in-place base (+48).
    fn size(self) -> u32 {
        // SAFETY: inside the class entry.
        unsafe { get(self.0 + 44) }
    }
    fn base(self) -> u16 {
        self.word(48)
    }
    fn desc(self) -> usize {
        self.0 + 8
    }
}

/// A mip slot (16 bytes): +0 the texture, +8 a dword, +11 the loads
/// pending, +12 the levels requested, +14 the levels resident.
#[derive(Clone, Copy)]
struct Slot(usize);

impl Slot {
    fn texture(self) -> u64 {
        // SAFETY: the title's slot.
        unsafe { get(self.0) }
    }
    fn set_texture(self, texture: u64) {
        // SAFETY: as above.
        unsafe { put(self.0, texture) }
    }
    fn dword8(self) -> u32 {
        // SAFETY: as above.
        unsafe { get(self.0 + 8) }
    }
    fn pending(self) -> &'static AtomicU8 {
        // SAFETY: the title's byte, which it changes with locked
        // instructions.
        unsafe { &*((self.0 + 11) as *const AtomicU8) }
    }
    fn requested(self) -> u8 {
        // SAFETY: as above.
        unsafe { get(self.0 + 12) }
    }
    fn set_requested(self, levels: u32) {
        // SAFETY: as above.
        unsafe { put(self.0 + 12, levels as u8) }
    }
    fn resident(self) -> u8 {
        // SAFETY: as above.
        unsafe { get(self.0 + 14) }
    }
    fn set_resident(self, levels: u32) {
        // SAFETY: as above.
        unsafe { put(self.0 + 14, levels as u8) }
    }
    /// The first level the view shows: of min(requested, resident) levels,
    /// 15 (the coarsest only) for none.
    fn shown(self, class: Class) -> u32 {
        let levels = self.requested().min(self.resident());
        if levels != 0 { class.first(u32::from(levels)) } else { 15 }
    }
}

/// A job entry (16 bytes): the levels and the texinfo, then the memory.
#[derive(Clone, Copy)]
struct Entry(usize);

impl Entry {
    fn levels(self) -> u64 {
        // SAFETY: the title's job entry.
        unsafe { get(self.0) }
    }
    fn texinfo(self) -> usize {
        (self.levels() & TEXINFO) as usize
    }
    fn cur(self) -> u32 {
        (self.levels() & 7) as u32
    }
    fn wanted(self) -> u32 {
        (self.levels() >> 61) as u32
    }
    fn memory(self) -> u64 {
        // SAFETY: as above.
        unsafe { get(self.0 + 8) }
    }
    fn set_memory(self, memory: u64) {
        // SAFETY: as above.
        unsafe { put(self.0 + 8, memory) }
    }
}

/// A texture's memory field.
fn memory(texture: u64) -> u64 {
    // SAFETY: the title's texture.
    unsafe { get(texture as usize + 0x18) }
}

fn set_memory(texture: u64, value: u64) {
    // SAFETY: the title's texture.
    unsafe { put(texture as usize + 0x18, value) }
}

/// mac (`VICTORY_MIP_POOL_OWED=1`, off unless set): whether bytes a job would take from the stream pool's count are owed.
/// From larp (da3ec4ed, GPL-3.0-or-later, `apps/larp/src/mips.rs`), whose title stopped there; ours has not been seen to.
fn owes() -> bool {
    #[cfg(test)]
    if let Some(asked) = tests::OWES.with(|o| o.get()) {
        return asked;
    }
    static OWES: LazyLock<bool> = LazyLock::new(|| std::env::var("VICTORY_MIP_POOL_OWED").is_ok_and(|v| v.trim() == "1"));
    *OWES
}

/// mac (`VICTORY_MIP_NO_VIEW=1`, off unless set): whether a texture that has no view is left alone where its view is to show
/// other levels, in place of a read through a null address. From larp (eb3e34e5, GPL-3.0-or-later, `apps/larp/src/mips.rs`),
/// as a guard: neither there nor here was a run seen to get there.
fn spares_views() -> bool {
    #[cfg(test)]
    if let Some(asked) = tests::SPARES_VIEWS.with(|o| o.get()) {
        return asked;
    }
    static SPARES: LazyLock<bool> = LazyLock::new(|| std::env::var("VICTORY_MIP_NO_VIEW").is_ok_and(|v| v.trim() == "1"));
    *SPARES
}

/// Changes of a view that was not there, left out.
static NO_VIEW: AtomicU64 = AtomicU64::new(0);

#[cold]
fn no_view(what: &str) {
    let times = NO_VIEW.fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::warn!(times, "mips: VICTORY_MIP_NO_VIEW: {what}, has no view, which ends the title otherwise: left alone (times: since the start)");
    }
}

/// Bytes the stream pool's count is short of what is handed out.
static POOL_OWED: AtomicU64 = AtomicU64::new(0);

/// What of `gives` bytes is released to the title's count once `owed` is paid
/// from it. The title's release takes an unsigned count and stops the title
/// (0x80000003 at +0x221C150) at one larger than what the pool has in use, so
/// bytes to take from the pool (`gives` below 0) are owed instead, and the
/// next ones given pay for them.
fn settle(owed: &AtomicU64, gives: i64) -> u64 {
    let left = |owed: u64| i128::from(gives) - i128::from(owed);
    // Relaxed: the number is all there is to it.
    let before = owed
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |owed| Some((-left(owed)).clamp(0, i128::from(u64::MAX)) as u64))
        .unwrap_or_else(|owed| owed);
    u64::try_from(left(before)).unwrap_or(0)
}

/// What a job gives back to the stream pool's count as its reads are issued:
/// the 64 KiB pages it had set aside for whole ranges, less the small ranges
/// handed out for it. Below 0 where those came to more.
fn job_gives(pages_in: i32, small: i32) -> i64 {
    (i64::from(pages_in) << 16) - i64::from(small)
}

/// What a premise of these replacements that turns out wrong looks like;
/// each said once (a release build prints them).
#[derive(Clone, Copy)]
enum Warn {
    /// A value the title gives back, or asks about, as a handle is not one.
    NotHandle,
    /// A small handle given back with no size counted for it, or at another
    /// size than it was counted at.
    SmallCount,
    /// `tex_get_gpu_address` asked of a texture whose memory is a mip
    /// handle.
    AddressOfHandle,
    /// A view at a handle through the alias-format path.
    ViewOfHandle,
    /// The CPU reader's texture: none, its memory no handle, or a handle
    /// not handed out for a CPU reader.
    Reader,
    /// The reader's plain image does not fit the item.
    ReaderImage,
}

static WARNED: [AtomicBool; 6] = [const { AtomicBool::new(false) }; 6];

fn warn(kind: Warn, what: impl FnOnce() -> String) {
    if !WARNED[kind as usize].swap(true, Ordering::Relaxed) {
        tracing::warn!("mips: {}", what());
    }
}

/// A branch of the title's function that is not transcribed (each named
/// where it stands): one its callers cannot reach, or one where the title
/// itself stops at a breakpoint. Said, then the process stops.
fn unreached(address: u64, what: &str) -> ! {
    tracing::error!("mips: the title's branch at {address:#x} was reached ({what}), which is not transcribed; stopping");
    // (The log is written as it is said; said again where a run's own
    // output goes, so that this stop is not taken for a crash.)
    println!("mips on card   STOPPED on purpose: the title's branch at {address:#x} was reached ({what})");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    std::process::abort()
}

/// The size each small whole handle was counted at.
static SMALL: LazyLock<Mutex<HashMap<u64, u32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The handles handed out for the title's CPU reader.
static CPU_READ: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// The title's test at a release: a rounded size that is not a multiple
/// of 64 KiB is a small range (`(u16)size != 0`).
fn small(size: u32) -> bool {
    size as u16 != 0
}

/// A handle for the class's texture at `texinfo`: `kind`, from level entry
/// `first`, of `size` bytes asked; `hash` the texinfo's name hash.
fn hand_out(t: &At, kind: Kind, texinfo: usize, class: Class, first: u32, size: u32, hash: u64) -> u64 {
    let mut desc = Block::<56>::new();
    t.d3d_desc(&mut desc, class.desc(), 8);
    let cpu_read = hash == t.m.globals.readback_hash;
    // The title's view of a cube in a whole range names level 0 of the
    // description shifted to the range's first level
    // (`desc_rewrite_texture_srv_mip_range`): the
    // range's bytes are that image. The description's array size (+4), kind
    // (+6, 2 a cube), levels (+0xA) and flags (+0xC, +0xD), as the view
    // writer reads them from the texture's copy.
    let d = class.desc();
    // SAFETY: the class entry's description.
    let (array, dim, levels, flags12, flags13) =
        unsafe { (get::<u16>(d + 4), get::<u8>(d + 6), get::<u8>(d + 0xA), get::<u8>(d + 0xC), get::<i8>(d + 0xD)) };
    let shifted = kind == Kind::Whole
        && dim == 2
        && array < 7
        && flags13 >= 0
        && flags12 & 0x10 == 0
        && first != u32::from(levels).wrapping_sub(1);
    let range = Range {
        kind,
        texinfo,
        // SAFETY: the class entry's first qword.
        class: unsafe { get(class.0) },
        desc: std::array::from_fn(|i| desc.get32(4 * i)),
        first,
        size: u64::from(size),
        cpu_read,
        shifted,
        content: t.content(texinfo),
    };
    let handle = layer::hand_out(&range);
    if cpu_read {
        CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).insert(handle);
    }
    handle
}

/// A whole handle of `size` (rounded) bytes, counted: a small one at its
/// size into `counter`.
fn hand_out_whole(t: &At, texinfo: usize, class: Class, first: u32, size: u32, hash: u64, counter: &mut i32) -> u64 {
    let handle = hand_out(t, Kind::Whole, texinfo, class, first, size, hash);
    if small(size) {
        SMALL.lock().unwrap_or_else(|e| e.into_inner()).insert(handle, size);
        *counter = counter.wrapping_add(size as i32);
    }
    handle
}

/// Releases `handle`, a whole range the title gives back at `size`
/// (rounded) bytes: the bytes it was counted at if it is small, None if
/// not.
fn release_whole(handle: u64, size: u32) -> Option<u32> {
    if !layer::is_handle(handle) {
        warn(Warn::NotHandle, || format!("a whole range given back is no handle ({handle:#x})"));
        return None;
    }
    let counted = SMALL.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    layer::release(handle);
    match counted {
        Some(bytes) if bytes != size => {
            warn(Warn::SmallCount, || format!("a small handle given back at {size:#x} bytes was counted at {bytes:#x}"));
            Some(bytes)
        }
        Some(bytes) => Some(bytes),
        None if small(size) => {
            warn(Warn::SmallCount, || format!("a small handle given back at {size:#x} bytes was not counted"));
            Some(size)
        }
        None => None,
    }
}

/// Releases an in-place handle.
fn release_in_place(handle: u64) {
    if !layer::is_handle(handle) {
        warn(Warn::NotHandle, || format!("an in-place range given back is no handle ({handle:#x})"));
        return;
    }
    CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    layer::release(handle);
}

/// The in-place handle `handle` holds the levels from entry `first` on.
/// `Some(end)` (`VICTORY_MIP_GAP_REPAIR=1`): the reads of this change are to
/// bring the entries from `first` up to `end` (`layer::set_levels`).
fn set_levels(handle: u64, first: u32) -> Option<u32> {
    if layer::is_handle(handle) {
        layer::set_levels(handle, first)
    } else {
        warn(Warn::NotHandle, || format!("an in-place texture's memory is no handle ({handle:#x})"));
        None
    }
}

/// mac (from larp 09574128): the count of levels a growth's reads start
/// above: the title's `cur`, or fewer where the layer's texture holds whole
/// only the entries from `held_from` on (`layer::set_levels`; a class has
/// `entries` of them). The reads are then the title's own of a growth from
/// that count, which bring the levels between again.
fn growth_from(held_from: Option<u32>, entries: u32, cur: u32) -> u32 {
    held_from.map_or(cur, |end| entries.saturating_sub(end).min(cur))
}

/// In place of `tex_mip_residency_update_q(job) -> issued seq`
/// with `tex_mip_drop_levels_q`, `tex_mip_commit_levels_q` and
/// `tex_mip_create_texture_fresh_range_q`, which only it calls: the job's
/// drops, then its loads, then the count and the job moved to the reading
/// list, stamped with the reader's issued sequence.
extern "system" fn residency_update(job: u64) -> u64 {
    let t = at();
    let job = job as usize;
    let mut counter: i32 = 0;
    let (mut entries_seen, mut drops_seen) = (0u32, 0u32);
    // SAFETY: the title's job, its ring and entries, its lists; under the
    // title's lock.
    unsafe {
        let (read_at, write_at) = (get::<u32>(job + 0x68), get::<u32>(job + 0x6C));
        if write_at != read_at {
            let ring = get::<usize>(job + 0x60);
            let (capacity, entries) = (get::<u32>(ring + 0x10), get::<usize>(ring));
            let mut i = read_at;
            loop {
                let entry = Entry(entries + 16 * i as usize);
                let levels = entry.levels();
                // Drops (cur > w) to none, or of an in-place set.
                if (levels & 7) as u8 > (levels >> 61) as u8 {
                    let texinfo = entry.texinfo();
                    if levels < 1 << 61 || u64::from(t.class(texinfo).n()) < levels >> 61 {
                        drop_levels(t, texinfo, entry, &mut counter);
                    }
                }
                i += 1;
                if i == capacity {
                    i = 0;
                }
                if write_at == i {
                    break;
                }
            }
        }
        let out = get::<i32>(job + 0x7C);
        if out < 0 {
            // (With `VICTORY_MIP_POOL_OWED=1` right past 2 GB of pages too.)
            t.pool_release(if owes() { u64::from(out.unsigned_abs()) << 16 } else { out.wrapping_mul(-65536) as i64 as u64 });
        }
        let mut i = get::<u32>(job + 0x68);
        let write_at = get::<u32>(job + 0x6C);
        if write_at != i {
            let ring = get::<usize>(job + 0x60);
            let (capacity, entries) = (get::<u32>(ring + 0x10), get::<usize>(ring));
            loop {
                let entry = Entry(entries + 16 * i as usize);
                let texinfo = entry.texinfo();
                let class = t.class(texinfo);
                let (cur, w, n) = (entry.cur(), entry.wanted(), class.n());
                entries_seen += 1;
                if cur >= w {
                    drops_seen += 1;
                    times::superseded(texinfo);
                    // A drop to a coarser whole set (or the
                    // same): one read of the set into a new whole range.
                    if w >= 1 && n >= w {
                        let first = class.first(w);
                        let bytes = u32::from(class.pages(first)) << 12;
                        let size = t.round_size(bytes);
                        let handle = hand_out_whole(t, texinfo, class, first, size, t.name_hash(texinfo), &mut counter);
                        entry.set_memory(handle);
                        // (none for a set the layer has on
                        // the card)
                        t.read_for(handle, layer::wants_reads(handle), texinfo, first, 0, 0, bytes);
                        layer::issued(handle);
                        t.slot(texinfo).set_requested(entry.wanted());
                    }
                } else {
                    times::asked(texinfo, (cur, w));
                    if cur == 0 {
                        let texture = if n >= w {
                            // The first residency, whole.
                            let size = t.round_size(u32::from(class.pages(class.first(w))) << 12);
                            fresh_range(t, texinfo, class.first(w), size, class.size(), &mut counter)
                        } else {
                            // The first residency, in place. The
                            // title placed the texture at its range plus
                            // class+48; nothing is added to a handle.
                            let hash = t.name_hash(texinfo);
                            let handle = hand_out(t, Kind::InPlace, texinfo, class, class.first(w), class.size(), hash);
                            let view = u64::from(class.size().wrapping_sub(u32::from(class.base())));
                            t.create_texture(hash, class, handle, view)
                        };
                        if texture == 0 {
                            unreached(0x1_4012_3060, "tex_create gave no texture for a mip slot");
                        }
                        entry.set_memory(texture);
                    } else if n >= w {
                        // Whole -> whole.
                        let size = t.round_size(u32::from(class.pages(class.first(w))) << 12);
                        let handle = hand_out_whole(t, texinfo, class, class.first(w), size, t.name_hash(texinfo), &mut counter);
                        entry.set_memory(handle);
                    } else if n >= cur {
                        // Whole -> in place.
                        let hash = t.name_hash(texinfo);
                        let handle = hand_out(t, Kind::InPlace, texinfo, class, class.first(w), class.size(), hash);
                        entry.set_memory(handle);
                    }
                    // (in place -> in place: the memory as it is).
                    commit_levels(t, entry.texinfo(), entry);
                }
                i += 1;
                if i == capacity {
                    i = 0;
                }
                if write_at == i {
                    break;
                }
            }
        }
        let pages_in = get::<i32>(job + 0x78);
        t.pool_after_job(pages_in, counter);
        put::<u64>(job + 0x58, u64::MAX);
        let pending = t.g(t.m.globals.jobs_pending);
        put::<usize>(pending, get::<usize>(get::<usize>(pending)));
        put::<usize>(job, 0);
        let reading = t.g(t.m.globals.jobs_reading);
        let tail = t.g(t.m.globals.jobs_reading_tail);
        let last = if get::<usize>(reading) != 0 { get::<usize>(tail) } else { reading };
        put::<usize>(last, job);
        put::<usize>(tail, job);
        let seq = t.call0(t.m.calls.issued_seq);
        put::<u64>(job + 0x58, seq);
        times::job(entries_seen, drops_seen);
        seq
    }
}

/// `tex_mip_create_texture_fresh_range_q(texinfo, size, view size,
/// &counter)`: a whole handle of `size` bytes holding the levels
/// from entry `first` (the residency update's wanted count; the title's
/// function had no use for it), and the texture placed at it with a view of
/// `view` bytes (`size` when 0). The title's allocation could fail and give
/// no texture; a handle is never 0.
fn fresh_range(t: &At, texinfo: usize, first: u32, size: u32, view: u32, counter: &mut i32) -> u64 {
    let class = t.class(texinfo);
    let hash = t.name_hash(texinfo);
    let handle = hand_out_whole(t, texinfo, class, first, size, hash, counter);
    let view = if view != 0 { view } else { size };
    t.create_texture(hash, class, handle, u64::from(view))
}

/// The slot takes the job's new texture (the residency update's, at
/// `memory`): its storage moves into the slot's texture if it has one,
/// else it becomes the slot's texture.
fn slot_takes(t: &At, slot: Slot, memory: u64) {
    if slot.texture() != 0 {
        t.take_storage(slot.texture(), memory);
    } else {
        slot.set_texture(memory);
        slot.set_resident(0);
    }
}

/// `tex_mip_commit_levels_q(texinfo, entry)`: the reads of the
/// job's new levels. A whole set: one read of it into the whole handle. In
/// place: per new level entry (one read of them all for a single slice).
/// The title's mapping of the new levels' pages (pager op 2, per slice) is
/// the handle's level set: set at its hand-out, or here for a growth of the
/// slot texture's handle. Every read asked, the change is issued. A change
/// the layer answered from a texture on the card (`layer::wants_reads`)
/// makes none of the reads; the rest is as the title's (the job's stamp,
/// lists and the pool's count are the residency update's, unchanged).
fn commit_levels(t: &At, texinfo: usize, entry: Entry) {
    let slot = t.slot(texinfo);
    let (cur, w) = (entry.cur(), entry.wanted());
    if cur == 0 && w == 0 {
        slot.set_texture(entry.memory());
        slot.set_resident(0);
        return;
    }
    let class = t.class(texinfo);
    let n = class.n();
    if n >= w {
        // The whole set into the whole handle.
        let memory = entry.memory();
        let handle = if memory == 0 {
            self::memory(slot.texture())
        } else if cur != 0 {
            memory
        } else {
            // The first residency: the handle is the new texture's memory.
            let handle = self::memory(memory);
            slot_takes(t, slot, memory);
            handle
        };
        let first = class.first(entry.wanted());
        let bytes = u32::from(class.pages(first)) << 12;
        t.read_for(handle, layer::wants_reads(handle), texinfo, first, 0, 0, bytes);
        layer::issued(handle);
        return;
    }
    let (handle, held) = if cur == 0 {
        // The first residency, in place.
        slot_takes(t, slot, entry.memory());
        (self::memory(slot.texture()), 0)
    } else if n < cur {
        // In place -> in place, the slot texture's handle grows.
        let handle = self::memory(slot.texture());
        let held_from = set_levels(handle, class.first(w));
        (handle, growth_from(held_from, class.entries(), cur))
    } else {
        // Whole -> in place, every level into the new handle.
        (entry.memory(), 0)
    };
    // The layer may have the new level set on the card: then no read.
    let wants = layer::wants_reads(handle);
    let next = class.first(held + 1);
    let start = if held == 0 { 0 } else { class.offset(next) };
    let slices = class.slices();
    if slices != 0 {
        let to = u32::from(class.offset(next)) << 12;
        let last = class.first(w);
        let bytes = u32::from(class.pages(last).wrapping_add(class.offset(last)).wrapping_sub(start)) << 12;
        if slices == 1 {
            // The new levels in one read.
            t.read_for(handle, wants, texinfo, next, 0, to, bytes);
            layer::issued(handle);
            return;
        }
    }
    if (held as u8) < (w as u8) {
        let mut k = held;
        loop {
            k += 1;
            let at = class.first(k);
            // SAFETY: the title's texinfo; `tex_mip_class_level_bytes(its
            // first dword, level entry)`.
            let level = unsafe { t.call2(t.m.calls.level_bytes, u64::from(get::<u32>(texinfo)), u64::from(at)) } as u32;
            if slices != 0 {
                let part = level & 0xFFF_0000;
                let mut from = 0u32;
                for slice in 0..u32::from(slices) {
                    let to = u32::from(class.offset(at)).wrapping_add(slice.wrapping_mul(u32::from(class.stride()))) << 12;
                    t.read_for(handle, wants, texinfo, at, from, to, part);
                    from = from.wrapping_add(part);
                }
            }
            if k == w {
                break;
            }
        }
    }
    layer::issued(handle);
}

/// `tex_mip_drop_levels_q(texinfo, entry, &counter)`: a drop
/// to no level gives the slot texture's handle back and releases or empties
/// the texture; a drop in place shrinks the handle's level set (the title
/// unmapped the dropped levels' pages, pager op 5 per slice).
fn drop_levels(t: &At, texinfo: usize, entry: Entry, counter: &mut i32) {
    let slot = t.slot(texinfo);
    let (cur, w) = (entry.cur(), entry.wanted());
    if cur == 0 && w == 0 {
        if slot.dword8() == 0 && slot.texture() != 0 {
            t.release_ref(slot.texture());
            slot.set_texture(0);
            slot.set_resident(0);
        }
        return;
    }
    let class = t.class(texinfo);
    let n = class.n();
    let keep = if n >= cur {
        // A whole set dropped. The residency update calls the
        // drop only for w == 0 or n < w, so with n >= cur > w, w is 0.
        if w != 0 {
            unreached(0x1_443C_4F4E, "a whole set dropped to some levels");
        }
        let size = t.round_size(u32::from(class.pages(class.first(cur))) << 12);
        // `tex_mip_free_fresh_range_q`.
        let texture = slot.texture();
        if let Some(bytes) = release_whole(self::memory(texture), size) {
            *counter = counter.wrapping_sub(bytes as i32);
        }
        set_memory(texture, 0);
        entry.memory() != 0 || slot.dword8() != 0
    } else if w == 0 {
        // In place, to none.
        let (dword8, memory) = (slot.dword8(), entry.memory());
        free_texture_va(slot.texture());
        memory != 0 || dword8 != 0
    } else {
        // In place, to fewer.
        let handle = self::memory(slot.texture());
        // (A drop reads nothing, whatever the layer's texture lacks.)
        let _ = set_levels(handle, class.first(w));
        layer::issued(handle);
        if u32::from(slot.resident()) > w {
            slot.set_resident(w);
        }
        return;
    };
    if keep {
        t.take_storage(slot.texture(), 0);
        t.set_min_mip(slot.texture(), 0);
    } else {
        t.release_ref(slot.texture());
        slot.set_texture(0);
    }
    slot.set_resident(0);
}

/// `tex_mip_free_texture_va_q(texture)`: an in-place texture's
/// handle released and its memory field cleared (the title gave the range's
/// address space back), with no count.
fn free_texture_va(texture: u64) {
    let handle = memory(texture);
    if handle != 0 {
        release_in_place(handle);
        set_memory(texture, 0);
    }
}

/// In place of `tex_mip_release_levels_q(texinfo, entry)`: a
/// job whose memory changed gives the old memory back (entry +8) after its
/// swap-in; the slot's counters and view as the title's.
extern "system" fn release_levels(texinfo: u64, entry: u64) -> u64 {
    let t = at();
    let (texinfo, entry) = (texinfo as usize, Entry(entry as usize));
    let cur = entry.cur();
    if cur == 0 {
        return 0;
    }
    let w = entry.wanted();
    let slot = t.slot(texinfo);
    let class = t.class(texinfo);
    let n = class.n();
    if n >= cur {
        // The old whole range.
        slot.set_requested(w);
        slot.pending().fetch_sub(1, Ordering::SeqCst);
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(entry.wanted());
            let first = slot.shown(class);
            let changed = if class.late_view() {
                t.set_min_mip(slot.texture(), first)
            } else {
                t.slot_set_min_mip(texinfo, first);
                true
            };
            if w > cur && changed {
                times::shown(texinfo, (cur, w));
            }
        }
        let size = t.round_size(u32::from(class.pages(class.first(entry.cur()))) << 12);
        // `xmem_mip_free_gpu_only`; the count.
        if let Some(bytes) = release_whole(entry.memory(), size).or((!small(size)).then_some(size)) {
            if bytes != 0 {
                t.pool_release(u64::from(bytes));
            }
        }
    } else if n >= w {
        // The old in-place memory (in place -> whole).
        slot.set_requested(w);
        slot.pending().fetch_sub(1, Ordering::SeqCst);
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(entry.wanted());
            t.slot_set_min_mip(texinfo, slot.shown(class));
        }
        let at = class.first(entry.cur());
        let bytes = ((u32::from(class.offset(at)) + u32::from(class.pages(at))) << 12).wrapping_add(0xFFFF) & 0x3FFF_0000;
        // The unmap and the address space's free.
        release_in_place(entry.memory());
        t.pool_release(u64::from(bytes));
    }
    0
}

/// In place of `tex_mip_release_ready_q(class key, levels, old memory)`
/// Whether the old memory of a releasing job has no read
/// still to land (the title asked whether its pages were I/O-pinned).
extern "system" fn release_ready(key: u64, levels: u64, old: u64) -> u64 {
    let t = at();
    let cur = (levels & 7) as u32;
    if cur == 0 {
        return 1;
    }
    let class = Class(t.g(t.m.globals.classes) + 56 * (key as usize & 0xFFF));
    let n = class.n();
    if n < cur && u64::from(n) < levels >> 61 {
        return 1;
    }
    if !layer::is_handle(old) {
        warn(Warn::NotHandle, || format!("a releasing job's old memory is no handle ({old:#x})"));
        return 1;
    }
    u64::from(!layer::reads_pending(old))
}

/// In place of `tex_mip_drop_ready_q(texinfo, levels)`:
/// whether the slot texture's handle has no read still to land (the title
/// asked whether the dropped levels' pages were I/O-pinned).
extern "system" fn drop_ready(texinfo: u64, levels: u64) -> u64 {
    let t = at();
    let texinfo = texinfo as usize;
    let (cur, w) = ((levels & 7) as u32, (levels >> 61) as u32);
    if cur == 0 && w == 0 {
        return 1;
    }
    let class = t.class(texinfo);
    if class.n() < cur {
        if class.slices() == 0 {
            return 1;
        }
    } else if w != 0 {
        return 1;
    }
    let handle = memory(t.slot(texinfo).texture());
    if !layer::is_handle(handle) {
        warn(Warn::NotHandle, || format!("a dropping texture's memory is no handle ({handle:#x})"));
        return 1;
    }
    u64::from(!layer::reads_pending(handle))
}

/// In place of `tex_mip_swap_in_levels(texinfo, entry)`: the
/// slot texture takes the job's levels. A whole set or a switch to a whole
/// set: the texture's memory becomes the job's handle and the job keeps the
/// old one for its release (the title rounded an old in-place address down
/// to 64 KiB; a handle is kept as it is). The view as the title's.
extern "system" fn swap_in(texinfo: u64, entry: u64) -> u64 {
    let (texinfo, entry) = (texinfo as usize, Entry(entry as usize));
    swap_levels(at(), texinfo, entry);
    0
}

/// VICTORY_MIP_EARLY_VIEW=1 (off unless requested). If the entire
/// replacement is already in the ordered stream, the existing view
/// rewrite can name its finer levels at the swap. Slot accounting,
/// release fences and the final view update stay on the original path.
fn early_view() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_MIP_EARLY_VIEW").as_deref() == Ok("1"))
}

/// Only the last possible growth. A second growth before the release
/// would otherwise put the coarser view back for a frame. The job stores
/// a three-bit count even for a class with eight entries. Both slot counts
/// must describe the same complete old range, with one pending swap.
fn finer_base(entries: u32, cur: u32, wanted: u32, pending: u8, requested: u8, resident: u8) -> Option<u32> {
    if wanted == entries.min(7) && wanted > cur && cur != 0 && pending == 1
        && requested == resident && u32::from(resident) == cur
    {
        entries.checked_sub(wanted)
    } else {
        None
    }
}

/// The body of `tex_mip_swap_in_levels`.
fn swap_levels(t: &At, texinfo: usize, entry: Entry) {
    let slot = t.slot(texinfo);
    let texture = slot.texture();
    if texture == 0 {
        return;
    }
    let (cur, w) = (entry.cur(), entry.wanted());
    let class = t.class(texinfo);
    let n = class.n();
    if w > cur {
        // A memory change may need a second view update at release.
        times::came_in(texinfo, (cur, w), cur == 0 || (n < cur && n < w));
    }
    if cur != 0 && (n >= cur || n >= w) {
        let old = memory(texture);
        let pitch = if n >= cur {
            let bytes = if n >= w {
                u32::from(class.pages(class.first(w))) << 12
            } else {
                class.size().wrapping_sub(u32::from(class.base()))
            };
            bytes >> 10
        } else {
            4 * u32::from(class.pages(class.first(w)))
        };
        set_memory(texture, entry.memory());
        // SAFETY: the title's texture: the word +0xC and the dword +8.
        unsafe {
            let at = texture as usize;
            put::<u16>(at + 0xC, get::<u16>(at + 0xC) & 0xF000 | 0x400);
            put::<u32>(at + 8, pitch);
        }
        entry.set_memory(old);
        slot.pending().fetch_add(1, Ordering::SeqCst);
    } else {
        // The first residency, or in place -> in place.
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(entry.wanted());
        }
        entry.set_memory(0);
        slot.set_requested(entry.wanted());
    }
    if !class.late_view() || entry.memory() == 0 {
        let first = slot.shown(class);
        // Do not touch deliberately late views, first allocations, drops,
        // in-place updates or a job overtaken by another swap.
        let finer = if w > cur && cur != 0 && n >= cur && early_view() && layer::is_handle(entry.memory()) {
            finer_base(class.entries(), cur, w, slot.pending().load(Ordering::SeqCst), slot.requested(), slot.resident())
                .filter(|&next| layer::ready_for_finer_view(memory(texture), texinfo, next, first))
        } else {
            None
        };
        if t.set_min_mip(slot.texture(), finer.unwrap_or(first)) && finer.is_some() {
            times::early(texinfo, (cur, w));
        }
    }
}

/// In place of `tex_mip_slot_free_memory_q(texinfo, &slot.texture) ->
/// texture` with `tex_mip_free_fresh_range_q`: the slot
/// texture's handle released and the count given back (a small range at
/// its size), the slot returned to the free list.
extern "system" fn slot_free_memory(texinfo: u64, at_texture: u64) -> u64 {
    let t = at();
    let texinfo = texinfo as usize;
    // SAFETY: the title's slot field.
    let texture = unsafe { get::<u64>(at_texture as usize) };
    if memory(texture) != 0 {
        let class = t.class(texinfo);
        // SAFETY: the title's texinfo.
        let index = unsafe { get::<u16>(texinfo + 6) };
        let slot = t.slot(texinfo);
        let requested = u32::from(slot.requested());
        let in_place = if requested != 0 { class.n() < requested } else { class.n() == 0 };
        if in_place {
            free_texture_va(texture);
        } else {
            // SAFETY: the title's texinfo; `tex_mip_slot_requested_bytes_q(its
            // first dword, slot index)`.
            let bytes =
                unsafe { t.call2(t.m.calls.requested_bytes, u64::from(get::<u32>(texinfo)), u64::from(index)) } as u32;
            let size = t.round_size(bytes);
            // `tex_mip_free_fresh_range_q`, of the slot's texture.
            let owner = slot.texture();
            let given = release_whole(memory(owner), size).or((!small(size)).then_some(size));
            set_memory(owner, 0);
            if let Some(bytes) = given {
                if bytes != 0 {
                    t.pool_release(u64::from(bytes));
                }
            }
        }
    }
    // SAFETY: as above; `tex_mip_slot_push_free_q(texinfo)`.
    unsafe {
        put::<u64>(at_texture as usize, 0);
        t.call1(t.m.calls.push_free, texinfo as u64);
    }
    texture
}

/// A texture's address: its resource object's GPU address (vt+0x58), or
/// its memory field; a handle as it is. The title converted an address in
/// its CPU window to the GPU window; the two are published at one base.
fn texture_address(texture: usize) -> u64 {
    // SAFETY: the title's texture and, if it has one, its resource object.
    unsafe {
        let resource = get::<usize>(texture + 0x20);
        if resource != 0 {
            let address: extern "system" fn(usize) -> u64 = std::mem::transmute(get::<usize>(get::<usize>(resource) + 0x58));
            address(resource)
        } else {
            get(texture + 0x18)
        }
    }
}

/// In place of `tex_get_gpu_address(texture) -> address`. Its
/// callers left are not mip textures' (the copies, `tex_release`,
/// `tex_take_storage_or_release_deferred_q` with a resource object, the
/// aliased targets): a mip handle here is said. A loaded handle is asked
/// for by the title's promotion of a dictionary texture
/// (`tex_ensure_d3d_resource_at_address`, which makes a resource object at
/// it) and is given as it is.
extern "system" fn gpu_address(texture: u64) -> u64 {
    let address = texture_address(texture as usize);
    if layer::is_handle(address) && !layer::is_loaded(address) {
        warn(Warn::AddressOfHandle, || {
            format!("tex_get_gpu_address asked of texture {texture:#x}, whose memory is a handle ({address:#x})")
        });
    }
    address
}

/// The placed view of `texture` into `slot`: device method 0x230 through
/// `desc_create_placed_srv`, or, for a texture whose address
/// ([`texture_address`]: its resource object's, else its memory field) is
/// a handle, with a resource object or without one, the layer's view of
/// the handle, then the title's publication of the slot's record. No view
/// call carries a handle to the device.
fn placed_view(t: &At, texture: usize, resource: &Block<56>, view: &Block<64>, slot: u64) -> u64 {
    if layer::is_handle(texture_address(texture)) {
        // SAFETY: the two blocks live through the call; the slot is the
        // view's, then `desc_publish_record(slot, 0)`.
        unsafe {
            layer::view(resource.at() as *const [u32; 14], view.at() as *const [u32; 16], slot);
            t.call2(t.m.calls.publish_record, slot, 0)
        }
    } else {
        // SAFETY: `desc_create_placed_srv(resource desc, view desc, slot)`.
        unsafe { t.call3(t.m.calls.create_placed_srv, resource.at() as u64, view.at() as u64, slot) }
    }
}

/// The view description's 16 dwords of device method 0x230 for `srv`, at
/// the texture's address: the title's encoding, then the address (dwords
/// 10/11) and dword 15 (-4 for description flag 0x40 of byte +0x45, else 3).
fn view_words(t: &At, texture: usize, srv: &Block<40>) -> Block<64> {
    let mut view = Block::<64>::new();
    // SAFETY: the view description's encoder `(out, srv)`; the blocks live through the call.
    unsafe { t.call2(t.m.calls.view_desc, view.at_mut() as u64, srv.at() as u64) };
    view.u64(0x28, texture_address(texture));
    // SAFETY: the title's texture.
    let flags = unsafe { get::<u8>(texture + 0x45) };
    view.u32(0x3C, if flags & 0x40 != 0 { 0xFFFF_FFFC } else { 3 });
    view
}

/// In place of `desc_write_texture_srv(view, texture, params) -> bool`
/// The title's choice of view kind, format and range; the
/// placed view at a handle is the layer's.
extern "system" fn write_view(view: u64, texture: u64, params: u64) -> u64 {
    let t = at();
    let (view, tex, p) = (view as usize, texture as usize, params as usize);
    let mut slot = 0u64;
    // SAFETY: `desc_view_pool_alloc_thunk(&slot)`; the title's view.
    unsafe {
        t.call1(t.m.calls.view_alloc, &mut slot as *mut u64 as u64);
        put::<u64>(view + 0x18, slot);
    }
    // SAFETY (these four): the title's texture and view parameters, alive
    // for the call.
    let pb = |o: usize| unsafe { get::<u8>(p + o) };
    let tb = |o: usize| unsafe { get::<u8>(tex + o) };
    let p32 = |o: usize| unsafe { get::<u32>(p + o) };
    let p64 = |o: usize| unsafe { get::<u64>(p + o) };
    let mut srv = Block::<40>::new();
    let texture_format = u32::from(tb(0x3F));
    let mut format = if pb(0x1A) != 0 { u32::from(pb(0x1A)) } else { texture_format };
    let mapping = p32(0);
    srv.u32(8, if mapping == 2 { 0x1688 } else { (mapping & 0xFFFF_EFFF) ^ 0x1924 });
    let c = u32::from(pb(0x18));
    // The format's plane by params+0x18.
    match texture_format {
        0x37 => {
            if c != 1 {
                return 0;
            }
            format = 0x38;
        }
        0x76 => {
            if c.wrapping_sub(1) as u8 > 1 {
                return 0;
            }
            format = 0x77 + u32::from(c == 2);
        }
        0x14 => {
            if c.wrapping_sub(1) as u8 > 1 {
                return 0;
            }
            format = 0x15 + u32::from(c == 2);
        }
        0x28 => {
            if c != 1 {
                return 0;
            }
            format = 0x29;
        }
        _ => {
            if c != 0 && !(c == 1 && texture_format == 0x38) {
                return 0;
            }
        }
    }
    srv.u32(0, format);
    let f14 = p32(0x14) as f32;
    // SAFETY: as above.
    let (array, dim, msaa, flags13) = unsafe { (get::<u16>(tex + 0x3C), tb(0x3E), tb(0x41), get::<i8>(tex + 0x45)) };
    // The view kind, by params+0x19 or by the texture.
    let kind = match pb(0x19) {
        0 => match dim {
            1 if msaa != 0 => if array > 1 || flags13 < 0 { 7 } else { 6 },
            1 => if array > 1 || flags13 < 0 { 5 } else { 4 },
            0 => if array > 1 || flags13 < 0 { 3 } else { 2 },
            2 => if array > 6 || flags13 < 0 { 10 } else { 9 },
            3 => 8,
            _ => return 0,
        },
        1 | 12 => return 0,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 => 5,
        7 => 7,
        8 => 9,
        9 => 10,
        10 | 11 => 8,
        _ => 0,
    };
    match kind {
        4 => {
            srv.u32(4, 4);
            srv.f32(0x1C, f14);
            srv.u64(0x10, p64(4));
            srv.u32(0x18, u32::from(format == 0x16 || format == 0x78));
        }
        2 | 9 | 8 => {
            srv.u32(4, kind);
            srv.u64(0x10, p64(4));
            srv.f32(0x18, f14);
        }
        5 => {
            srv.u32(4, 5);
            // SAFETY: the parameters' 16 bytes from +4.
            unsafe { srv.copy16(0x10, p + 4) };
            srv.f32(0x24, f14);
        }
        10 => {
            srv.u32(4, 10);
            srv.u64(0x10, p64(4));
            srv.u32(0x18, p32(0xC).wrapping_mul(6));
            srv.u32(0x1C, p32(0x10));
            srv.f32(0x20, f14);
        }
        3 => {
            srv.u32(4, 3);
            // SAFETY: the parameters' 16 bytes from +4.
            unsafe { srv.copy16(0x10, p + 4) };
            srv.f32(0x20, f14);
        }
        6 => {
            srv.u32(4, 6);
            srv.u32(0x10, 0);
        }
        7 => {
            srv.u32(4, 7);
            srv.u64(0x10, p64(0xC));
        }
        _ => {}
    }
    // The alias format's view.
    let alias = if pb(0x1B) == 1 { u32::from(tb(0x4B)) } else { 0 };
    if alias != 0 {
        srv.u32(0, alias);
    } else if t.tracked(tex) {
        // `desc_create_srv(resource, srv, slot)`.
        // SAFETY: the texture's resource object; the block lives through it.
        unsafe { t.call3(t.m.calls.create_srv, get::<u64>(tex + 0x20), srv.at() as u64, slot) };
        return 1;
    }
    let words = view_words(t, tex, &srv);
    let mut resource = Block::<56>::new();
    if alias != 0 {
        // The resource object's own description (vt+0x50),
        // the alias format, the render-target and unordered-access flags
        // cleared.
        // SAFETY: the texture's resource object, which the title's path
        // takes as there.
        unsafe {
            let object = get::<usize>(tex + 0x20);
            if layer::is_handle(get::<u64>(tex + 0x18)) {
                warn(Warn::ViewOfHandle, || format!("an alias-format view of texture {tex:#x}, whose memory is a handle"));
            }
            let describe: extern "system" fn(usize, usize) -> u64 =
                std::mem::transmute(get::<usize>(get::<usize>(object) + 0x50));
            describe(object, resource.at_mut());
        }
        resource.u32(0x20, alias);
        resource.0[0x30] &= 0xFA;
    } else {
        // SAFETY: the title's texture: its bind flags (+0xE).
        t.d3d_desc(&mut resource, tex + 0x38, unsafe { get::<u16>(tex + 0xE) });
    }
    placed_view(t, tex, &resource, &words, slot);
    1
}

/// In place of `desc_rewrite_texture_srv_mip_range(view, first level,
/// mode)`: the view of the texture's levels from `first` on
/// (15: its coarsest only). For a texture whose memory is a handle the cube
/// view keeps the full description and names its first level, as every
/// other kind, where the title shifted the description to start at the
/// level (a range laid out coarsest first, cut at its address).
extern "system" fn rewrite_view(view: u64, first: u64, mode: u64) -> u64 {
    if view == 0 && spares_views() {
        no_view(&format!("a texture's view, to be written from level {first} on"));
        // The title's word for no view made.
        return 0;
    }
    let t = at();
    let view = view as usize;
    // SAFETY: the title's view and its texture.
    let tex = unsafe { get::<usize>(view + 8) };
    let slot = unsafe { get::<u64>(view + 0x18) };
    let tb = |o: usize| unsafe { get::<u8>(tex + o) };
    let format = u32::from(tb(0x3F));
    let levels = u32::from(tb(0x42));
    let mut first = first as u32;
    if first == 15 {
        first = levels.wrapping_sub(1);
    }
    let mut srv = Block::<40>::new();
    srv.u32(0, format);
    let mode = mode as u32;
    srv.u32(8, if mode == 2 { 0x1688 } else { (mode & 0xFFFF_EFFF) ^ 0x1924 });
    // SAFETY: as above.
    let (array, dim, flags12, flags13) = unsafe { (get::<u16>(tex + 0x3C), tb(0x3E), tb(0x44), get::<i8>(tex + 0x45)) };
    let mut shifted = false;
    if (dim < 2 && array >= 2) || (dim == 2 && array >= 7) || flags13 < 0 {
        srv.u32(4, 5);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
        srv.u32(0x1C, if dim == 3 { 1 } else { u32::from(array) });
        srv.u32(0x20, u32::from(format == 0x16));
        srv.u32(0x24, 0);
    } else if dim == 2 {
        srv.u32(4, 9);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
        // SAFETY: as above.
        let handle = unsafe { get::<usize>(tex + 0x20) == 0 && layer::is_handle(get::<u64>(tex + 0x18)) };
        shifted = flags12 & 0x10 == 0 && !t.tracked(tex) && first != levels.wrapping_sub(1) && !handle;
    } else if dim == 3 && array >= 2 {
        srv.u32(4, 8);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
    } else {
        srv.u32(4, 4);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, u32::from(format == 0x16));
        srv.u32(0x1C, 0);
    }
    if !shifted && t.tracked(tex) {
        // SAFETY: the texture's resource object; the block lives through it.
        return unsafe { t.call3(t.m.calls.create_srv, get::<u64>(tex + 0x20), srv.at() as u64, slot) };
    }
    if shifted {
        // The view from level 0 of a description that starts
        // at `first`.
        srv.u32(0x10, 0);
    }
    let words = view_words(t, tex, &srv);
    let mut resource = Block::<56>::new();
    // SAFETY: the title's texture: its bind flags (+0xE).
    t.d3d_desc(&mut resource, tex + 0x38, unsafe { get::<u16>(tex + 0xE) });
    if shifted {
        let shift = first & 0x3F;
        resource.u64(0x10, resource.get64(0x10) >> shift);
        resource.u32(0x18, resource.get32(0x18) >> (first & 0x1F));
        resource.u16(0x1E, resource.get_u16(0x1E).wrapping_sub(first as u16));
    }
    placed_view(t, tex, &resource, &words, slot)
}

/// Calls of the reader that found no plain image of its texture yet.
static NO_IMAGE: AtomicU64 = AtomicU64::new(0);

/// The calling thread's block of the title's static thread-local data
/// (kept here so that the shared hook file stays as it is). The title's code reads it as slot 0 of the
/// thread's TLS array; the loader maps the title as a library with a TLS
/// index of its own and redirects those loads
/// (`victory_loader::title_tls_index`), so code of ours that does what a
/// title function does takes the block from that index.
fn title_tls_block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    let index = victory_loader::title_tls_index().unwrap_or(0) as usize;
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + index * 8) as *const usize).read() }
}

/// The calling thread's static TLS block exists: as the title tests it
/// (byte +8 of the block) before it uses a readback item, and makes it.
fn tls_ready(t: &At) {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    // SAFETY: the thread's TLS array and the title's slot in it; the title's
    // `TlsIndex`.
    unsafe {
        let block = get::<usize>(array + 8 * get::<u32>(t.g(t.m.globals.tls_index)) as usize);
        if get::<u8>(block + 8) == 0 {
            t.call0(t.m.calls.tls_init);
        }
    }
}

/// In place of `tex_hashed_texture_readback_once_q`: the one
/// mip texture the title's CPU reads, read once into the title's table of
/// 16-byte texels. The title copied the texture's memory to the readback
/// item's buffer on the card and read it three frames later; the layer
/// keeps a plain image of the texture's finest level when it detiles it,
/// and the item is pointed at that image in its plain-image mode (+0x4A),
/// which the title's own texel reader (`tex_readback_item_texel_address_q`)
/// reads in rows. While the layer has no image the reader returns and the
/// title calls it again (counted).
extern "system" fn readback_once() -> u64 {
    let t = at();
    let g = &t.m.globals;
    // SAFETY: the title's globals, dictionary, texture and readback item;
    // the table of texels is the title's (16 bytes each).
    unsafe {
        if get::<u8>(t.g(g.readback_done)) != 0 {
            return 0;
        }
        let dictionary = u64::from(get::<u32>(t.g(g.readback_dict)));
        if t.call1(t.m.calls.dict_ready, dictionary) as u8 == 0 {
            return 0;
        }
        let texture = t.call2(t.m.calls.texture_by_hash, dictionary, g.readback_hash);
        put::<u64>(t.g(g.readback_texture), texture);
        if texture == 0 {
            // (Not there before its first residency: the title asks again.)
            return 0;
        }
        let handle = memory(texture);
        if !layer::is_handle(handle) {
            warn(Warn::Reader, || format!("the CPU reader's texture's memory is no handle ({handle:#x})"));
            return 0;
        }
        if !CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).contains(&handle) {
            warn(Warn::Reader, || format!("the CPU reader's texture's handle {handle:#x} was not handed out for it"));
        }
        let Some(image) = layer::cpu_image(handle) else {
            match NO_IMAGE.fetch_add(1, Ordering::Relaxed) {
                0 => tracing::info!("mips: the CPU reader's texture has no plain image yet; it is asked again at the next call"),
                599 => tracing::warn!("mips: the CPU reader's texture still has no plain image after 600 calls; its table stays empty"),
                _ => {}
            }
            return 0;
        };
        let item = t.call1(t.m.calls.readback_item, texture) as usize;
        put::<u64>(t.g(g.readback_item), item as u64);
        if item == 0 {
            return 0;
        }
        tls_ready(t);
        let (width, height) = (u32::from(get::<u16>(item + 8)), u32::from(get::<u16>(item + 0xA)));
        let depth = if get::<u8>(item + 0xE) == 3 { u32::from(get::<u16>(item + 0xC)).max(1) } else { 1 };
        let format = get::<u8>(item + 0xF);
        let blocks =
            format.wrapping_sub(70) < 15 || format.wrapping_sub(94) < 6 || format.wrapping_sub(121) < 4;
        // The image as the item's plain-image mode reads it: rows (of 4x4
        // blocks for a block-compressed format) at a pitch, slices at a pitch.
        let layout: Option<(u32, u32, u64, u64)> = if blocks {
            let block = (2 * t.call1(t.m.calls.bits_per_element, u64::from(format)) as u32) & 0x1FFF_FFFE;
            let (wide, high) = (((width + 3) & !3) >> 2, ((height + 3) & !3) >> 2);
            let row = block.wrapping_mul(wide);
            Some((row, high, u64::from(row), u64::from(row) * u64::from(high)))
        } else {
            let object = get::<usize>(item + 0x38);
            if object != 0 && get::<usize>(get::<usize>(object) + 24) == t.f(t.m.calls.linear_offset) {
                let row = get::<u32>(object + 48).wrapping_mul(width);
                Some((row, height, u64::from(get::<u32>(object + 32)), u64::from(get::<u32>(object + 36))))
            } else {
                None
            }
        };
        let fits = image.width == width && image.height == height && image.depth == depth;
        let Some((row, rows, pitch, slice)) = layout.filter(|_| fits) else {
            warn(Warn::ReaderImage, || {
                format!(
                    "the CPU reader's image ({}x{}x{}) does not fit its item ({width}x{height}x{depth}, format {format}), \
                     or the item's layout is not the title's plain one: its table is left empty",
                    image.width, image.height, image.depth
                )
            });
            finish_readback(t, item);
            return 0;
        };
        if image.row_bytes != row || image.rows != rows || pitch < u64::from(row) {
            warn(Warn::ReaderImage, || {
                format!(
                    "the CPU reader's image has rows of {} bytes, {} a slice; its item reads {row}, {rows} at a pitch of {pitch}",
                    image.row_bytes, image.rows
                )
            });
        }
        let copy = u64::from(image.row_bytes.min(row));
        let length = slice * u64::from(depth - 1) + pitch * u64::from(rows.max(1) - 1) + u64::from(row);
        let mut plain = vec![0u8; length as usize];
        for z in 0..u64::from(depth) {
            for y in 0..u64::from(rows.min(image.rows)) {
                let from = ((z * u64::from(image.rows) + y) * u64::from(image.row_bytes)) as usize;
                let to = (slice * z + pitch * y) as usize;
                if let Some(bytes) = image.bytes.get(from..from + copy as usize) {
                    plain[to..to + copy as usize].copy_from_slice(bytes);
                }
            }
        }
        put::<u64>(item + 0x18, plain.as_ptr() as u64);
        put::<u8>(item + 0x4A, 1);
        // Byte +0x121A4 of the context at +0x12A8 of the
        // thread's block of the title's := 1, as the title writes it
        // before its reads.
        put::<u8>(get::<usize>(title_tls_block() + 0x12A8) + 0x121A4, 1);
        // Every texel through the item's reader (vt+0).
        let texel: extern "system" fn(usize, usize, u64, u64, u64, u64, u64, u64, u64) -> u64 =
            std::mem::transmute(get::<usize>(get::<usize>(item)));
        let table = t.g(g.readback_table);
        let mut out = Block::<16>::new();
        let mut row_start = 0i32;
        for x in 0..width {
            for y in 0..height {
                texel(item, out.at_mut(), u64::from(x), u64::from(y), 0, 0, 0, 2, 0);
                let index = row_start.wrapping_add(y as i32) as i64;
                put::<[u8; 16]>((table as i64 + 16 * index) as usize, out.0);
            }
            row_start = row_start.wrapping_add(height as i32);
        }
        drop(plain);
        finish_readback(t, item);
        tracing::info!(
            "mips: the CPU reader's texture read ({width}x{height}) after {} calls with no image",
            NO_IMAGE.load(Ordering::Relaxed)
        );
    }
    0
}

/// The reader's item freed (its copy destination +0x50, then the item) and
/// the done flag set.
fn finish_readback(t: &At, item: usize) {
    let g = &t.m.globals;
    tls_ready(t);
    // SAFETY: the title's item and globals.
    unsafe {
        t.call1(t.m.calls.item_free_dest, item as u64);
        t.call1(t.m.calls.item_free, item as u64);
        put::<u64>(t.g(g.readback_item), 0);
        put::<u8>(t.g(g.readback_done), 1);
    }
}

/// The switch: `VICTORY_MIPS_ON_CARD` (unset or 0: nothing is placed, the
/// title's mip streaming runs as it is). [`layer::on`] reads it.
pub const SWITCH: &str = "VICTORY_MIPS_ON_CARD";

/// Places the ten replacements in the title image mapped at `base`, all or
/// none: every entry is compared before the first is written. An image whose
/// entries are not the code the table names is said and left as it is.
///
/// # Safety
/// `base` is the mapped image `m` describes where its entries match, and no
/// code of it runs yet.
pub unsafe fn install(base: usize, m: &'static victory_game::mips::Mips) -> Result<usize, String> {
    let replacements: Vec<(&str, &Function, usize)> = vec![
        ("tex_mip_residency_update_q", &m.residency_update, residency_update as *const () as usize),
        ("tex_mip_release_levels_q", &m.release_levels, release_levels as *const () as usize),
        ("tex_mip_release_ready_q", &m.release_ready, release_ready as *const () as usize),
        ("tex_mip_drop_ready_q", &m.drop_ready, drop_ready as *const () as usize),
        ("tex_mip_swap_in_levels", &m.swap_in, swap_in as *const () as usize),
        ("tex_mip_slot_free_memory_q", &m.slot_free_memory, slot_free_memory as *const () as usize),
        ("tex_get_gpu_address", &m.gpu_address, gpu_address as *const () as usize),
        ("desc_write_texture_srv", &m.write_view, write_view as *const () as usize),
        ("desc_rewrite_texture_srv_mip_range", &m.rewrite_view, rewrite_view as *const () as usize),
        ("tex_hashed_texture_readback_once_q", &m.readback_once, readback_once as *const () as usize),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!("{name} at title+{:#x} is not the code the table names", f.rva));
    }
    if AT.set(At { m, base }).is_err() {
        return Err("placed already".into());
    }
    times::start();
    let placed = replacements.len();
    for (name, f, hook) in replacements {
        // SAFETY: compared above, and no title code runs yet (this
        // function's contract); the hook has the function's signature.
        match unsafe { victory_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (mips)", f.rva),
            // With some replaced and not all, a handle would reach title
            // code that takes it for an address.
            Err(e) => panic!(
                "{name} at title+{:#x} not replaced after its entry was compared: {e}; mip streaming would be half replaced",
                f.rva
            ),
        }
    }
    Ok(placed)
}

/// What the run says of the switch, asked for and placed or not. Not placed,
/// textures from title memory leave out two levels or more whatever
/// `VICTORY_METAL_TEX_MIP_DROP` says (`layer::not_applied`): call before the
/// title runs.
pub fn said(done: Result<usize, String>) -> Vec<String> {
    match done {
        Ok(n) => {
            let mut lines = vec![format!(
                "mips on card   on: {n} functions of the title's mip streaming replaced, streamed levels live on the GPU only"
            )];
            if owes() {
                lines.push("mips on card   VICTORY_MIP_POOL_OWED=1: the stream pool's count is not asked below zero".into());
            }
            if spares_views() {
                lines.push("mips on card   VICTORY_MIP_NO_VIEW=1: a texture without a view is left alone where its view is to change".into());
            }
            if layer::gap::on() {
                lines.push("mips on card   VICTORY_MIP_GAP_REPAIR=1: levels a texture's reads did not bring are read again by its next growth".into());
            }
            lines
        }
        Err(why) => {
            let mut lines = vec![format!("mips on card   not applied: {why}")];
            let (asked, now) = layer::not_applied();
            if now != asked {
                lines.push(format!(
                    "mips on card   WARNING: VICTORY_METAL_TEX_MIP_DROP={asked} RAISED TO {now}: without {SWITCH} every level \
                     of every texture does not fit in memory; large textures are less sharp in this run"
                ));
            }
            lines
        }
    }
}

/// The log-only times of finer levels.
mod times;

#[cfg(test)]
mod tests;
