//! The ten replacements over a title made here: an image of our own with ten
//! entries to replace, its globals, a class, slots, jobs and their ring, and
//! functions of ours where the replacements call the title's. Each function
//! is called through its replaced entry, as title code calls it. The layer
//! under them is the real one; the storage reads are landed by the tests.

use std::ffi::c_void;
use std::sync::MutexGuard;

use super::*;
use victory_game::mips::Mips;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(at: *const c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
}

const CLASSES: usize = 0x2000;
const PENDING: usize = 0x3000;
const READING: usize = 0x3010;
const READING_TAIL: usize = 0x3018;
const TRACKED: usize = 0x3020;
const SLOTS: usize = 0x3028;
const FILES: usize = 0x3040;
const READ_DONE: usize = 0x3080;
const READ_DICT: usize = 0x3084;
const READ_TEXTURE: usize = 0x3088;
const FILE: usize = 0x3100;
const SLOT_ARRAY: usize = 0x3200;
const TEXINFOS: usize = 0x3400;
const IMAGE: usize = 0x1_0000;

/// What the title's functions were asked, in order.
#[derive(Clone, Debug, PartialEq)]
enum Asked {
    Pool(i64),
    Read { entry: u32, extra: u32, at: usize, size: u32 },
    Create { address: u64, view: u64 },
    TakeStorage { texture: u64, from: u64 },
    ReleaseRef(u64),
    MinMip { texture: u64, first: u32 },
    SlotMinMip { slot: u32, first: u32 },
    PushFree,
    Publish,
    PlacedSrv { resource: [u32; 14], view: [u32; 16] },
    Srv([u32; 10]),
}

static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());

fn ask(a: Asked) {
    ASKED.lock().unwrap().push(a);
}

fn asked() -> Vec<Asked> {
    std::mem::take(&mut ASKED.lock().unwrap())
}

extern "system" fn pool_release(bytes: u64) {
    ask(Asked::Pool(bytes as i64));
}
/// 64 KiB pages, but 4 KiB ones under 64 KiB (the title's bucket sizes).
extern "system" fn round_size(bytes: u64) -> u64 {
    if bytes < 0x1_0000 { bytes.next_multiple_of(0x1000) } else { bytes.next_multiple_of(0x1_0000) }
}
extern "system" fn file_offset(_texinfo: u64, entry: u64) -> u64 {
    (entry + 1) << 32
}
extern "system" fn file_object(index: u64) -> u64 {
    assert_eq!(index, 0);
    0xF11E
}
extern "system" fn read(file: u64, offset: u64, at: u64, at_offset: u64, size: u64) {
    assert_eq!((file, at_offset), (0xF11E, 0));
    ask(Asked::Read { entry: (offset >> 32) as u32 - 1, extra: offset as u32, at: at as usize, size: size as u32 });
}
extern "system" fn issued_seq() -> u64 {
    77
}
#[allow(clippy::too_many_arguments)]
extern "system" fn create_texture(
    _owner: u64, desc: u64, cpu: u64, mapping: u64, placement: u64, bind: u64, gpu: u64, _clear: u64, packed: u64, existing: u64,
) -> u64 {
    assert_eq!((cpu, mapping, bind, gpu, packed, existing), (1, 2, 8, 0, 0, 0));
    // SAFETY: the caller's placement and description; a block of ours.
    unsafe {
        let (address, view) = (get::<u64>(placement as usize + 0x10), get::<u64>(placement as usize + 0x18));
        ask(Asked::Create { address, view });
        let t = texture(desc as usize);
        put(t as usize + 0x18, address);
        t
    }
}
extern "system" fn name_hash(texinfo: u64) -> u64 {
    texinfo
}
extern "system" fn take_storage(texture: u64, from: u64) {
    ask(Asked::TakeStorage { texture, from });
    if from != 0 {
        set_memory(texture, memory(from));
    }
}
extern "system" fn release_ref(texture: u64) {
    ask(Asked::ReleaseRef(texture));
}
extern "system" fn set_min_mip(texture: u64, mode: u64, first: u64) {
    assert_eq!(mode, 2);
    ask(Asked::MinMip { texture, first: first as u32 });
}
extern "system" fn slot_set_min_mip(slot: u64, first: u64) {
    ask(Asked::SlotMinMip { slot: slot as u32, first: first as u32 });
}
/// A level's bytes in one slice of class 3.
extern "system" fn level_bytes(key: u64, entry: u64) -> u64 {
    assert_eq!(key, 3);
    [0x10_0000, 0x4_0000, 0x1_0000, 0x1_0000][entry as usize]
}
extern "system" fn requested_bytes(_key: u64, _slot: u64) -> u64 {
    0x2_0000
}
extern "system" fn push_free(_texinfo: u64) {
    ask(Asked::PushFree);
}
/// The class's 16 bytes as the console's description.
extern "system" fn d3d_desc(out: u64, desc: u64, _bind: u64, swizzle: u64) {
    assert_eq!(swizzle, 1);
    // SAFETY: the caller's blocks.
    unsafe {
        let d = desc as usize;
        let (w, h, slices) = (get::<u16>(d), get::<u16>(d + 2), get::<u16>(d + 4));
        let (format, mips) = (get::<u8>(d + 7), get::<u8>(d + 0xA));
        let words: [u32; 14] =
            [3, 0, 0, 0, w.into(), 0, h.into(), u32::from(slices) | u32::from(mips) << 16, format.into(), 1, 0, 0x109, 0, 0];
        put(out as usize, words);
    }
}
extern "system" fn view_alloc(slot: u64) {
    // SAFETY: the caller's variable.
    unsafe { put::<u64>(slot as usize, 0) };
}
/// The view description itself, where the title's is encoded.
extern "system" fn view_desc(out: u64, srv: u64) {
    // SAFETY: the caller's blocks.
    unsafe { put(out as usize, get::<[u32; 10]>(srv as usize)) };
}
extern "system" fn create_srv(_resource: u64, srv: u64, _slot: u64) {
    // SAFETY: the caller's block.
    ask(Asked::Srv(unsafe { get(srv as usize) }));
}
extern "system" fn create_placed_srv(resource: u64, view: u64, _slot: u64) {
    // SAFETY: the caller's blocks.
    ask(unsafe { Asked::PlacedSrv { resource: get(resource as usize), view: get(view as usize) } });
}
extern "system" fn publish_record(_slot: u64, _samplers: u64) {
    ask(Asked::Publish);
}
extern "system" fn no_dictionary(_dictionary: u64) -> u64 {
    0
}
extern "system" fn never() {
    panic!("a title function no test reaches was called");
}

/// A title texture over the 16 bytes of description at `desc`, leaked.
fn texture(desc: usize) -> u64 {
    let at = Box::leak(Box::new([0u64; 16])).as_mut_ptr() as usize;
    // SAFETY: a block of ours and the caller's description.
    unsafe {
        put(at + 0x38, get::<[u8; 16]>(desc));
        put::<u16>(at + 0xE, 8);
    }
    at as u64
}

/// An image with the ten entries the table names, `broken` of them with its
/// last byte another, and its table.
fn title(broken: Option<usize>) -> (usize, &'static Mips) {
    // SAFETY: a fresh allocation.
    let base = unsafe { VirtualAlloc(std::ptr::null(), IMAGE, 0x3000, 0x40) } as usize;
    assert_ne!(base, 0);
    let mut m = *victory_game::mips::mips();
    let of = |f: usize| f.wrapping_sub(base);
    let mut k = 0;
    for f in entries(&mut m) {
        f.rva = 0x40 * k;
        // SAFETY: inside the image.
        unsafe { std::ptr::copy_nonoverlapping(f.entry.as_ptr(), (base + f.rva) as *mut u8, f.entry.len()) };
        if broken == Some(k) {
            // SAFETY: as above.
            unsafe { *((base + f.rva + f.entry.len() - 1) as *mut u8) ^= 1 };
        }
        k += 1;
    }
    let c = &mut m.calls;
    for f in [
        &mut c.texture_by_hash, &mut c.readback_item, &mut c.item_free_dest, &mut c.item_free,
        &mut c.bits_per_element, &mut c.tls_init,
    ] {
        *f = of(never as *const () as usize);
    }
    c.pool_release = of(pool_release as *const () as usize);
    c.round_size = of(round_size as *const () as usize);
    c.file_offset = of(file_offset as *const () as usize);
    c.file_object = of(file_object as *const () as usize);
    c.read = of(read as *const () as usize);
    c.issued_seq = of(issued_seq as *const () as usize);
    c.create_texture = of(create_texture as *const () as usize);
    c.name_hash = of(name_hash as *const () as usize);
    c.take_storage = of(take_storage as *const () as usize);
    c.release_ref = of(release_ref as *const () as usize);
    c.set_min_mip = of(set_min_mip as *const () as usize);
    c.slot_set_min_mip = of(slot_set_min_mip as *const () as usize);
    c.level_bytes = of(level_bytes as *const () as usize);
    c.requested_bytes = of(requested_bytes as *const () as usize);
    c.push_free = of(push_free as *const () as usize);
    c.d3d_desc = of(d3d_desc as *const () as usize);
    c.view_alloc = of(view_alloc as *const () as usize);
    c.view_desc = of(view_desc as *const () as usize);
    c.create_srv = of(create_srv as *const () as usize);
    c.create_placed_srv = of(create_placed_srv as *const () as usize);
    c.publish_record = of(publish_record as *const () as usize);
    c.dict_ready = of(no_dictionary as *const () as usize);
    let g = &mut m.globals;
    (g.classes, g.slots, g.files, g.tracked) = (CLASSES, SLOTS, FILES, TRACKED);
    (g.jobs_pending, g.jobs_reading, g.jobs_reading_tail) = (PENDING, READING, READING_TAIL);
    (g.readback_done, g.readback_dict, g.readback_texture) = (READ_DONE, READ_DICT, READ_TEXTURE);
    // SAFETY: inside the image.
    unsafe {
        put::<usize>(base + SLOTS, base + SLOT_ARRAY);
        put::<usize>(base + FILES, base + FILE);
        put::<usize>(base + FILE, base + TEXINFOS);
        put::<u32>(base + FILE + 36, 0xF17E);
        // Class 1: 1024x1024 BC7, 4 level entries (its levels 0, 1, 2 and the
        // tail from 3 on) in 64 KiB blocks, the coarsest first; the last two
        // reload whole. Class 2: the same in pages of 4 KiB, whole only.
        for (class, unit, whole) in [(1u32, 16u16, 2u32), (2, 1, 4)] {
            let at = base + CLASSES + 56 * class as usize;
            put::<u32>(at, class);
            put::<u32>(at + 4, 4 | whole << 24);
            put(at + 8, [1024u16, 1024, 1]);
            // Kind 2D, BC7, then the levels (+0xA).
            put(at + 8 + 6, [1u8, 98, 0, 0, 11]);
            put(at + 24, [6 * unit, 2 * unit, 0, 0]);
            put(at + 32, [16 * unit, 4 * unit, 2 * unit, unit]);
            put(at + 40, [1u16, 22 * unit]);
            put::<u32>(at + 44, 22 * u32::from(unit) << 12);
        }
        // Class 3: the levels of class 1, each at its own place, two slices;
        // none reloads whole.
        let at = base + CLASSES + 56 * 3;
        put(at, get::<[u8; 56]>(base + CLASSES + 56));
        put::<u32>(at, 3);
        put::<u32>(at + 4, 4);
        put::<u16>(at + 8 + 4, 2);
        put(at + 24, [96u16, 32, 16, 0]);
        put(at + 32, [256u16, 64, 16, 16]);
        put(at + 40, [2u16, 352]);
        put::<u32>(at + 44, 2 * 352 << 12);
    }
    (base, Box::leak(Box::new(m)))
}

fn entries(m: &mut Mips) -> [&mut Function; 10] {
    [
        &mut m.residency_update, &mut m.release_levels, &mut m.release_ready, &mut m.drop_ready, &mut m.swap_in,
        &mut m.slot_free_memory, &mut m.gpu_address, &mut m.write_view, &mut m.rewrite_view, &mut m.readback_once,
    ]
}

thread_local! {
    /// `VICTORY_MIP_POOL_OWED` for this thread's calls, in place of the process's.
    pub(super) static OWES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// `VICTORY_MIP_NO_VIEW` likewise.
    pub(super) static SPARES_VIEWS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The one title the replacements are placed in, a test at a time.
struct Title {
    base: usize,
    m: &'static Mips,
    _one: MutexGuard<'static, ()>,
}

fn one() -> Title {
    static ONE: Mutex<()> = Mutex::new(());
    static TITLE: OnceLock<(usize, &'static Mips)> = OnceLock::new();
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let &(base, m) = TITLE.get_or_init(|| {
        let (base, m) = title(None);
        // SAFETY: an image of ours that its table describes; nothing runs in it.
        assert_eq!(unsafe { install(base, m) }, Ok(10));
        (base, m)
    });
    asked();
    // (The tests' counts are those without the switch, whatever the process has.)
    OWES.with(|o| o.set(Some(false)));
    SPARES_VIEWS.with(|o| o.set(Some(false)));
    Title { base, m, _one }
}

impl Title {
    /// Calls the title's function at `f`: its replacement, by its entry.
    fn call(&self, f: Function, a: u64, b: u64, c: u64) -> u64 {
        // SAFETY: a replaced entry; its hook takes no more than three arguments.
        let f: extern "system" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(self.base + f.rva) };
        f(a, b, c)
    }

    /// The texinfo and slot of index `index`, emptied.
    fn texinfo(&self, index: u16, class: u32) -> (usize, Slot) {
        let at = self.base + TEXINFOS + 8 * usize::from(index);
        let slot = self.base + SLOT_ARRAY + 16 * usize::from(index);
        // SAFETY: inside the image.
        unsafe {
            put::<u32>(at, class);
            put(at + 4, [0u8; 2]);
            put::<u16>(at + 6, index);
            put(slot, [0u64; 2]);
        }
        (at, Slot(slot))
    }

    /// A job of one entry, from `cur` levels to `wanted`.
    fn job(&self, texinfo: usize, cur: u32, wanted: u32) -> Job {
        let mut j = Job { job: Box::new([0; 32]), _ring: Box::new([0; 4]), entries: Box::new([0; 8]) };
        // (The ring wraps: the entry is its last.)
        j.entries[6] = texinfo as u64 | u64::from(cur) | u64::from(wanted) << 61;
        j._ring[0] = j.entries.as_ptr() as u64;
        j._ring[2] = 4;
        j.job[0x60 / 8] = j._ring.as_ptr() as u64;
        j.job[0x68 / 8] = 3;
        // SAFETY: the job is the head of the pending list, the reading list empty.
        unsafe {
            put::<u64>(self.base + PENDING, j.job.as_ptr() as u64);
            put::<u64>(self.base + READING, 0);
        }
        j
    }

    /// `job` through the residency update, and what it asked; its stamp and
    /// its place on the lists checked.
    fn update(&self, j: &Job) -> Vec<Asked> {
        assert_eq!(self.call(self.m.residency_update, j.job.as_ptr() as u64, 0, 0), 77);
        // SAFETY: the title's lists and the job.
        unsafe {
            assert_eq!(get::<u64>(j.job.as_ptr() as usize + 0x58), 77, "stamped");
            assert_eq!(get::<u64>(self.base + PENDING), 0, "off the pending list");
            assert_eq!(get::<u64>(self.base + READING), j.job.as_ptr() as u64, "on the reading list");
            assert_eq!(get::<u64>(self.base + READING_TAIL), j.job.as_ptr() as u64);
        }
        asked()
    }

    fn swap_in(&self, texinfo: usize, j: &Job) -> Vec<Asked> {
        self.call(self.m.swap_in, texinfo as u64, j.entry().0 as u64, 0);
        asked()
    }

    /// The title puts a drop to `wanted` levels on a job: one more change
    /// pending, and no more levels resident than wanted.
    fn ask_drop(&self, slot: Slot, wanted: u32) {
        slot.pending().fetch_add(1, Ordering::SeqCst);
        slot.set_resident(u32::from(slot.resident()).min(wanted));
    }

    fn release_levels(&self, texinfo: usize, j: &Job) -> Vec<Asked> {
        self.call(self.m.release_levels, texinfo as u64, j.entry().0 as u64, 0);
        asked()
    }

    fn release_ready(&self, j: &Job, class: u64) -> bool {
        self.call(self.m.release_ready, class, j.entry().levels(), j.entry().memory()) as u8 != 0
    }

    fn drop_ready(&self, texinfo: usize, j: &Job) -> bool {
        self.call(self.m.drop_ready, texinfo as u64, j.entry().levels(), 0) as u8 != 0
    }
}

struct Job {
    job: Box<[u64; 32]>,
    _ring: Box<[u64; 4]>,
    entries: Box<[u64; 8]>,
}

impl Job {
    fn entry(&self) -> Entry {
        Entry(self.entries.as_ptr() as usize + 48)
    }
}

/// The reads of `asked`: entry, bytes into it and size.
fn reads(asked: &[Asked]) -> Vec<(u32, u32, u32)> {
    let of = |a: &Asked| if let Asked::Read { entry, extra, size, .. } = *a { Some((entry, extra, size)) } else { None };
    asked.iter().filter_map(of).collect()
}

/// The storage's part of the reads of `asked`.
fn land(asked: &[Asked]) {
    for a in asked {
        if let Asked::Read { at, size, .. } = *a {
            let into = layer::destination(at, size as usize);
            assert!(matches!(into, layer::Destination::Buffer(_)), "a read's destination is the layer's");
            // SAFETY: the buffer, held by `into`.
            unsafe { std::ptr::write_bytes(at as *mut u8, 0x5A, size as usize) };
            layer::landed(into, true);
        }
    }
}

/// What the pool was given back, all calls together.
fn pool(asked: &[Asked]) -> i64 {
    asked.iter().map(|a| if let Asked::Pool(n) = a { *n } else { 0 }).sum()
}

/// The slot: levels requested, resident, loads pending.
fn counts(s: Slot) -> (u8, u8, u8) {
    (s.requested(), s.resident(), s.pending().load(Ordering::SeqCst))
}

/// A texture through every change of its level set: none to whole, whole to
/// whole, whole to in place, grown and dropped in place, in place to whole,
/// and to none. At each: the handle in its memory field, the reads asked,
/// the slot's counts, the views' first level and the pool's count. The calls
/// come as the title makes them: the residency update, the reads, the
/// swap-in, then the old memory's release where the job holds some.
#[test]
fn a_texture_goes_through_every_change_of_its_levels() {
    let t = one();
    let before = layer::outstanding().1;
    let (texinfo, slot) = t.texinfo(0, 1);

    // None to one level, whole.
    let j = t.job(texinfo, 0, 1);
    let a = t.update(&j);
    assert_eq!(reads(&a), [(3, 0, 0x1_0000)]);
    assert_eq!(pool(&a), 0, "no small range to count");
    let texture = slot.texture();
    let first = memory(texture);
    assert!(layer::is_handle(first));
    assert!(a.contains(&Asked::Create { address: first, view: 0x16_0000 }), "{a:?}");
    land(&a);
    assert_eq!(t.swap_in(texinfo, &j), [Asked::MinMip { texture, first: 3 }]);
    assert_eq!((counts(slot), j.entry().memory()), ((1, 1, 0), 0));

    // One to two, whole: a new range; the old one given back once swapped.
    let j = t.job(texinfo, 1, 2);
    let a = t.update(&j);
    assert_eq!(reads(&a), [(2, 0, 0x2_0000)]);
    let second = j.entry().memory();
    assert!(layer::is_handle(second) && second != first);
    assert_eq!(memory(texture), first, "shown as before until the swap");
    assert_eq!(counts(slot), (1, 1, 0));
    land(&a);
    assert_eq!(t.swap_in(texinfo, &j), [Asked::MinMip { texture, first: 3 }]);
    assert_eq!((memory(texture), j.entry().memory()), (second, first));
    assert_eq!(counts(slot), (1, 1, 1));
    assert!(t.release_ready(&j, 1));
    let a = t.release_levels(texinfo, &j);
    assert_eq!(a, [Asked::SlotMinMip { slot: 0, first: 2 }, Asked::Pool(0x1_0000)]);
    assert_eq!(counts(slot), (2, 2, 0));

    // Two to three: whole to in place, every level read into the new range.
    let j = t.job(texinfo, 2, 3);
    let a = t.update(&j);
    assert_eq!(reads(&a), [(3, 0, 0x6_0000)]);
    let placed = j.entry().memory();
    assert!(layer::reads_pending(placed));
    land(&a);
    assert!(!layer::reads_pending(placed));
    t.swap_in(texinfo, &j);
    assert_eq!(memory(texture), placed);
    let a = t.release_levels(texinfo, &j);
    assert_eq!(a, [Asked::SlotMinMip { slot: 0, first: 1 }, Asked::Pool(0x2_0000)]);
    assert_eq!(counts(slot), (3, 3, 0));

    // Three to four in place: the same range, the new level alone read.
    let j = t.job(texinfo, 3, 4);
    let a = t.update(&j);
    assert_eq!(reads(&a), [(0, 0, 0x10_0000)]);
    assert_eq!((memory(texture), j.entry().memory()), (placed, 0));
    assert!(!t.drop_ready(texinfo, &j), "a read is still to land");
    land(&a);
    assert!(t.drop_ready(texinfo, &j));
    assert_eq!(t.swap_in(texinfo, &j), [Asked::MinMip { texture, first: 0 }]);
    assert_eq!(counts(slot), (4, 4, 0));
    assert_eq!(t.release_levels(texinfo, &j), [], "nothing to give back");

    // Four to three in place: no read, the pool given the job's bytes.
    let mut j = t.job(texinfo, 4, 3);
    j.job[0x78 / 8] = (-16i32 as u32 as u64) << 32;
    t.ask_drop(slot, 3);
    assert!(t.drop_ready(texinfo, &j));
    let a = t.update(&j);
    assert_eq!((reads(&a), pool(&a)), (vec![], 0x10_0000));
    assert_eq!((memory(texture), counts(slot)), (placed, (4, 3, 1)));
    slot.pending().fetch_sub(1, Ordering::SeqCst);
    assert_eq!(t.swap_in(texinfo, &j), [Asked::MinMip { texture, first: 1 }]);
    assert_eq!((memory(texture), counts(slot), j.entry().memory()), (placed, (3, 3, 0), 0));

    // Three to two: in place to whole.
    let j = t.job(texinfo, 3, 2);
    let a = t.update(&j);
    land(&a);
    let whole = j.entry().memory();
    assert!(layer::is_handle(whole) && whole != placed);
    assert_eq!(slot.requested(), 2);
    t.swap_in(texinfo, &j);
    assert_eq!((memory(texture), j.entry().memory()), (whole, placed));
    let a = t.release_levels(texinfo, &j);
    assert_eq!(a, [Asked::SlotMinMip { slot: 0, first: 2 }, Asked::Pool(0x6_0000)]);
    assert_eq!(counts(slot), (2, 2, 0));
    assert_eq!(layer::outstanding().1, before + 1, "one range held");

    // To none: the range given back; the texture, which the drop pending
    // keeps, emptied; then the slot freed, its memory field empty already.
    let j = t.job(texinfo, 2, 0);
    t.ask_drop(slot, 0);
    assert!(t.drop_ready(texinfo, &j));
    let a = t.update(&j);
    assert!(a.contains(&Asked::TakeStorage { texture, from: 0 }), "{a:?}");
    assert!(a.contains(&Asked::MinMip { texture, first: 0 }), "{a:?}");
    assert_eq!((slot.texture(), memory(texture), counts(slot)), (texture, 0, (2, 0, 1)));
    assert_eq!((pool(&a), layer::outstanding().1), (0, before));
    slot.pending().fetch_sub(1, Ordering::SeqCst);
    assert_eq!(t.call(t.m.slot_free_memory, texinfo as u64, slot.0 as u64, 0), texture, "the title's to release");
    assert_eq!(asked(), [Asked::PushFree], "the pool untouched");
    assert_eq!((slot.texture(), layer::outstanding().1), (0, before));
}

/// None to three levels at once, in place; to none, with the slot still used
/// (its dword +8): the texture is kept, empty.
#[test]
fn a_texture_first_made_in_place_and_emptied() {
    let t = one();
    let before = layer::outstanding().1;
    let (texinfo, slot) = t.texinfo(1, 1);
    let j = t.job(texinfo, 0, 3);
    let a = t.update(&j);
    assert_eq!(reads(&a), [(3, 0, 0x6_0000)]);
    let texture = slot.texture();
    assert!(a.contains(&Asked::Create { address: memory(texture), view: 0x16_0000 }), "{a:?}");
    land(&a);
    t.swap_in(texinfo, &j);
    assert_eq!(counts(slot), (3, 3, 0));
    // SAFETY: the slot's dword.
    unsafe { put::<u32>(slot.0 + 8, 1) };
    let a = t.update(&t.job(texinfo, 3, 0));
    assert!(a.contains(&Asked::TakeStorage { texture, from: 0 }), "{a:?}");
    assert!(!a.iter().any(|a| matches!(a, Asked::ReleaseRef(_))), "{a:?}");
    assert_eq!((slot.texture(), memory(texture), slot.resident()), (texture, 0, 0));
    assert_eq!(layer::outstanding().1, before);
}

/// More than one slice: a read for every new level of every slice, each to
/// its place in the range; a growth reads the new level alone.
#[test]
fn slices_are_read_a_level_at_a_time() {
    let t = one();
    let before = layer::outstanding().1;
    let (texinfo, slot) = t.texinfo(6, 3);
    let j = t.job(texinfo, 0, 3);
    let a = t.update(&j);
    assert_eq!(
        reads(&a),
        [(3, 0, 0x1_0000), (3, 0x1_0000, 0x1_0000), (2, 0, 0x1_0000), (2, 0x1_0000, 0x1_0000), (1, 0, 0x4_0000), (1, 0x4_0000, 0x4_0000)]
    );
    land(&a);
    assert!(!layer::reads_pending(memory(slot.texture())));
    t.swap_in(texinfo, &j);
    let j = t.job(texinfo, 3, 4);
    let a = t.update(&j);
    assert_eq!(reads(&a), [(0, 0, 0x10_0000), (0, 0x10_0000, 0x10_0000)]);
    assert!(layer::reads_pending(memory(slot.texture())));
    land(&a);
    t.swap_in(texinfo, &j);
    assert_eq!(counts(slot), (4, 4, 0));
    t.update(&t.job(texinfo, 4, 0));
    assert_eq!((slot.texture(), layer::outstanding().1), (0, before));
}

/// Ranges under 64 KiB are counted at their own size: added to the pool's
/// count when handed out, taken from it when given back, by whichever
/// function does.
#[test]
fn small_ranges_are_counted_at_their_size() {
    let t = one();
    let before = layer::outstanding().1;
    let (texinfo, slot) = t.texinfo(2, 2);
    let j = t.job(texinfo, 0, 1);
    let a = t.update(&j);
    assert_eq!((reads(&a), pool(&a)), (vec![(3, 0, 0x1000)], -0x1000));
    land(&a);
    t.swap_in(texinfo, &j);
    let j = t.job(texinfo, 1, 3);
    let a = t.update(&j);
    assert_eq!((reads(&a), pool(&a)), (vec![(1, 0, 0x4000)], -0x4000));
    land(&a);
    t.swap_in(texinfo, &j);
    assert_eq!(pool(&t.release_levels(texinfo, &j)), 0x1000);
    // (With nothing pending on the slot, the texture itself is released.)
    let texture = slot.texture();
    let a = t.update(&t.job(texinfo, 3, 0));
    assert_eq!(pool(&a), 0x4000);
    assert!(a.contains(&Asked::ReleaseRef(texture)), "{a:?}");
    assert_eq!((slot.texture(), layer::outstanding().1), (0, before));
}

/// `VICTORY_MIP_POOL_OWED=1`: the title is never asked for a count below
/// zero; what a job's small ranges came to more than its pages is owed, and
/// the next ranges given back pay for it, so that the count ends the same.
#[test]
fn small_ranges_past_a_jobs_pages_are_owed_and_paid_by_the_next_given_back() {
    let t = one();
    OWES.with(|o| o.set(Some(true)));
    let owed = || POOL_OWED.load(Ordering::Relaxed);
    assert_eq!(owed(), 0);
    let before = layer::outstanding().1;
    let never_below = |a: &[Asked]| a.iter().all(|a| !matches!(a, Asked::Pool(n) if *n <= 0));
    let (texinfo, slot) = t.texinfo(4, 2);
    let j = t.job(texinfo, 0, 1);
    let a = t.update(&j);
    assert!(never_below(&a) && pool(&a) == 0, "{a:?}");
    assert_eq!(owed(), 0x1000);
    land(&a);
    t.swap_in(texinfo, &j);
    // Pages set aside pay first: one page less 0x4000, less the 0x1000 owed.
    let mut j = t.job(texinfo, 1, 3);
    j.job[0x78 / 8] = 1;
    let a = t.update(&j);
    assert_eq!((never_below(&a), pool(&a), owed()), (true, 0x1_0000 - 0x4000 - 0x1000, 0));
    land(&a);
    t.swap_in(texinfo, &j);
    assert_eq!(pool(&t.release_levels(texinfo, &j)), 0x1000);
    let a = t.update(&t.job(texinfo, 3, 0));
    assert_eq!((pool(&a), owed()), (0x4000, 0));
    assert_eq!((slot.texture(), layer::outstanding().1), (0, before));
}

/// `VICTORY_MIP_GAP_REPAIR=1`: a class of 6 entries, of which a count of `k`
/// levels starts at entry `6 - k` (`Class::first`); the title counts 3 as held.
#[test]
fn a_growth_reads_from_the_levels_the_layer_holds() {
    for (held_from, reads_from) in [
        (None, 3),    // nothing missing: the title's count
        (Some(5), 1), // entry 5 alone: entries 4 and 3 are read again
        (Some(4), 2), // entries 4 and 5
        (Some(6), 0), // no whole level: every entry, as for a first residency
        (Some(9), 0), // (the texture's last level, past the class's)
        (Some(2), 3), // never from more than the title counts
    ] {
        assert_eq!(growth_from(held_from, 6, 3), reads_from, "{held_from:?}");
    }
}

#[test]
fn a_job_whose_small_ranges_pass_its_pages_has_bytes_to_take() {
    assert_eq!(job_gives(3, 0x1_1000), 0x1_F000);
    assert_eq!(job_gives(1, 0x1_1000), -0x1000);
    assert_eq!(job_gives(0, -0x3000), 0x3000);
    // Past 2 GB of pages, where 32 bits wrap.
    assert_eq!(job_gives(0x8000, 0), 0x8000_0000);
}

/// The title's count as its release keeps it, with a stop below zero.
#[test]
fn bytes_owed_are_paid_and_the_count_ends_right() {
    let owed = AtomicU64::new(0);
    let title = |used: &mut u64, bytes: u64| *used = used.checked_sub(bytes).expect("the title's stop at +0x221C150");
    // One page set aside, 0x11000 bytes of small ranges handed out.
    let (mut used, mut held) = (0x1_0000u64, 0x1_1000i64);
    title(&mut used, settle(&owed, job_gives(1, 0x1_1000)));
    assert_eq!((used, owed.load(Ordering::Relaxed)), (0x1_0000, 0x1000));
    // Less than what is owed, then more, then with nothing owed.
    for (gives, releases, still) in [(0x800, 0, 0x800), (0x3000, 0x2800, 0), (0x5000, 0x5000, 0)] {
        let release = settle(&owed, gives);
        assert_eq!((release, owed.load(Ordering::Relaxed)), (releases, still));
        title(&mut used, release);
        held -= gives;
    }
    assert_eq!(i64::try_from(used).unwrap(), held);
    assert_eq!((settle(&owed, -5), settle(&owed, 0), settle(&owed, -7)), (0, 0, 0));
    assert_eq!((settle(&owed, 13), owed.load(Ordering::Relaxed)), (1, 0), "debts add up");
}

/// A slot freed whole: its handle released, the pool given its bytes, the
/// slot emptied and put on the free list.
#[test]
fn a_freed_slot_gives_its_handle_back() {
    let t = one();
    let before = layer::outstanding().1;
    for (index, levels, bytes) in [(3, 2, 0x2_0000), (4, 4, 0)] {
        let (texinfo, slot) = t.texinfo(index, 1);
        let j = t.job(texinfo, 0, levels);
        land(&t.update(&j));
        t.swap_in(texinfo, &j);
        let texture = slot.texture();
        assert_eq!(t.call(t.m.slot_free_memory, texinfo as u64, slot.0 as u64, 0), texture);
        let a = asked();
        // (In place: the title counts those bytes elsewhere.)
        assert_eq!(pool(&a), bytes);
        assert_eq!(a.last(), Some(&Asked::PushFree));
        assert_eq!((slot.texture(), memory(texture), layer::outstanding().1), (0, 0, before));
    }
}

/// The two view writers, which serve every texture of the title: one in
/// title memory keeps the title's device call, its address, kind and levels;
/// one at a handle goes to the layer and no device call names the handle.
#[test]
fn views_keep_the_titles_choices_and_no_handle_reaches_the_device() {
    let t = one();
    let class = t.base + CLASSES + 56;
    // (dimension, slices, flags +0x45) and the kind each writer chooses.
    for (dim, array, flags13, written, rewritten) in
        [(1u8, 1u16, 0u8, 4u32, 4u32), (1, 4, 0, 5, 5), (2, 6, 0, 9, 9), (2, 12, 0, 10, 5), (3, 1, 0, 8, 4), (0, 1, 0, 2, 4)]
    {
        let tex = texture(class + 8) as usize;
        let mut view = Block::<32>::new();
        view.u64(8, tex as u64);
        let mut params = Block::<32>::new();
        params.u32(0, 2);
        params.u32(4, 1);
        params.u32(8, 5);
        // SAFETY: the texture's description and memory field.
        unsafe {
            put::<u16>(tex + 0x3C, array);
            put::<u8>(tex + 0x3E, dim);
            put::<u8>(tex + 0x45, flags13);
            put::<u64>(tex + 0x18, 0xd_4950_0000);
        }
        assert_eq!(t.call(t.m.gpu_address, tex as u64, 0, 0), 0xd_4950_0000);
        assert_eq!(t.call(t.m.write_view, view.at_mut() as u64, tex as u64, params.at() as u64), 1);
        let [Asked::PlacedSrv { view: words, .. }] = asked()[..] else { panic!("one device view") };
        assert_eq!((words[0], words[1], words[2]), (98, written, 0x1688), "dimension {dim} of {array}");
        assert_eq!((words[10], words[11], words[15]), (0x4950_0000, 0xd, 3));
        if matches!(written, 2 | 4 | 5 | 8 | 9 | 10) {
            assert_eq!((words[4], words[5]), (1, 5), "dimension {dim} of {array}");
        }
        t.call(t.m.rewrite_view, view.at() as u64, 2, 2);
        let [Asked::PlacedSrv { resource, view: words }] = asked()[..] else { panic!("one device view") };
        assert_eq!(words[1], rewritten, "dimension {dim} of {array}");
        // A cube's description starts at the level; every other view names it.
        let cube = dim == 2 && array < 7;
        assert_eq!((words[4], words[5]), (if cube { 0 } else { 2 }, 9));
        assert_eq!((resource[4], resource[6], resource[7] >> 16), if cube { (256, 256, 9) } else { (1024, 1024, 11) });
        // The coarsest level alone.
        t.call(t.m.rewrite_view, view.at() as u64, 15, 2);
        let [Asked::PlacedSrv { view: words, .. }] = asked()[..] else { panic!("one device view") };
        assert_eq!((words[4], words[5]), (10, 1));
    }
    // A texture with a resource object of its own: the title's plain view.
    let tex = texture(class + 8) as usize;
    let mut view = Block::<32>::new();
    view.u64(8, tex as u64);
    // SAFETY: the title's global and the texture's count.
    unsafe {
        put::<u16>(t.base + TRACKED, 4);
        put::<u16>(tex + 0x12, 2);
    }
    t.call(t.m.rewrite_view, view.at() as u64, 2, 2);
    assert!(matches!(asked()[..], [Asked::Srv([98, 4, 0x1688, 0, 2, 9, ..])]));
    // SAFETY: as above.
    unsafe { put::<u16>(t.base + TRACKED, 0) };

    // At a handle: the layer's view, then the title's publication.
    let (texinfo, slot) = t.texinfo(5, 1);
    let j = t.job(texinfo, 0, 2);
    land(&t.update(&j));
    t.swap_in(texinfo, &j);
    let texture = slot.texture();
    let mut view = Block::<32>::new();
    view.u64(8, texture);
    let params = Block::<32>::new();
    assert_eq!(t.call(t.m.write_view, view.at_mut() as u64, texture, params.at() as u64), 1);
    assert_eq!(asked(), [Asked::Publish]);
    t.call(t.m.rewrite_view, view.at() as u64, 2, 2);
    assert_eq!(asked(), [Asked::Publish]);
    t.update(&t.job(texinfo, 2, 0));
}

/// The CPU's reader waits while its dictionary is not there, and never runs
/// again once it is done.
#[test]
fn the_cpu_reader_waits_for_its_dictionary() {
    let t = one();
    assert_eq!(t.call(t.m.readback_once, 0, 0, 0), 0);
    // SAFETY: the title's globals.
    unsafe {
        assert_eq!(get::<u8>(t.base + READ_DONE), 0, "asked again");
        put::<u8>(t.base + READ_DONE, 1);
    }
    assert_eq!(t.call(t.m.readback_once, 0, 0, 0), 0);
    // SAFETY: as above.
    unsafe { put::<u8>(t.base + READ_DONE, 0) };
}

/// One byte of any of the ten entries another: nothing is replaced.
#[test]
fn another_build_is_left_as_it_is() {
    for broken in 0..10 {
        let (base, m) = title(Some(broken));
        // SAFETY: the image's code.
        let code = || unsafe { std::slice::from_raw_parts(base as *const u8, 0x40 * 10) }.to_vec();
        let before = code();
        // SAFETY: an image of ours; nothing runs in it.
        let refused = unsafe { install(base, m) }.unwrap_err();
        assert!(refused.contains(&format!("title+{:#x} is not the code", 0x40 * broken)), "{refused}");
        assert_eq!(code(), before);
    }
}

/// Placed, the levels left out are as `VICTORY_METAL_TEX_MIP_DROP` says;
/// refused, they are two or more from then on, and the run says so.
#[test]
fn a_refusal_leaves_two_levels_out() {
    let asked = std::env::var("VICTORY_METAL_TEX_MIP_DROP").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0).min(3);
    let lines = said(Ok(10));
    assert!(lines.len() == 1 && lines[0].starts_with("mips on card   on: 10 functions"), "{lines:?}");
    assert_eq!(layer::left_out(), asked);
    let (base, m) = title(Some(3));
    // SAFETY: an image of ours; nothing runs in it.
    let lines = said(unsafe { install(base, m) });
    assert!(lines[0].starts_with("mips on card   not applied: tex_mip_drop_ready_q"), "{lines:?}");
    assert_eq!(layer::left_out(), asked.max(2));
    let raised = lines.get(1).is_some_and(|l| l.contains(&format!("WARNING: VICTORY_METAL_TEX_MIP_DROP={asked} RAISED TO 2")));
    assert_eq!(raised, asked < 2, "{lines:?}");
    assert_eq!(lines.len(), 1 + usize::from(asked < 2));
}

/// `VICTORY_MIP_NO_VIEW=1`: neither the title's function nor ours is let at a view that is not there. (Without it ours reads
/// at address 8, which ends this test's process.)
#[test]
fn a_texture_without_a_view_is_left_alone() {
    let t = one();
    let mut texture = [0u64; 12];
    let at = texture.as_ptr() as u64;
    self::at().set_min_mip(at, 3);
    assert_eq!(asked(), [Asked::MinMip { texture: at, first: 3 }], "without the switch the title is asked as it was");
    SPARES_VIEWS.with(|o| o.set(Some(true)));
    let before = NO_VIEW.load(Ordering::Relaxed);
    self::at().set_min_mip(at, 3);
    self::at().set_min_mip(0, 3);
    assert_eq!(t.call(t.m.rewrite_view, 0, 3, 2), 0);
    assert_eq!((asked(), NO_VIEW.load(Ordering::Relaxed) - before), (vec![], 3));
    texture[5] = 0x1000;
    let at = std::hint::black_box(&texture).as_ptr() as u64;
    self::at().set_min_mip(at, 2);
    assert_eq!(asked(), [Asked::MinMip { texture: at, first: 2 }], "one with a view is set as before");
}

#[test]
fn an_overflowing_debt_does_not_disappear() {
    let owed = AtomicU64::new(u64::MAX - 1);
    assert_eq!(settle(&owed, -2), 0);
    assert_eq!(owed.load(Ordering::Relaxed), u64::MAX);
    assert_eq!(settle(&owed, 3), 0);
    assert_eq!(owed.load(Ordering::Relaxed), u64::MAX - 3);
}

#[test]
fn only_a_terminal_growth_can_expose_a_finer_base_before_release() {
    assert_eq!(finer_base(7, 1, 3, 1, 1, 1), None);
    assert_eq!(finer_base(3, 1, 3, 1, 1, 1), Some(0));
    assert_eq!(finer_base(8, 3, 7, 1, 3, 3), Some(1));
    for entries in 2..=8 {
        for first in 1..entries.min(7) {
            for second in first + 1..entries.min(7) {
                // Even with one known job, a later growth could follow.
                assert_eq!(finer_base(entries, first, second, 1, first as u8, first as u8), None);
            }
        }
    }
    assert_eq!(finer_base(7, 3, 7, 1, 3, 3), Some(0));
    for (cur, wanted, pending, requested, resident) in [
        (0, 2, 1, 0, 0), (2, 2, 1, 2, 2), (3, 1, 1, 3, 3), (3, 8, 1, 3, 3),
        (2, 3, 2, 2, 2), (2, 3, 0, 2, 2), (2, 3, 1, 1, 2), (2, 3, 1, 2, 1),
        (2, 3, 1, 3, 3), (0, 7, 1, 0, 0), (2, 7, 1, 3, 3), (2, 7, 1, 2, 1),
        (2, 7, 1, 1, 2), (2, 7, 2, 2, 2), (2, 7, 0, 2, 2),
    ] {
        assert_eq!(finer_base(7, cur, wanted, pending, requested, resident), None);
    }
}
