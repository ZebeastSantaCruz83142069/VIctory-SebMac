//! `xmem.dll`: console memory, served from host memory. The GPU side works
//! from CPU addresses (unified memory), so memory types and bandwidth
//! classes change nothing here; what constrains addresses (alignment,
//! 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, RwLock};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use victory_gpu::forget_reserved;
use victory_gpu::crash_trail::{self as trail, Kind as Trail};

use super::{page_check, page_find};
use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;

/// Whether we run under Wine (its ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: LazyLock<bool> = LazyLock::new(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    });
    *WINE
}

/// Direct-mapped Metal physical reservations (`start -> end`): single committed
/// Wine regions where `XMemMapPhysicalPages` remaps `MetalPhysicalHeap` slices
/// directly via `mach_vm_remap` / `metal_detach_view` with zero wineserver
/// `MapViewOfFile3` / `UnmapViewOfFile2` churn.
static DIRECT_RESERVATIONS: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

fn in_direct_reservation(base: usize, len: usize) -> bool {
    let Some(end) = base.checked_add(len) else { return false };
    let map = DIRECT_RESERVATIONS.read().unwrap_or_else(|e| e.into_inner());
    map.range(..=base).next_back().is_some_and(|(_, &r_end)| end <= r_end)
}

fn take_direct_reservation(base: usize) -> Option<usize> {
    DIRECT_RESERVATIONS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&base)
        .map(|end| end.saturating_sub(base))
}

/// mac: the host placeholder reservations of 64 KiB pages `XMemVirtualAlloc`
/// made (`start -> end`; not the direct Metal ones), so that
/// [`title_virtual_free`] can tell their release and, with
/// `VICTORY_XMEM_UNMAP_PLACEHOLDER=1`, take the physical-page views still in
/// one down as it does a direct reservation's: a view left in `views` holds
/// its section, and the section's Metal buffer, for ever.
static PLACEHOLDER_RESERVATIONS: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

/// `VICTORY_XMEM_UNMAP_PLACEHOLDER=1` (off by default): see
/// [`PLACEHOLDER_RESERVATIONS`].
fn unmap_placeholder_on_free() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_XMEM_UNMAP_PLACEHOLDER").as_deref() == Ok("1"))
}

/// `VICTORY_XMEM_RESERVATIONS=1` (off by default; from larp dde59866, which
/// has it from skuza-oss/vodka 3d4510e6; GPL-3.0-or-later; changed for our
/// two lists): the lists above follow what the system holds. A new
/// reservation takes the place of whatever a list still says of its
/// addresses: an old entry inside it hides it ([`in_direct_reservation`]
/// asks the nearest start below), and physical pages mapped behind that
/// entry fail. And one the system refuses to release stays listed. Each is
/// counted and said, the 1st, 2nd, 4th time and so on.
fn reservations_followed() -> bool {
    #[cfg(test)]
    if let Some(asked) = tests::FOLLOWED.with(|f| f.get()) {
        return asked;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_XMEM_RESERVATIONS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_XMEM_RESERVATIONS=1: entries of reservations that are gone are dropped, those not released are kept");
        }
        on
    })
}

/// The system just gave `[at, at + size)` as a new reservation: what the
/// lists still say of it is of one that is gone. (Before its own entry is
/// made; a release takes its entry out before the system can give the
/// addresses again, so no live one is met.)
fn forget_gone(at: usize, size: usize) {
    static GONE: AtomicUsize = AtomicUsize::new(0);
    let end = at.saturating_add(size);
    let [direct, placeholders] = [&DIRECT_RESERVATIONS, &PLACEHOLDER_RESERVATIONS].map(|list| {
        // Mostly nothing is there, and mappings on other threads read the list.
        let met = list.read().unwrap_or_else(|e| e.into_inner()).range(..end).next_back().is_some_and(|(_, &e)| e > at);
        if met { forget_reserved(&mut list.write().unwrap_or_else(|e| e.into_inner()), at, end) } else { Vec::new() }
    });
    // The GPU side keeps a list of the direct ones too.
    victory_gpu::metal_physical_gone(at, end);
    let touched = direct.len() + placeholders.len();
    if touched > 0 {
        let times = GONE.fetch_add(1, Ordering::Relaxed) + 1;
        if times.is_power_of_two() {
            tracing::warn!(
                times,
                touched,
                "VICTORY_XMEM_RESERVATIONS: a new reservation at {at:#x} of {size:#x} bytes stands where the lists had old ones: dropped (times: since the start)"
            );
        }
    }
}

/// The system refused to release the reservation `[at, end)` that `list`
/// had: it is listed again, and true. Not where the list has another of its
/// addresses by now: the entry was of one long gone then, and another
/// thread's new one stands there.
fn still_reserved(list: &RwLock<BTreeMap<usize, usize>>, at: usize, end: usize) -> bool {
    static KEPT: AtomicUsize = AtomicUsize::new(0);
    let error = std::io::Error::last_os_error();
    {
        let mut list = list.write().unwrap_or_else(|e| e.into_inner());
        if list.range(..end).next_back().is_some_and(|(_, &e)| e > at) {
            return false;
        }
        list.insert(at, end);
    }
    let times = KEPT.fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::warn!(times, %error, "VICTORY_XMEM_RESERVATIONS: the reservation at {at:#x} was not released and stays listed (times: since the start)");
    }
    true
}

/// mac: the title's releases (`VirtualFree` with `MEM_RELEASE` and no size)
/// by path: a direct reservation, a placeholder reservation, anything else;
/// then the placeholder ones that still had physical-page views in them and
/// those views. Counted always (a few atomics a release); an `xmem releases`
/// line at a release, at most every 5 s.
static RELEASES: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
const RELEASE_DIRECT: usize = 0;
const RELEASE_PLACEHOLDER: usize = 1;
const RELEASE_OTHER: usize = 2;

fn note_release(path: usize, views: usize) {
    RELEASES[path].fetch_add(1, Ordering::Relaxed);
    if views > 0 {
        RELEASES[3].fetch_add(1, Ordering::Relaxed);
        RELEASES[4].fetch_add(views, Ordering::Relaxed);
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed().as_secs() < 5) {
        return;
    }
    *last = Some(std::time::Instant::now());
    let r: Vec<usize> = RELEASES.iter().map(|a| a.load(Ordering::Relaxed)).collect();
    tracing::info!(
        "xmem releases since the start: direct reservations {}, placeholder reservations {} ({} with physical-page \
         views still in them, {} views; taken down: {}), other {}",
        r[RELEASE_DIRECT],
        r[RELEASE_PLACEHOLDER],
        r[3],
        r[4],
        if unmap_placeholder_on_free() { "yes, VICTORY_XMEM_UNMAP_PLACEHOLDER=1" } else { "no" },
        r[RELEASE_OTHER],
    );
}

/// Standard memory the title has handed to the system.
static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

// Console additions to the host's flags.
/// 2 MiB pages; the host reads this bit as large pages, which need a
/// privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`. Above them the console
/// adds GPU access bits (0x800-0x40000). Write-combining and uncached are
/// dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// The addresses XMem `flags` allow, first and last: the low 4 GiB for
/// 32-bit memory; else from 4 GiB (kept for 32-bit requests, which the
/// title's big pools would otherwise crowd out) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps
/// title memory there, and its ray-tracing structures must be (the title's
/// BVH builder refuses one above; the title asks for its GPU heap
/// with no field). Decision 0001.
fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let (lowest, highest) = address_range(flags);
    // mac: the protection as the title asked, before the console bits go.
    let asked = protect;
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later
    // (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: committing part of such a reservation later would fail
    // (the title's 23 calls never do); replace that part of the
    // placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one.
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    let mut direct_metal = false;
    if placeholder {
        if base.is_null() && victory_gpu::metal_physical_heaps() {
            // Direct-mapped Metal physical reservation: one committed region in
            // Wine, remapped per slice via `mach_vm_remap` with no wineserver views.
            kind |= MEM_RESERVE | MEM_COMMIT;
            protect = PAGE_READWRITE;
            direct_metal = true;
        } else {
            kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
        }
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // Address requirements apply to reservations at an address of our choice.
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        // The GPU side copies only the pages the title wrote since its last
        // copy (`victory_gpu`, decision 0007); placeholders cannot be
        // watched (their physical-page views are copied whole). Nor is
        // anything under Rosetta, where Wine's watch faults on first writes
        // Rosetta cannot resume (`victory_gpu::fault_tracking`).
        if !placeholder && kind & MEM_RESERVE_PLACEHOLDER == 0 && victory_gpu::fault_tracking() {
            kind |= MEM_WRITE_WATCH;
        }
    }
    // SAFETY: the title's own arguments, cleaned of console bits; the
    // parameter points at `requirements`, which outlives the call.
    let allocate = |parameter: &mut MEM_EXTENDED_PARAMETER, k: u32, p: u32| unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base,
            size,
            k,
            p,
            if constrained {
                parameter
            } else {
                std::ptr::null_mut()
            },
            constrained.into(),
        )
    };
    // Zero-copy buffers (`VICTORY_ALIAS_BUFFERS`): what of a commit at a
    // given address was not committed before it.
    let aliasing = victory_gpu::alias_buffers();
    let before = (aliasing && !base.is_null() && kind & MEM_COMMIT != 0)
        .then(|| victory_gpu::alias_uncommitted(base as usize, size));
    let mut at = allocate(&mut parameter, kind, protect);
    // If Wine refused a direct committed reservation (e.g. commit limit), fall
    // back seamlessly to a regular placeholder reservation.
    if at.is_null() && direct_metal {
        direct_metal = false;
        kind = (kind & !MEM_COMMIT) | MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
        protect = PAGE_NOACCESS;
        at = allocate(&mut parameter, kind, protect);
    }
    // A 32-bit request that found no room below 4 GiB: the guards there
    // make way for it.
    if at.is_null() && constrained && highest < FOUR_GIB {
        at = low_guards::retry(size, || allocate(&mut parameter, kind, protect));
    }
    if at.is_null() {
        let error = std::io::Error::last_os_error();
        if kind & MEM_COMMIT != 0 {
            commit_refused(size, "virtual memory", error);
        } else {
            tracing::warn!(
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                %error,
                "XMemVirtualAlloc refused"
            );
        }
    }
    // A new reservation, of any kind and also at an address the title names (the system starts it at or below that one). A
    // commit alone lies in a reservation there is, and so does what replaces a placeholder.
    if !at.is_null() && kind & (MEM_RESERVE | MEM_REPLACE_PLACEHOLDER) == MEM_RESERVE && reservations_followed() {
        let before = if constrained { 0 } else { (base as usize).saturating_sub(at as usize) };
        forget_gone(at as usize, size.saturating_add(before));
    }
    if !at.is_null() && direct_metal {
        DIRECT_RESERVATIONS
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(at as usize, (at as usize).saturating_add(size));
        victory_gpu::metal_physical_reserved(at as usize, size);
    }
    if !at.is_null() && placeholder && !direct_metal && kind & MEM_RESERVE_PLACEHOLDER != 0 {
        PLACEHOLDER_RESERVATIONS
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(at as usize, (at as usize).saturating_add(size));
    }
    if !at.is_null() && !placeholder && kind & MEM_COMMIT != 0 && kind & MEM_RESERVE_PLACEHOLDER == 0 {
        victory_gpu::title_memory_committed(at as usize, size);
    }
    if !at.is_null() && aliasing {
        let eligible = kind & MEM_COMMIT != 0
            && kind & MEM_RESERVE_PLACEHOLDER == 0
            && protect == PAGE_READWRITE
            && (at as usize).is_multiple_of(PAGE)
            && size >= PAGE
            && size.is_multiple_of(PAGE);
        victory_gpu::alias_committed(at as usize, size, base.is_null(), eligible, before.as_deref());
    }
    // mac: stage 2's counts (`notes/alias-physical-design.md`, I0;
    // `VICTORY_ALIAS_PHYSICAL` set): the reservations physical pages are
    // mapped into, and their sizes.
    if placeholder && !at.is_null() && victory_gpu::physical_counts() {
        victory_gpu::physical_reserved(at as usize, size);
        // mac: stage 2's GPU side (`=gpu`): the reservation's pieces.
        if victory_gpu::physical_gpu_mode() {
            victory_gpu::alias_physical_reserved(at as usize, size);
        }
    }
    // The native Metal bridge (`VICTORY_METAL=1`): a buffer over each
    // read-write commit of whole pages (docs/metal/DECISIONS.md D9).
    if !at.is_null()
        && kind & MEM_COMMIT != 0
        && kind & MEM_RESERVE_PLACEHOLDER == 0
        && protect == PAGE_READWRITE
        && (at as usize).is_multiple_of(PAGE)
        && size >= PAGE
        && size.is_multiple_of(PAGE)
        && victory_gpu::native_metal_on()
    {
        victory_gpu::native_private_committed(at as usize, size);
    }
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc"
        );
    }
    // mac: `VICTORY_CRASH_TRAIL` (one load without it), here and below.
    if !at.is_null() {
        trail::note(
            Trail::Reserve,
            at as u64,
            size as u64,
            u32::from(direct_metal) | u32::from(constrained) << 1,
            u64::from(kind) | flags << 32,
        );
    }
    // mac: `VICTORY_MEMORY_KINDS` (one load without it).
    if !at.is_null() && victory_gpu::memory_kinds() {
        victory_gpu::memory_kind_region(at as usize, size, asked, flags);
    }
    at
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag, since
// all of it is GPU-reachable here (the title's BVH builder, the
// only caller, wants graphics memory); remember the flags of
// `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        if in_direct_reservation(address as usize, 1)
            && key_at(&physical(), address as usize).is_none()
        {
            info.host.State = MEM_RESERVE;
            info.host.Protect = PAGE_NOACCESS;
        }
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header: the block's size and alignment, just below the
/// pointer handed out.
const HEADER: usize = 2 * size_of::<usize>();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    // An alignment of at least 16 leaves room for the header.
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

/// The allocation and free routines the title's exe exports as
/// `__XMemAllocationHooks__` (the title does): `XMemAlloc` and
/// `XMemFree` call them, for the title's own calls and its middleware's;
/// the `…Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        // Looked up once the title is mapped, which is before it runs.
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                // SAFETY: a mapped image and a NUL-terminated name.
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::info!(found = at != 0, "xmem allocation hooks");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (at as *const [usize; 2]).read() }
}

/// The title's general allocator, for middleware too: its hook if it has
/// one, else [`XMemAllocDefault`].
pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

/// See [`XMemAlloc`].
pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// The system allocator behind [`XMemAlloc`].
pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    // shortcut: the host heap's addresses lie above 2^40, unlike the
    // console's; nothing seen builds ray-tracing structures in this memory
    // (the title uses its GPU heap). Sub-allocate from a
    // reservation below 2^40 if one does.
    // SAFETY: the layout has a non-zero size.
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        tracing::warn!(size, "XMemAllocDefault: the host heap is out of memory");
        return block.cast();
    }
    // SAFETY: the block holds the alignment (at least the header) and then
    // `size` bytes.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user.cast()
    }
}

/// Frees what [`XMemAllocDefault`] returned, given the same attributes.
pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    // SAFETY: the address came from `XMemAlloc` with these attributes: a
    // whole reservation, or a header-prefixed block.
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            if victory_gpu::alias_buffers() {
                victory_gpu::unalias_region(address as usize);
            }
            victory_gpu::native_private_released(address as usize);
            victory_gpu::metal_memory_unmapping(address as usize, 0);
            VirtualFree(address, 0, MEM_RELEASE);
            return;
        }
        let user = address.cast::<u8>();
        let [size, align] = user.sub(HEADER).cast::<[usize; 2]>().read();
        dealloc(
            user.sub(align),
            Layout::from_size_align_unchecked(size, align),
        );
    }
}

/// A retail console has no tools memory.
pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages: on the console, 64 KiB frames a title maps into its own
// reservations, at more than one address if it likes. Here each allocation
// is a pagefile-backed section, its pages are 64 KiB slices of it, and a
// mapping is a view of consecutive slices in place of a host placeholder.

const PAGE: usize = 64 << 10;
/// Whether the Wine address-space hints are on (`VICTORY_WINE_ADDR=1`, off by
/// default until measured): the 2.75 GiB low-address slack and own section
/// views above 2 TiB, for an unpatched Wine.
pub(crate) fn wine_addr_hints() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        on_wine() && std::env::var_os("VICTORY_WINE_ADDR").is_some_and(|v| v == "1")
    });
    *ON
}

/// Minimum starting address for our own whole-section and fallback views under
/// Wine (`2 TiB`): above the title's 40-bit address space (`< 1 TiB`) and
/// above Metal's `~1 TiB` host GPU heaps on macOS, so an unpatched Wine's
/// `try_map_free_area` does not step 64 KiB at a time across `< 4 GiB` or
/// gigabytes of host mappings while holding `virtual_mutex`.
const OWN_VIEW_FLOOR: usize = 2 << 40;

/// Maps `[offset, offset + size)` of `section` writable for our own CPU writes
/// (DirectStorage destinations), starting at or above [`OWN_VIEW_FLOOR`] under
/// Wine and falling back to [`MapViewOfFile`] if the host refuses the hint.
unsafe fn map_own_view(section: HANDLE, offset: u64, size: usize) -> MEMORY_MAPPED_VIEW_ADDRESS {
    use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
    if wine_addr_hints() {
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: OWN_VIEW_FLOOR as *mut c_void,
            HighestEndingAddress: std::ptr::null_mut(),
            Alignment: 0,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // SAFETY: caller owns `section`; `parameter` points at `requirements`,
        // which outlives the call.
        let view = unsafe {
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                std::ptr::null(),
                offset,
                size,
                0,
                PAGE_READWRITE,
                &mut parameter,
                1,
            )
        };
        if !view.Value.is_null() {
            return view;
        }
    }
    // SAFETY: caller owns `section`.
    unsafe {
        MapViewOfFile(
            section,
            FILE_MAP_WRITE,
            (offset >> 32) as u32,
            offset as u32,
            size,
        )
    }
}

struct Section {
    handle: HANDLE,
    size: usize,
    /// Optional shared CPU/GPU backing. The file still supplies Wine's
    /// placeholder-view metadata.
    ///
    /// mac: in every build, with `VICTORY_ALIAS_PHYSICAL=cpu`
    /// (`victory_gpu::physical_heap`); every title view of the section's
    /// pages is remapped onto it ([`map`]), and [`Section::whole`] is it.
    shared: Option<victory_gpu::PhysicalHeap>,
    /// Optional shared Metal backing (`VICTORY_GPU=metal`).
    metal: Option<victory_gpu::MetalPhysicalHeap>,
    /// Our own view of the whole section, mapped the first time a
    /// DirectStorage request writes its pages and kept while the section
    /// lives (0: it could not be mapped). A view per request cost a map
    /// and an unmap, and under Wine each holds the process's one
    /// virtual-memory lock across a wineserver request: every page fault
    /// and protection change on other threads waits for it (#50).
    whole: OnceLock<usize>,
}

// SAFETY: a section handle may be used from any thread, and the view is
// plain memory.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Section {
    /// The address of our view of the whole section, mapped the first time;
    /// `None` if the host would not map it.
    fn whole(&self) -> Option<usize> {
        if let Some(shared) = &self.shared {
            return Some(shared.cpu_address());
        }
        if let Some(metal) = &self.metal {
            return Some(metal.cpu_address());
        }
        let at = *self.whole.get_or_init(|| {
            // SAFETY: our section; the view is ours until the section drops.
            unsafe { map_own_view(self.handle, 0, self.size) }.Value as usize
        });
        (at != 0).then_some(at)
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        // mac: stage 2's counts.
        if victory_gpu::physical_counts() {
            victory_gpu::physical_section(self.size, -1);
        }
        // Before the whole view goes: the native Metal buffer over it.
        victory_gpu::native_section_dropped(self as *const Section as usize);
        if let Some(&at) = self.whole.get()
            && at != 0
        {
            // SAFETY: our view of the section; nothing borrows it any more
            // (views of it hold the section).
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                })
            };
        }
        // SAFETY: our handle; views keep the section alive on their own.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Where a page lives, or what a view starts with: a section and a page
/// index in it.
#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

#[derive(Default)]
struct Physical {
    next_page: usize,
    pages: HashMap<usize, Slice>,
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// Where each slice (section, page index) is mapped: the addresses of
    /// its page in every view showing it (the GPU side's change tracking
    /// follows writes through one view to the others,
    /// `victory_gpu::title_memory_aliased`).
    shown: HashMap<(usize, usize), Vec<usize>>,
    /// Once numbers are given again: the free ones from [`FIRST_PAGE`] to
    /// [`PAGE_LIMIT`], as runs (start to end, apart and not touching),
    /// kept up as pages are given and freed so that giving one never sorts
    /// every live number under this lock. `None` until then; from then on
    /// they hold [`Physical::next_page`]'s numbers too, so it gives none.
    free: Option<BTreeMap<usize, usize>>,
    /// Metal serial that must complete before an unmapped physical slice
    /// `(section_ptr, page_index)` is remapped or overwritten by DirectStorage.
    unmapped_until: HashMap<(usize, usize), u64>,
    /// Views (by address) the Metal side has let go of already, ahead of
    /// their unmapping by the call that holds this lock, with the serial
    /// each left ([`release_ahead`]). Empty between calls.
    released: HashMap<usize, Option<u64>>,
}

/// The first page number given out; 0 stays unused.
const FIRST_PAGE: usize = 0x10_0000;
/// Numbers from here on do not survive the title's 21-bit `number >> 4`
/// ([`FRAMES`]).
const PAGE_LIMIT: usize = 1 << 25;

impl Physical {
    /// The first of `n` numbers, [`FRAMES`] apart, for new pages: after the
    /// last one given while they fit the title's 21 bits (as before), then
    /// the lowest run of `n` freed ones. `None` if there is no such run.
    fn take(&mut self, n: usize) -> Option<usize> {
        let len = n.checked_mul(FRAMES)?;
        let end = self.next_page.checked_add(len);
        if let Some(end) = end.filter(|&end| end <= PAGE_LIMIT) {
            let first = self.next_page;
            self.next_page = end;
            return Some(first);
        }
        if self.free.is_none() {
            tracing::info!("page numbers reach the title's 21 bits: freed ones are given again");
            // Once: the live numbers sorted, for the runs between them.
            let mut used: Vec<usize> = self.pages.keys().copied().collect();
            used.sort_unstable();
            self.free = Some(free_runs(used));
            // The runs hold every number now, the top ones too: giving any
            // out here as well gave the same numbers twice.
            self.next_page = PAGE_LIMIT;
        }
        take_run(self.free.as_mut()?, len)
    }

    /// Forgets page `number`; once numbers are given again, it is free.
    fn free(&mut self, number: usize) {
        if let Some(slice) = self.pages.remove(&number) {
            self.unmapped_until.remove(&slice.key(0));
            if let Some(free) = &mut self.free {
                free_number(free, number);
            }
        }
    }
}

/// The runs (start to end) from [`FIRST_PAGE`] to [`PAGE_LIMIT`] with no
/// number in `used` (sorted, multiples of [`FRAMES`] apart).
fn free_runs(used: impl IntoIterator<Item = usize>) -> BTreeMap<usize, usize> {
    let mut runs = BTreeMap::new();
    let mut start = FIRST_PAGE;
    for at in used.into_iter().chain([PAGE_LIMIT]) {
        if at > start {
            runs.insert(start, at);
        }
        start = start.max(at.saturating_add(FRAMES));
    }
    runs
}

/// The lowest run of `len` (a multiple of [`FRAMES`]) free numbers, taken
/// out of `free`: the start of the first run that long.
fn take_run(free: &mut BTreeMap<usize, usize>, len: usize) -> Option<usize> {
    let (&start, &end) = free.iter().find(|(start, end)| *end - *start >= len)?;
    free.remove(&start);
    if end - start > len {
        free.insert(start + len, end);
    }
    Some(start)
}

/// Puts `number` back into `free`, joined with the runs it touches.
fn free_number(free: &mut BTreeMap<usize, usize>, number: usize) {
    let (mut start, mut end) = (number, number + FRAMES);
    if let Some((&s, &e)) = free.range(..=number).next_back()
        && e >= number
    {
        if e >= end {
            return; // already free
        }
        free.remove(&s);
        start = s;
    }
    if let Some(e) = free.remove(&end) {
        end = e;
    }
    free.insert(start, end);
}

/// The lowest `start` from [`FIRST_PAGE`] where `len` (a multiple of
/// [`FRAMES`]) numbers up to [`PAGE_LIMIT`] are all outside `used`
/// (sorted): what [`Physical::take`] did before keeping [`Physical::free`],
/// the tests' reference.
#[cfg(test)]
fn free_run(used: impl IntoIterator<Item = usize>, len: usize) -> Option<usize> {
    let mut start = FIRST_PAGE;
    for at in used.into_iter().chain([PAGE_LIMIT]) {
        if at.checked_sub(start).is_some_and(|gap| gap >= len) {
            return Some(start);
        }
        start = start.max(at.checked_add(FRAMES)?);
    }
    None
}

impl Slice {
    /// The key of page `k` of the slices from this one on in `shown`.
    fn key(&self, k: usize) -> (usize, usize) {
        (Arc::as_ptr(&self.section) as usize, self.index + k)
    }

    /// Its page as the crash trail numbers it.
    fn place(&self) -> u64 {
        trail::place(Arc::as_ptr(&self.section) as usize, self.index)
    }
}

/// mac: starts the crash trail (`VICTORY_CRASH_TRAIL=1`), which asks for the
/// title's mapped views when it writes a file. The thread that faulted may
/// hold the page table: then there are none, not a wait.
pub fn start_crash_trail(folder: std::path::PathBuf) {
    trail::start(
        || {
            let physical = match PHYSICAL.try_lock() {
                Ok(physical) => physical,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return None,
            };
            let view = |(&at, (len, slice)): (&usize, &(usize, Slice))| (at, *len, slice.place());
            Some(physical.views.iter().map(view).collect())
        },
        folder.clone(),
    );
    page_find::start(folder.clone(), page_find::Pages { sections, shown });
    page_check::start(folder, each_view_page);
}

/// The sections the title's views show, for [`page_find`].
fn sections() -> Vec<page_find::Part> {
    let mut parts: Vec<page_find::Part> = Vec::new();
    for (_, slice) in physical().views.values() {
        let section = Arc::as_ptr(&slice.section) as usize;
        if let Some(metal) = &slice.section.metal
            && parts.iter().all(|p| p.section != section)
        {
            parts.push(page_find::Part { keep: slice.section.clone(), section, at: metal.cpu_address(), size: slice.section.size });
        }
    }
    parts
}

/// The title's addresses showing the page, for [`page_find`].
fn shown(key: page_check::Key) -> Vec<usize> {
    physical().shown.get(&key).cloned().unwrap_or_default()
}

/// The GiB of title addresses the GPU's page mappings go to, by bit: a page
/// shown there is a texture's ([`page_check`], which alone keeps it).
static GPU_AREAS: AtomicU64 = AtomicU64::new(0);

fn in_gpu_area(at: usize) -> bool {
    at >> 30 < 64 && GPU_AREAS.load(Ordering::Relaxed) >> (at >> 30) & 1 == 1
}

/// Every page of the title's views of the shared memory, as the title's
/// address and ours, a few hundred views at a time under the page table's
/// lock (not the view of all pages, which never changes); their number.
fn each_view_page(f: &mut dyn FnMut(usize, usize)) -> usize {
    let (mut from, mut n) = (0, 0);
    loop {
        let physical = physical();
        let mut last = None;
        for (&at, (len, slice)) in physical.views.range(from..).take(256) {
            last = Some(at);
            let Some(metal) = slice.section.metal.as_ref().filter(|_| *len < 1 << 30) else { continue };
            for k in 0..len / PAGE {
                f(at + k * PAGE, metal.cpu_address() + (slice.index + k) * PAGE);
                n += 1;
            }
        }
        drop(physical);
        match last {
            Some(at) => from = at + 1,
            None => return n,
        }
    }
}

/// The pages a storage read to `[at, at + len)` goes to, for [`page_check`].
pub(crate) fn read_targets(at: usize, len: usize) -> Vec<page_check::Target> {
    let physical = physical();
    (at & !(PAGE - 1)..at + len)
        .step_by(PAGE)
        .filter_map(|at| {
            let slice = slice_at(&physical, at)?;
            let page = slice.section.metal.as_ref()?.cpu_address() + slice.index * PAGE;
            Some(page_check::Target { key: slice.key(0), at, page, keep: slice.section, texture: false })
        })
        .collect()
}

/// Which of `targets` are textures' pages now: shown to the GPU as well,
/// and by a mapping made for their owner of now.
pub(crate) fn mark_textures(targets: &mut [page_check::Target]) {
    let physical = physical();
    for t in targets {
        t.texture = page_check::is_texture(t.key)
            && physical.shown.get(&t.key).is_some_and(|at| at.iter().any(|&at| in_gpu_area(at)));
    }
}

/// Every address of a title view showing a page that title memory at
/// `[at, at + len)` shows, except the page's own address: pushed to `out`
/// as (page address, other address). Tests read `shown` back with it; the
/// GPU side's change tracking (`victory_gpu::watch`) marks writes there too.
#[cfg(test)]
fn aliases(at: usize, len: usize, out: &mut Vec<(usize, usize)>) {
    let physical = physical();
    let end = at.saturating_add(len);
    let first = physical
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, (size, _))| *base + size > at)
        .map(|(base, _)| *base);
    let starts = first.into_iter().chain(physical.views.range(at.saturating_add(1)..end).map(|(b, _)| *b));
    for base in starts.collect::<Vec<_>>() {
        let (size, slice) = &physical.views[&base];
        let (from, to) = (at.max(base), end.min(base + size));
        for page in (from / PAGE..to.div_ceil(PAGE)).map(|p| p * PAGE) {
            let k = (page - base) / PAGE;
            if let Some(addresses) = physical.shown.get(&slice.key(k)) {
                out.extend(addresses.iter().filter(|&&a| a != page).map(|&a| (page, a)));
            }
        }
    }
}

/// The addresses of title views showing `pages` (page numbers): writes into
/// them through our own views must be reported there.
fn shown_at(pages: &[usize]) -> Vec<usize> {
    let physical = physical();
    pages
        .iter()
        .filter_map(|p| physical.pages.get(p))
        .filter_map(|slice| physical.shown.get(&slice.key(0)))
        .flatten()
        .copied()
        .collect()
}

/// Reports writes into physical pages through our own views at every title
/// view showing them (DirectStorage's page destinations).
fn report_written(shown: &[usize]) {
    for &page in shown {
        #[cfg(test)]
        REPORTED.with(|r| r.borrow_mut().push(page));
        drop(victory_gpu::kernel_will_write(page, PAGE));
    }
}

#[cfg(test)]
thread_local! {
    /// The title addresses this thread's writes into physical pages reported.
    static REPORTED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(|| {
    Mutex::new(Physical {
        // Page numbers are opaque to titles; 0 stays unused.
        next_page: FIRST_PAGE,
        ..Default::default()
    })
});

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    // mac: the "buffer sources" line's count of the title's allocations.
    victory_gpu::note_physical_allocation(n);
    if victory_gpu::metal_physical_heaps() {
        let Some(sections) = allocate_sections(n, |pages| {
            let size = pages * PAGE;
            let metal_heap = victory_gpu::MetalPhysicalHeap::new(size)?;
            // SAFETY: plain section creation; file supplies Wine's placeholder metadata.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE | if on_wine() { SEC_COMMIT } else { SEC_RESERVE },
                    (size as u64 >> 32) as u32,
                    size as u32,
                    std::ptr::null(),
                )
            };
            (!handle.is_null()).then(|| {
                Arc::new(Section {
                    handle,
                    size,
                    shared: None,
                    metal: Some(metal_heap),
                    whole: OnceLock::new(),
                })
            })
        }) else {
            tracing::warn!(n, "XMemAllocatePhysicalPages could not allocate Metal backing");
            // SAFETY: checked non-null.
            unsafe { count.write(0) };
            return 0;
        };
        tracing::debug!(
            n,
            flags = format_args!("{flags:#x}"),
            "XMemAllocatePhysicalPages"
        );
        let mut physical = physical();
        let Some(first) = physical.take(n) else {
            drop(physical);
            tracing::warn!(n, "XMemAllocatePhysicalPages: out of page numbers");
            // SAFETY: checked non-null.
            unsafe { count.write(0) };
            return 0;
        };
        let mut page = 0;
        for (length, section) in sections {
            for index in 0..length {
                let slice = Slice {
                    section: section.clone(),
                    index,
                };
                let number = first + page * FRAMES;
                physical.pages.insert(number, slice);
                // SAFETY: the title passes room for all `n` page numbers.
                unsafe { pages.add(page).write(number) };
                page += 1;
            }
        }
        return 1;
    }
    // A pagefile-backed section of `size` bytes, its pages committed when
    // first mapped or written (`commit`): the title asks for 6.1
    // GiB at once, which a busy host often cannot commit (error 1450).
    // SAFETY: plain section creation.
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            // Under Wine a committed section is a sparse file, free until
            // touched, and committing a reserved one page by page costs a
            // wineserver request each that scans every range committed so
            // far: commit it whole there.
            PAGE_READWRITE | if on_wine() { SEC_COMMIT } else { SEC_RESERVE },
            (size as u64 >> 32) as u32,
            size as u32,
            std::ptr::null(),
        )
    };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!(n, %error, "XMemAllocatePhysicalPages failed");
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
        return 0;
    }
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages"
    );
    let section = Arc::new(Section {
        handle,
        size,
        shared: victory_gpu::physical_heap(size),
        metal: None,
        whole: OnceLock::new(),
    });
    // mac: stage 2's counts.
    if victory_gpu::physical_counts() {
        victory_gpu::physical_section(size, 1);
    }
    // The native Metal bridge (`VICTORY_METAL=1`, docs/metal/): one buffer
    // over our view of the whole section, which title views resolve to.
    if victory_gpu::native_metal_on()
        && let Some(whole) = section.whole()
    {
        victory_gpu::native_section_made(Arc::as_ptr(&section) as usize, whole, size);
    }
    let mut physical = physical();
    let Some(first) = physical.take(n) else {
        drop(physical);
        // The title keeps 21 bits of a number (`FRAMES`).
        tracing::warn!(n, "XMemAllocatePhysicalPages: out of page numbers");
        // SAFETY: checked non-null. The section goes with `section`.
        unsafe { count.write(0) };
        return 0;
    };
    for index in 0..n {
        let slice = Slice {
            section: section.clone(),
            index,
        };
        let number = first + index * FRAMES;
        physical.pages.insert(number, slice);
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(number) };
    }
    1
}

/// Splits a physical-page allocation across multiple Metal heaps if a single
/// allocation exceeds Metal's maximum buffer length.
fn allocate_sections<T>(n: usize, mut make: impl FnMut(usize) -> Option<T>) -> Option<Vec<(usize, T)>> {
    let mut left = n;
    let mut limit = n;
    let mut sections = Vec::new();
    while left != 0 {
        let size = left.min(limit);
        if let Some(section) = make(size) {
            sections.push((size, section));
            left -= size;
        } else if size > 1 {
            limit = size.div_ceil(2);
        } else {
            return None;
        }
    }
    Some(sections)
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// How many of `pages` are no allocated page (diagnostics: a DirectStorage
/// destination that could not be written).
pub(crate) fn unknown_pages(pages: &[usize]) -> usize {
    let physical = physical();
    pages.iter().filter(|p| !physical.pages.contains_key(p)).count()
}

/// Pages still mapped stay readable through their views until unmapped.
pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    let mut physical = physical();
    for i in 0..n {
        // SAFETY: the title passes `n` page numbers.
        physical.free(unsafe { *pages.add(i) });
    }
    1
}

/// Consecutive slices of one section, committed and writable: through our
/// view of the whole section, or through a view of their own if the host
/// would not map all of it, unmapped when dropped.
struct View {
    at: usize,
    len: usize,
    /// The view this maps for itself, if any.
    own: Option<MEMORY_MAPPED_VIEW_ADDRESS>,
    /// Keeps the section, and with it the whole view, while this lives.
    _section: Arc<Section>,
}

impl View {
    /// `n` slices from `slice` on.
    fn map(slice: &Slice, n: usize) -> Option<View> {
        let (offset, len) = ((slice.index * PAGE) as u64, n * PAGE);
        let section = slice.section.clone();
        if let Some(whole) = section.whole() {
            let at = whole + offset as usize;
            return commit(at, len).then_some(View {
                at,
                len,
                own: None,
                _section: section,
            });
        }
        // SAFETY: slices of a section we own; the view is ours until dropped.
        let own = unsafe { map_own_view(section.handle, offset, len) };
        if own.Value.is_null() {
            return None;
        }
        let view = View {
            at: own.Value as usize,
            len,
            own: Some(own),
            _section: section,
        };
        commit(view.at, len).then_some(view)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view holds `len` committed read-write bytes, ours
        // alone while `self` lives (other views of the slices only alias
        // them, as the console's do).
        unsafe { std::slice::from_raw_parts_mut(self.at as *mut u8, self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        if let Some(own) = self.own {
            // SAFETY: the view this mapped.
            unsafe { UnmapViewOfFile(own) };
        }
    }
}

/// The pages behind bytes `[offset, offset + len)` of `pages` (64 KiB
/// each), as runs of consecutive slices of one section: each run's first
/// slice and its length in pages. One look at the page table, which the
/// title's own mapping calls share with every DirectStorage worker. `None`
/// if a page is unknown or `pages` ends early.
fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    runs_after(pages, offset, len, victory_gpu::metal_wait_serial)
}

fn runs_after(
    pages: &[usize],
    offset: usize,
    len: usize,
    mut wait: impl FnMut(u64),
) -> Option<Vec<(Slice, usize)>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    let mut wait_serial = 0u64;
    let runs = {
        let physical = physical();
        let mut runs: Vec<(Slice, usize)> = Vec::new();
        for page in pages {
            let slice = physical.pages.get(page)?;
            if let Some(&s) = physical.unmapped_until.get(&slice.key(0)) {
                wait_serial = wait_serial.max(s);
            }
            match runs.last_mut() {
                Some((first, n))
                    if Arc::ptr_eq(&first.section, &slice.section)
                        && slice.index == first.index + *n =>
                {
                    *n += 1;
                }
                _ => runs.push((slice.clone(), 1)),
            }
        }
        runs
    };
    // The title can hand DirectStorage a list with an as-yet unknown
    // page. Leave every unmap token visible until the entire list resolves
    // and the GPU wait finishes. A failed lookup is retried from a fresh
    // list. Another worker or remap may need the same wait in the meantime.
    while wait_serial != 0 {
        let waited = wait_serial;
        wait(waited);
        wait_serial = 0;
        // Only the deferred case takes the table lock again. The runs pin
        // their sections even if the title returned these page numbers.
        let mut table = physical();
        for (slice, n) in &runs {
            for k in 0..*n {
                if let std::collections::hash_map::Entry::Occupied(entry) =
                    table.unmapped_until.entry(slice.key(k))
                {
                    let newer = *entry.get();
                    if newer <= waited {
                        entry.remove();
                    } else {
                        wait_serial = wait_serial.max(newer);
                    }
                }
            }
        }
    }
    if trail::on() {
        for (slice, n) in &runs {
            let source = READ_FROM.get();
            trail::note(Trail::ReadToPages, slice.place(), (n * PAGE) as u64, 0, source);
        }
    }
    Some(runs)
}

thread_local! {
    /// mac: the file and offset of the storage read this thread makes, for
    /// the crash trail ([`trail::source`]).
    pub(crate) static READ_FROM: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Copies `data` into physical pages, from `offset` bytes into the first,
/// whether or not they are mapped anywhere (DirectStorage destinations).
/// Through each section's whole view ([`View`]), one run of consecutive
/// pages at a time. False if a page is unknown or the host fails.
pub(crate) fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let (mut within, mut done) = (offset % PAGE, 0);
    for (slice, n) in &runs {
        let Some(mut view) = View::map(slice, *n) else {
            return false;
        };
        let k = (n * PAGE - within).min(data.len() - done);
        view.bytes()[within..within + k].copy_from_slice(&data[done..done + k]);
        (within, done) = (0, done + k);
    }
    // Where the pages show once written (see `PageWindow`).
    report_written(&shown_at(pages.get(offset / PAGE..(offset + data.len()).div_ceil(PAGE)).unwrap_or(&[])));
    true
}

/// Bytes `[offset, offset + len)` of physical pages, writable in place
/// until dropped: DirectStorage decodes into it instead of a buffer it
/// would then copy.
pub(crate) struct PageWindow {
    view: View,
    within: usize,
    len: usize,
    /// The pages (page numbers) the bytes reach: the title views showing
    /// them when the window is done are told. Looked up then, not when the
    /// window opens: a decode takes milliseconds, and the title may map a
    /// page at another address meanwhile (its GPU heap); a copy that took
    /// the page there before the bytes landed would never hear of them. An
    /// address that stops showing a page meanwhile was told by the unmap.
    pages: Vec<usize>,
}

impl Drop for PageWindow {
    fn drop(&mut self) {
        report_written(&shown_at(&self.pages));
    }
}

impl PageWindow {
    pub(crate) fn bytes(&mut self) -> &mut [u8] {
        let (within, len) = (self.within, self.len);
        &mut self.view.bytes()[within..within + len]
    }
}

/// A window on bytes `[offset, offset + len)` of `pages` when they are
/// consecutive pages of one allocation (how titles usually hand them out);
/// `None` otherwise (pages of several allocations, out of order, or
/// unknown, or a host failure), which `write_physical` then handles or
/// reports.
pub(crate) fn page_window(mut pages: Vec<usize>, offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(&pages, offset, len)?;
    let [(slice, n)] = runs.as_slice() else {
        return None;
    };
    // Keep the worker's private snapshot for Drop. DirectStorage gives
    // exactly the pages in reach, with offset inside the first. For wider
    // lists keep only the range already checked in runs.
    let first = offset / PAGE;
    let end = (offset + len).div_ceil(PAGE);
    if first != 0 {
        pages.copy_within(first..end, 0);
    }
    pages.truncate(end - first);
    Some(PageWindow {
        view: View::map(slice, *n)?,
        within: offset % PAGE,
        len,
        pages,
    })
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let _timed = victory_gpu::metal_title_mapping(false, pages.is_null(), n);
    map_pages(&mut physical(), address, n, pages)
}

/// [`XMemMapPhysicalPages`] with the page table held.
fn map_pages(
    physical: &mut Physical,
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    // mac: stage 2's counts (`VICTORY_ALIAS_PHYSICAL` set), else nothing.
    let counting = victory_gpu::physical_counts();
    if !pages.is_null() {
        // SAFETY: the title passes `n` page numbers.
        let pages = unsafe { std::slice::from_raw_parts(pages, n) };
        if pages.iter().zip((base..).step_by(PAGE)).all(|(page, at)| {
            physical
                .pages
                .get(page)
                .is_some_and(|slice| shows(physical, at, slice))
        }) {
            if counting {
                victory_gpu::physical_pages_changed([0, 0, 0, n]);
            }
            return address;
        }
    }
    // mac: what the call changes, read before it does (added once it has).
    let tally = counting.then(|| {
        if pages.is_null() {
            return [
                0,
                0,
                victory_gpu::physical_mapped_in(&physical.views, base, n),
                0,
            ];
        }
        // SAFETY: the title passes `n` page numbers.
        let pages = unsafe { std::slice::from_raw_parts(pages, n) };
        let to = |k: usize| physical.pages.get(&pages[k]).map(|s| s.key(0));
        victory_gpu::physical_tally_call(&physical.views, Slice::key, base, n, to)
    });
    let direct_overwrite = !pages.is_null()
        && in_direct_reservation(base, n * PAGE)
        && unsafe { std::slice::from_raw_parts(pages, n) }
            .iter()
            .all(|p| physical.pages.get(p).is_some_and(|s| s.section.metal.is_some()));
    unmap(physical, base, n * PAGE, !direct_overwrite);
    if pages.is_null() {
        if let Some(tally) = tally {
            victory_gpu::physical_pages_changed(tally);
        }
        return address;
    }
    // SAFETY: the title passes `n` page numbers.
    let pages = unsafe { std::slice::from_raw_parts(pages, n) };
    let mut i = 0;
    while i < n {
        let Some(first) = physical.pages.get(&pages[i]).cloned() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + pages[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(page, k)| {
                physical.pages.get(page).is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if !map(physical, base + i * PAGE, run * PAGE, first) {
            if direct_overwrite {
                // SAFETY: caller owns direct reservation `[base + i*PAGE, base + n*PAGE)`.
                unsafe { victory_gpu::metal_detach_view(base + i * PAGE, (n - i) * PAGE) };
            }
            return std::ptr::null_mut();
        }
        i += run;
    }
    if let Some(tally) = tally {
        victory_gpu::physical_pages_changed(tally);
    }
    address
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    let _timed = victory_gpu::metal_title_mapping(true, pages.is_null(), n);
    if n > 0 && trail::on() {
        // SAFETY: the title passes `n` addresses.
        trail::note(Trail::Scatter, unsafe { *addresses } as u64, n as u64, u32::from(pages.is_null()), 0);
    }
    if n > 1 && (victory_gpu::metal_release_together() || batch_asked()) {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (addresses, pages) = unsafe {
            (
                std::slice::from_raw_parts(addresses, n),
                (!pages.is_null()).then(|| std::slice::from_raw_parts(pages, n)),
            )
        };
        return BOOL::from(scatter_together(addresses, pages));
    }
    for i in 0..n {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (address, page) = unsafe {
            (
                *addresses.add(i),
                if pages.is_null() || *pages.add(i) == 0 {
                    std::ptr::null()
                } else {
                    pages.add(i)
                },
            )
        };
        if map_pages(&mut physical(), address, 1, page).is_null() {
            return 0;
        }
    }
    1
}

/// Pages of a scattered call mapped in one hold of the page table at most
/// ([`scatter_together`]): DirectStorage's workers need it in between.
const SCATTER_A_HOLD: usize = 32;

mod batch;
pub use batch::{batch_asked, map_alias_many};

/// mac (`VICTORY_RELEASE_TOGETHER=1`): [`XMemMapPhysicalPagesScatter`] with
/// the views it replaces let go of together ([`release_ahead`]), some pages
/// at a time; the pages are then mapped one by one as without it.
fn scatter_together(addresses: &[*mut c_void], pages: Option<&[usize]>) -> bool {
    scatter_portions(addresses, pages, batch::mode())
}

fn scatter_portions(addresses: &[*mut c_void], pages: Option<&[usize]>, mode: batch::Mode) -> bool {
    for first in (0..addresses.len()).step_by(SCATTER_A_HOLD) {
        let last = (first + SCATTER_A_HOLD).min(addresses.len());
        let page = |i: usize| pages.map(|p| &p[i]).filter(|&&p| p != 0);
        let mut physical = physical();
        if let Some(done) = batch::scatter(
            &mut physical,
            &addresses[first..last],
            pages.map(|p| &p[first..last]),
            mode,
        ) {
            if !done {
                return false;
            }
            continue;
        }
        // The views the pages of this hold replace: not those that show the
        // page asked for already, nor any for a page that is unknown (the
        // call fails there and leaves what is mapped).
        let mut hit: Vec<usize> = (first..last)
            .filter(|&i| match page(i) {
                Some(page) => physical
                    .pages
                    .get(page)
                    .is_some_and(|slice| !shows(&physical, addresses[i] as usize, slice)),
                None => true,
            })
            .filter_map(|i| {
                let (&at, (size, _)) = physical.views.range(..=addresses[i] as usize).next_back()?;
                (at + size > addresses[i] as usize).then_some(at)
            })
            .collect();
        hit.sort_unstable();
        hit.dedup();
        if hit.len() > 1 && (mode == batch::Mode::Off || victory_gpu::metal_release_together()) {
            release_ahead(&mut physical, &hit);
        }
        let mapped = (first..last).all(|i| {
            let page = page(i).map_or(std::ptr::null(), std::ptr::from_ref);
            !map_pages(&mut physical, addresses[i], 1, page).is_null()
        });
        restore_released(&mut physical);
        if !mapped {
            return false;
        }
    }
    true
}

/// Maps the physical pages shown at `[from, from + len)` at `to` as well,
/// in place of what `to` shows; `from` 0 unmaps. The GPU's page-mapping
/// copies (`victory_gpu`, queue `CopyPageMappingsBatchX`): the title
/// maps pages into a pool view, then has the GPU map them into its tiled
/// heap. Page by page; false if a source page is not mapped physical memory.
pub fn map_alias(to: u64, from: u64, len: u64) -> bool {
    let (to, from, len) = (to as usize, from as usize, len as usize);
    let _timed = victory_gpu::metal_title_mapping_copy(len.div_ceil(PAGE));
    if trail::on() {
        trail::note(Trail::GpuMapping, to as u64, len as u64, victory_gpu::metal_on_their_way(), from as u64);
        if to >> 30 < 64 {
            GPU_AREAS.fetch_or(1 << (to >> 30), Ordering::Relaxed);
        }
    }
    // mac: stage 2's counts (`VICTORY_ALIAS_PHYSICAL` set), else nothing.
    let counting = victory_gpu::physical_counts();
    let mut physical = physical();
    if from != 0
        && (0..len).step_by(PAGE).all(|k| {
            slice_at(&physical, from + k).is_some_and(|slice| shows(&physical, to + k, &slice))
        })
    {
        if counting {
            victory_gpu::physical_pages_changed([0, 0, 0, len.div_ceil(PAGE)]);
        }
        return true;
    }
    // mac: what the call changes, read before it does (added once it has).
    let tally = counting.then(|| {
        let n = len.div_ceil(PAGE);
        if from == 0 {
            return [
                0,
                0,
                victory_gpu::physical_mapped_in(&physical.views, to, n),
                0,
            ];
        }
        let source = |k: usize| key_at(&physical, from + k * PAGE);
        victory_gpu::physical_tally_call(&physical.views, Slice::key, to, n, source)
    });
    let mut source_runs: Vec<(usize, Slice)> = Vec::new();
    let mut direct_overwrite = false;
    if from != 0 {
        let mut all_valid = true;
        let mut all_metal = in_direct_reservation(to, len);
        for k in (0..len).step_by(PAGE) {
            let Some(slice) = slice_at(&physical, from + k) else {
                all_valid = false;
                all_metal = false;
                break;
            };
            if slice.section.metal.is_none() {
                all_metal = false;
            }
            if all_metal {
                match source_runs.last_mut() {
                    Some((run_len, first))
                        if Arc::ptr_eq(&first.section, &slice.section)
                            && slice.index == first.index + (*run_len / PAGE) =>
                    {
                        *run_len += PAGE;
                    }
                    _ => source_runs.push((PAGE, slice)),
                }
            } else {
                source_runs.push((PAGE, slice));
            }
        }
        direct_overwrite = all_valid && all_metal;
    }
    unmap(&mut physical, to, len, !direct_overwrite);
    if from != 0 {
        let mut off = 0;
        for (run_len, slice) in source_runs {
            if !map(&mut physical, to + off, run_len, slice) {
                if direct_overwrite {
                    // SAFETY: caller owns direct reservation `[to + off, to + len)`.
                    unsafe { victory_gpu::metal_detach_view(to + off, len - off) };
                }
                return false;
            }
            off += run_len;
        }
        if off < len {
            return false;
        }
    }
    if let Some(tally) = tally {
        victory_gpu::physical_pages_changed(tally);
    }
    true
}

/// mac: the key in `shown` of the page a title view shows at `at`, if any
/// (stage 2's counts: [`slice_at`] without its clone).
fn key_at(physical: &Physical, at: usize) -> Option<(usize, usize)> {
    physical
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, (size, _))| at < *base + size)
        .map(|(base, (_, s))| s.key((at - base) / PAGE))
}

/// The page a title view shows at `at`, if any.
fn slice_at(physical: &Physical, at: usize) -> Option<Slice> {
    physical
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, (size, _))| at < *base + size)
        .map(|(base, (_, s))| Slice {
            index: s.index + (at - base) / PAGE,
            section: s.section.clone(),
        })
}

/// Whether a title view shows `slice` at `at` already. Mapping it there
/// again would change nothing, and would cost an unmap and a map, which
/// under Wine each hold the process's one virtual-memory lock across a
/// wineserver request: every page fault and protection change on other
/// threads waits for them (#50).
fn shows(physical: &Physical, at: usize, slice: &Slice) -> bool {
    slice_at(physical, at).is_some_and(|s| s.key(0) == slice.key(0))
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in one placeholder.
fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    #[cfg(test)]
    tests::MAPS.with(|m| m.set(m.get() + 1));
    // Wait only if any of these exact physical pages was unmapped from a Metal
    // view whose GPU work has not yet finished.
    let mut wait_serial = 0u64;
    for k in 0..len / PAGE {
        if let Some(s) = physical.unmapped_until.remove(&slice.key(k)) {
            wait_serial = wait_serial.max(s);
        }
    }
    if wait_serial != 0 {
        victory_gpu::metal_wait_serial(wait_serial);
    }
    // mac: what a page's last owner left is as it was read (lab runs).
    if page_check::every().is_some() {
        let tell = if in_gpu_area(base) { page_check::gpu_shows } else { page_check::given };
        (0..len / PAGE).for_each(|k| tell(slice.key(k)));
    }
    // Direct-mapped Metal physical reservation: remap the shared MTLBuffer
    // slice directly into the committed VA range with zero wineserver IPC.
    if let Some(metal) = &slice.section.metal
        && in_direct_reservation(base, len)
    {
        // SAFETY: `[base, base + len)` lies inside a direct Metal reservation
        // owned by the title; `slice` keeps `metal` alive until unmapped.
        if !unsafe { metal.alias_view(base, slice.index * PAGE, len) } {
            tracing::warn!(
                address = format_args!("{base:#x}"),
                len,
                "direct Metal remap of XMem physical view failed"
            );
            return false;
        }
    } else {
        // SAFETY: splits the placeholder around the range (failing harmlessly
        // when the range is the whole placeholder), then maps the section
        // there; both act only on placeholders.
        let view = unsafe {
            VirtualFree(
                base as *mut c_void,
                len,
                MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
            );
            MapViewOfFile3(
                slice.section.handle,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        if view.Value as usize != base {
            tracing::warn!(
                address = format_args!("{base:#x}"),
                len,
                error = %std::io::Error::last_os_error(),
                "mapping physical pages failed (not a placeholder?)"
            );
            return false;
        }
        let mapped = commit(base, len);
        let mapped = mapped
            && slice
                .section
                .shared
                .as_ref()
                .is_none_or(|shared| view_on_heap(shared, base, slice.index, len))
            && slice.section.metal.as_ref().is_none_or(|metal| {
                // SAFETY: this live view is ours. The slice holds the section
                // (and its backing MetalPhysicalHeap) until the view is unmapped.
                let aliased = unsafe { metal.alias_view(base, slice.index * PAGE, len) };
                if !aliased {
                    tracing::warn!(
                        address = format_args!("{base:#x}"),
                        len,
                        "sharing the mapped XMem view with the Metal heap failed"
                    );
                }
                aliased
            });
        if !mapped {
            // SAFETY: the view just mapped, back to a placeholder.
            unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) };
            return false;
        }
    }
    trail::note(Trail::Map, base as u64, len as u64, 0, slice.place());
    // New contents, read-write: the GPU side's copies no longer guard it.
    victory_gpu::title_memory_remapped(base, len);
    // mac: stage 2's counts of pages at two or more addresses, if kept.
    let (counting, mut twice) = (victory_gpu::physical_counts(), [0; 2]);
    for k in 0..len / PAGE {
        let shown = physical.shown.entry(slice.key(k)).or_default();
        // Pages shown elsewhere already: guarded here too if they are there.
        victory_gpu::title_memory_aliased(base + k * PAGE, shown);
        shown.push(base + k * PAGE);
        if counting {
            let [d, e] = victory_gpu::physical_shown_delta(shown.len() - 1, shown.len());
            twice = [twice[0] + d, twice[1] + e];
        }
    }
    if counting {
        victory_gpu::physical_shown_changed(twice);
    }
    // mac: `VICTORY_PHYSICAL_RUNS` counts what refreshes copy from runs of a section's pages.
    if let Some(metal) = &slice.section.metal {
        let (handle, offset, gpu) = metal.slice(slice.index * PAGE);
        victory_gpu::physical_mapped_metal(
            base,
            len,
            handle,
            offset,
            gpu,
            Arc::as_ptr(&slice.section) as usize,
            slice.index,
        );
    } else {
        victory_gpu::physical_mapped(base, len, Arc::as_ptr(&slice.section) as usize, slice.index);
    }
    // mac: stage 2's GPU side (`=gpu`): the tiles the view's pages are.
    if victory_gpu::physical_gpu_mode() {
        let heap = slice
            .section
            .shared
            .as_ref()
            .and_then(victory_gpu::PhysicalHeap::id);
        victory_gpu::alias_physical_mapped(base, len, heap, slice.index as u32);
    }
    physical.views.insert(base, (len, slice));
    true
}

/// mac: points the title view `[base, base + len)`, just mapped from page
/// `index` of a heap-backed section, at the heap's pages
/// (`VICTORY_ALIAS_PHYSICAL=cpu`, VIctory-macOS #275), with one retry.
/// There is no safe fallback when both fail: the view left on the section's
/// file would show other bytes than the heap does at the pages' other
/// addresses and to DirectStorage. So the title's map fails, as #275's
/// does; the first failure also goes to `crashes.log`.
fn view_on_heap(shared: &victory_gpu::PhysicalHeap, base: usize, index: usize, len: usize) -> bool {
    #[cfg(test)]
    let refused = || tests::REFUSE_REMAPS.with(|n| n.replace(n.get().saturating_sub(1)) > 0);
    #[cfg(not(test))]
    let refused = || false;
    // SAFETY: this live view is ours. The slice will hold the backing heap
    // until the view is unmapped.
    let remap = || !refused() && unsafe { shared.alias_view(base, index * PAGE, len) };
    if remap() {
        return true;
    }
    let again = remap();
    victory_gpu::physical_view_remap_retried(!again);
    if !again {
        static FAILED: AtomicUsize = AtomicUsize::new(0);
        let text = format!(
            "VIctory: VICTORY_ALIAS_PHYSICAL: remapping a title view of physical pages onto its section's heap failed \
             twice (at {base:#x}, {len} bytes from page {index}); the title's XMemMapPhysicalPages or page-mapping \
             copy fails there, since a view left on the section's file would hold other bytes than the heap at the \
             pages' other addresses."
        );
        // The first ten in the log, the first in `crashes.log` too; all are
        // counted in the physical pages line.
        let n = FAILED.fetch_add(1, Ordering::Relaxed);
        if n < 10 {
            tracing::error!("{text}");
        }
        if n == 0 {
            victory_loader::log_crash(&text);
        }
    }
    again
}

/// Commits the section pages a view shows (once per page, whichever view).
fn commit(base: usize, len: usize) -> bool {
    if on_wine() {
        return true; // sections are committed whole there
    }
    // SAFETY: `[base, base + len)` is a view of a reserved section.
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        return true;
    }
    commit_refused(len, "physical pages", std::io::Error::last_os_error());
    false
}

/// Reports memory the host would not give: at the Windows commit limit to
/// `crashes.log`, since the title usually faults soon after on the null it
/// gets; otherwise as a warning.
fn commit_refused(len: usize, what: &str, error: std::io::Error) {
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        victory_loader::log_crash(&commit_limit_message(
            len,
            what,
            &error,
            system_commit().as_ref(),
        ));
    } else {
        tracing::warn!(len, %error, "committing {what} failed");
    }
}

/// Reports to `crashes.log` that the host allocator refused `len_bytes` of
/// APU heap memory. There is no Windows error code to give: `std::alloc`
/// allocates with `HeapAlloc`, which does not set one when it fails.
pub(crate) fn report_allocator_refusal(len_bytes: usize) {
    victory_loader::log_crash(&allocator_refusal_message(
        len_bytes,
        system_commit().as_ref(),
    ));
}

/// The system commit, if Windows reports it.
fn system_commit() -> Option<PERFORMANCE_INFORMATION> {
    let mut info = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    // SAFETY: the buffer and size describe a writable PERFORMANCE_INFORMATION.
    (unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0).then_some(info)
}

fn commit_limit_message(
    len: usize,
    what: &str,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    refusal_message(
        format_args!(
            "Windows commit limit reached while committing {len} bytes of {what}: {error}"
        ),
        info,
    )
}

fn allocator_refusal_message(len_bytes: usize, info: Option<&PERFORMANCE_INFORMATION>) -> String {
    refusal_message(
        format_args!("the host allocator refused {len_bytes} bytes of APU heap memory"),
        info,
    )
}

/// What the host refused, then the system commit and what the user can do.
fn refusal_message(
    refusal: std::fmt::Arguments<'_>,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!("VIctory: {refusal}.\n");
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

/// mac (`VICTORY_RELEASE_TOGETHER=1`): the Metal side lets go of all of the
/// views at `hit` (addresses in `views`) in as few takes of its lock as it
/// can, ahead of their unmapping, which finds their serials in `released`.
///
/// Why: a title call that maps pages anew replaces a view a page, and each
/// view's release waited for its own turn at that lock behind the heap sync
/// (frame 4830 of the run of 21 Dec 2026: 64 releases waited 68 ms of a
/// 107 ms frame). The order the pages need is kept: a view is let go of
/// before its pages are detached or shown elsewhere, and the caller holds
/// `physical` from here until they are, so nothing maps them in between.
fn release_ahead(physical: &mut Physical, hit: &[usize]) {
    let views: Vec<(usize, usize)> = hit
        .iter()
        .filter(|at| !physical.released.contains_key(at))
        .filter_map(|at| physical.views.get(at).map(|(size, slice)| (*at, *size, slice)))
        .filter(|(_, _, slice)| slice.section.metal.is_some())
        .map(|(at, size, _)| (at, size))
        .collect();
    let serials = victory_gpu::metal_memory_unmapping_physical_all(&views);
    physical
        .released
        .extend(views.iter().map(|&(at, _)| at).zip(serials));
}

/// Views let go of by [`release_ahead`] whose unmapping never came (a map
/// failed on the way): the Metal side is told of them again, as they are.
fn restore_released(physical: &mut Physical) {
    for (at, _) in std::mem::take(&mut physical.released) {
        let Some((size, slice)) = physical.views.get(&at) else {
            continue;
        };
        let Some(metal) = &slice.section.metal else {
            continue;
        };
        let (handle, offset, gpu) = metal.slice(slice.index * PAGE);
        let section = Arc::as_ptr(&slice.section) as usize;
        victory_gpu::physical_mapped_metal(at, *size, handle, offset, gpu, section, slice.index);
    }
}

/// Returns `[base, base + len)` to placeholders; views reaching past it
/// are mapped again outside it.
fn unmap(physical: &mut Physical, base: usize, len: usize, detach: bool) {
    // No bytes: no view to return. The search below would still find the
    // view holding `base` and cut it in two there, and its range of views
    // starting inside would run backwards (which `BTreeMap` panics on).
    if len == 0 {
        return;
    }
    let end = base + len;
    // Views do not overlap: the one holding `base`, then those starting
    // inside (the GPU's page mappings make one view per page).
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(physical.views.range(base + 1..end).map(|(at, _)| *at))
        .collect();
    if hit.len() > 1 && victory_gpu::metal_release_together() {
        release_ahead(physical, &hit);
    }
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        trail::note(Trail::Unmap, at as u64, size as u64, u32::from(detach), slice.place());
        let released = physical.released.remove(&at);
        if let Some(metal) = &slice.section.metal
            && in_direct_reservation(at, size)
        {
            let lo = at.max(base);
            let hi = (at + size).min(end);
            let wait_serial = released
                .unwrap_or_else(|| victory_gpu::metal_memory_unmapping_physical(at, size));
            victory_gpu::physical_unmapped(at);
            let (counting, mut twice) = (victory_gpu::physical_counts(), [0; 2]);
            for page in (lo..hi).step_by(PAGE) {
                let k = (page - at) / PAGE;
                let key = slice.key(k);
                if let Some(serial) = wait_serial {
                    physical
                        .unmapped_until
                        .entry(key)
                        .and_modify(|s| *s = (*s).max(serial))
                        .or_insert(serial);
                }
                if let Some(addresses) = physical.shown.get_mut(&key) {
                    let before = addresses.len();
                    addresses.retain(|&a| a != page);
                    if counting {
                        let [d, e] = victory_gpu::physical_shown_delta(before, addresses.len());
                        twice = [twice[0] + d, twice[1] + e];
                    }
                    if addresses.is_empty() {
                        physical.shown.remove(&key);
                    }
                }
            }
            if counting {
                victory_gpu::physical_shown_changed(twice);
            }
            victory_gpu::title_memory_remapped(lo, hi - lo);
            if detach {
                // SAFETY: `[lo, hi)` is inside a direct Metal reservation owned by the title.
                unsafe { victory_gpu::metal_detach_view(lo, hi - lo) };
            }
            // Untouched remnants stay mapped in hardware; restore their metadata only.
            if at < lo {
                let left_len = lo - at;
                let (handle, offset, gpu) = metal.slice(slice.index * PAGE);
                victory_gpu::physical_mapped_metal(
                    at,
                    left_len,
                    handle,
                    offset,
                    gpu,
                    Arc::as_ptr(&slice.section) as usize,
                    slice.index,
                );
                physical.views.insert(at, (left_len, slice.clone()));
            }
            if hi < at + size {
                let right_len = at + size - hi;
                let right_index = slice.index + (hi - at) / PAGE;
                let (handle, offset, gpu) = metal.slice(right_index * PAGE);
                victory_gpu::physical_mapped_metal(
                    hi,
                    right_len,
                    handle,
                    offset,
                    gpu,
                    Arc::as_ptr(&slice.section) as usize,
                    right_index,
                );
                physical.views.insert(
                    hi,
                    (
                        right_len,
                        Slice {
                            index: right_index,
                            section: slice.section.clone(),
                        },
                    ),
                );
            }
            continue;
        }
        let wait_serial = if slice.section.metal.is_some() {
            released.unwrap_or_else(|| victory_gpu::metal_memory_unmapping_physical(at, size))
        } else {
            victory_gpu::metal_memory_unmapping(at, size);
            None
        };
        victory_gpu::physical_unmapped(at);
        // mac: stage 2's GPU side (`=gpu`); the remnants are mapped again below.
        if victory_gpu::physical_gpu_mode() {
            victory_gpu::alias_physical_unmapped(at, size);
        }
        // mac: stage 2's counts of pages at two or more addresses, if kept.
        let (counting, mut twice) = (victory_gpu::physical_counts(), [0; 2]);
        for k in 0..size / PAGE {
            let key = slice.key(k);
            let page = at + k * PAGE;
            if let Some(serial) = wait_serial
                && page >= base
                && page < end
            {
                physical
                    .unmapped_until
                    .entry(key)
                    .and_modify(|s| *s = (*s).max(serial))
                    .or_insert(serial);
            }
            if let Some(addresses) = physical.shown.get_mut(&key) {
                let before = addresses.len();
                addresses.retain(|&a| a != page);
                if counting {
                    let [d, e] = victory_gpu::physical_shown_delta(before, addresses.len());
                    twice = [twice[0] + d, twice[1] + e];
                }
                if addresses.is_empty() {
                    physical.shown.remove(&key);
                }
            }
        }
        if counting {
            victory_gpu::physical_shown_changed(twice);
        }
        victory_gpu::title_memory_remapped(at, size);
        // SAFETY: a view we mapped; it becomes a placeholder again.
        unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if at < base {
            map(physical, at, base - at, slice.clone());
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            map(physical, end, at + size - end, Slice { index, ..slice });
        }
    }
}

/// The oldest layout we know; newer titles pass other flag values (such as
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// The title's budget and what it is told it uses ([`told_used`]: by
/// default our process's `PagefileUsage`, which this Wine gives as the
/// process's whole virtual size, reservations and all: 41 GiB for a bare
/// test process, 105 after reserving 64 GiB, unchanged by commits and
/// touches; so the title has been told its memory is many times over its
/// limit). No tools memory: a retail console.
// shortcut: all fields are filled whatever the flags ask for, and use is
// not split by bandwidth class (GPU-optimal use reads 0); track
// allocations per class if a title budgets from that field.
pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let (commit, resident) = our_memory();
    let (used, limit) = (told_used(commit, resident, told_rule()), title_limit());
    let stats = WorkingSet {
        title_limit: limit,
        title_used: used,
        gpu_optimal_limit: victory_gpu::console::current().title_memory().0,
        ..Default::default()
    };
    // SAFETY: checked non-null; the title passes room for the structure.
    unsafe { out.write(stats) };
    told::note(told::WORKING_SET, [commit as u64, used as u64, limit as u64, resident as u64]);
    1
}

/// Our process's `PagefileUsage` (this Wine: its virtual size) and
/// `WorkingSetSize` (resident: the title's memory and ours, the translator,
/// the mirrors, what of Metal's the process holds).
fn our_memory() -> (usize, usize) {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (counters.PagefileUsage, counters.WorkingSetSize)
}

/// The title's budget: its console's title memory, less what it handed to the system.
fn title_limit() -> usize {
    let (gpu_optimal, standard) = victory_gpu::console::current().title_memory();
    gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed)
}

/// mac: `VICTORY_XMEM_TITLE_USED=<MiB>[,<cap MiB>]` (off by default): the
/// title is told it uses `<MiB>`; and its whole limit once our process's
/// resident memory is over the cap (14,336 MiB unless given), so that a
/// title told it has room does not take us over what the Mac gives (16 GiB
/// at the peak, code 8): the guard goes by what the process holds, not by
/// what the title is told. As (told, cap) in bytes.
///
/// Why a set figure: `PagefileUsage` is the virtual size here (see
/// [`XMemGetWorkingSetStatistics`]), nothing to take an offset from; the
/// resident size is the title's and ours together (the translator's
/// tables, the mirrors), with no steady share of ours to take off; and the
/// title's own commit goes through XMemAlloc, its VirtualAlloc, physical
/// pages, placeholders and views, none counted apart (a count that misses
/// a path tells it less than it uses, with no bound). A set figure under
/// the limit says "room, but not much"; the cap answers for the real
/// memory. Both sizes are in the "xmem title memory" line to set it by.
fn told_rule() -> Option<(usize, usize)> {
    static RULE: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    *RULE.get_or_init(|| {
        let value = std::env::var("VICTORY_XMEM_TITLE_USED").ok()?;
        let rule = parse_told_rule(&value);
        match rule {
            Some((offset, cap)) => tracing::info!(
                offset_mib = offset >> 20,
                cap_mib = cap >> 20,
                "VICTORY_XMEM_TITLE_USED: the title is told it uses our commit less the offset, all of it over the cap"
            ),
            None => tracing::warn!(value, "VICTORY_XMEM_TITLE_USED: not <MiB>[,<cap MiB>]: off"),
        }
        rule
    })
}

fn parse_told_rule(value: &str) -> Option<(usize, usize)> {
    let mut parts = value.split(',').map(str::trim);
    let told: usize = parts.next()?.parse().ok()?;
    let cap: usize = match parts.next() {
        Some(cap) => cap.parse().ok()?,
        None => 14_336,
    };
    (told > 0 && parts.next().is_none()).then_some((told << 20, cap << 20))
}

/// What the title is told it uses ([`told_rule`]): without the switch our
/// `PagefileUsage` (`commit`) as before; with it the set figure, or the
/// whole limit (at least) once our resident size is over the cap.
fn told_used(commit: usize, resident: usize, rule: Option<(usize, usize)>) -> usize {
    match rule {
        None => commit,
        Some((told, cap)) if resident <= cap => told,
        Some(_) => title_limit().max(commit.min(resident)),
    }
}

/// mac: `VICTORY_XMEM_CONSOLE_STATUS=1` (off by default): the title's
/// `GlobalMemoryStatusEx` gives the console's memory, not the Mac's: its
/// total ([`victory_gpu::console::Console::total_memory`]) as physical and
/// page file, and as available the title's budget less what it is told it
/// uses ([`told_used`], as `XMemGetWorkingSetStatistics` tells it). Without
/// it the host's answer (Wine's: the Mac's 32 GiB, a few GiB available
/// under load) goes to the title as it is.
fn console_status() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_XMEM_CONSOLE_STATUS").is_ok_and(|v| v == "1"))
}

/// The title's `GlobalMemoryStatusEx` ([`console_status`]).
extern "system" fn title_global_memory_status(status: *mut MEMORYSTATUSEX) -> BOOL {
    // SAFETY: the title's own argument (the host checks it and its length).
    let ok = unsafe { GlobalMemoryStatusEx(status) };
    if ok == 0 {
        return ok;
    }
    // SAFETY: the host filled it.
    let s = unsafe { &mut *status };
    if console_status() {
        let total = victory_gpu::console::current().total_memory() as u64;
        let (commit, resident) = our_memory();
        let used = told_used(commit, resident, told_rule()) as u64;
        let avail = (title_limit() as u64).saturating_sub(used).min(total);
        s.ullTotalPhys = total;
        s.ullAvailPhys = avail;
        s.ullTotalPageFile = total;
        s.ullAvailPageFile = avail;
        s.dwMemoryLoad = ((total - avail) * 100 / total) as u32;
    }
    told::note(told::STATUS, [s.ullTotalPhys, s.ullAvailPhys, u64::from(s.dwMemoryLoad), 0]);
    ok
}

/// [`title_global_memory_status`] for the title's imports of `GlobalMemoryStatusEx`.
pub(crate) fn memory_status_module() -> HleModule {
    HleModule {
        name: "xmem-memory-status",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-sysinfo-*"],
        exports: vec![crate::HleExport {
            name: "GlobalMemoryStatusEx",
            address: title_global_memory_status as *const () as usize,
        }],
    }
}

/// mac: what the title is told of memory, one line at most every 5 s
/// ("xmem title memory"): calls of each since the last line, the last
/// answer, and where the first call came from.
mod told {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};

    pub(super) const WORKING_SET: usize = 0;
    pub(super) const STATUS: usize = 1;
    static CALLS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// The last answer: our PagefileUsage, told used, limit, resident; total, available, load.
    static LAST: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];
    static FIRST: [OnceLock<String>; 2] = [const { OnceLock::new() }; 2];

    /// The return addresses above this, as `module+rva`: ours first (how many
    /// of them inlining leaves is the build's), then the title's.
    fn callers() -> String {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
        let mut frames = [std::ptr::null_mut(); 6];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
        let names: Vec<_> = frames[..usize::from(n)].iter().map(|&f| victory_loader::locate(f as usize)).collect();
        names.join(" < ")
    }

    pub(super) fn note(which: usize, answer: [u64; 4]) {
        CALLS[which].fetch_add(1, Relaxed);
        for (to, v) in LAST[which].iter().zip(answer) {
            to.store(v, Relaxed);
        }
        FIRST[which].get_or_init(callers);
        static AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        let Ok(mut at) = AT.try_lock() else { return };
        if at.is_some_and(|t| t.elapsed().as_secs() < 5) {
            return;
        }
        let secs = at.map_or(5.0, |t| t.elapsed().as_secs_f64());
        *at = Some(std::time::Instant::now());
        drop(at);
        let mib = |v: &AtomicU64| v.load(Relaxed) as f64 / 1048576.0;
        let [ws, st] = [&CALLS[0], &CALLS[1]].map(|c| c.swap(0, Relaxed) as f64 / secs);
        let rule = super::told_rule().map_or("off".to_owned(), |(t, c)| format!("{} MiB, cap {} MiB resident", t >> 20, c >> 20));
        tracing::info!(
            "xmem title memory: XMemGetWorkingSetStatistics {ws:.1}/s, our PagefileUsage (virtual size here) {:.0} MiB, resident {:.0} MiB, \
             told used {:.0} MiB of limit {:.0} MiB \
             (VICTORY_XMEM_TITLE_USED {rule}); GlobalMemoryStatusEx {st:.1}/s, told total {:.0} MiB, available {:.0} MiB, load {}% \
             ({}, VICTORY_XMEM_CONSOLE_STATUS); first called from: working set {}, status {}",
            mib(&LAST[0][0]),
            mib(&LAST[0][3]),
            mib(&LAST[0][1]),
            mib(&LAST[0][2]),
            mib(&LAST[1][0]),
            mib(&LAST[1][1]),
            LAST[1][2].load(Relaxed),
            if super::console_status() { "the console's" } else { "the host's" },
            FIRST[0].get().map_or("-", String::as_str),
            FIRST[1].get().map_or("-", String::as_str),
        );
    }
}

/// Hands title memory (standard, in 2 MiB pages) to the system. The other
/// transfers involve tools memory, which a retail console has none of.
pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::info!(kind, size, "XMemTransferMemory");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = victory_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

/// Hooks the title's `VirtualFree` so Metal unwraps any GPU buffer covering
/// the allocation before the OS frees or recycles the address range.
extern "system" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
    trail::note(Trail::Free, address as u64, size as u64, 0, u64::from(kind));
    // mac (`VICTORY_XMEM_RESERVATIONS`): the entry taken out below, for a release the system refuses.
    let mut taken: Option<(&RwLock<BTreeMap<usize, usize>>, usize)> = None;
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) != 0 {
        if in_direct_reservation(address as usize, size.max(1)) {
            return 1;
        }
    } else {
        if kind & MEM_RELEASE != 0 && size == 0 {
            let res_len = DIRECT_RESERVATIONS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(address as usize))
                .map(|&end| end.saturating_sub(address as usize));
            if let Some(res_len) = res_len {
                // A batched remap must never see a direct reservation after
                // its final unmap. Remove it in the same table hold.
                let mut table = physical();
                unmap(&mut table, address as usize, res_len, false);
                let _ = take_direct_reservation(address as usize);
                drop(table);
                victory_gpu::metal_physical_released(address as usize);
                note_release(RELEASE_DIRECT, 0);
                taken = Some((&DIRECT_RESERVATIONS, (address as usize).saturating_add(res_len)));
            } else if let Some(end) = PLACEHOLDER_RESERVATIONS
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&(address as usize))
            {
                taken = Some((&PLACEHOLDER_RESERVATIONS, end));
                // mac: views still in a placeholder reservation the title lets go.
                let at = address as usize;
                let mut physical = physical();
                let views = physical.views.range(at..end).count();
                if views > 0 && unmap_placeholder_on_free() {
                    unmap(&mut physical, at, end - at, false);
                }
                drop(physical);
                note_release(RELEASE_PLACEHOLDER, views);
            } else {
                note_release(RELEASE_OTHER, 0);
            }
        }
        let len = if kind & MEM_RELEASE != 0 { 0 } else { size };
        victory_gpu::metal_memory_unmapping(address as usize, len);
    }
    // SAFETY: the title's own arguments.
    let released = unsafe { VirtualFree(address, size, kind) };
    if released == 0
        && let Some((list, end)) = taken
    {
        // SAFETY: this thread's own value, which the title may ask for next.
        let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if reservations_followed()
            && still_reserved(list, address as usize, end)
            && std::ptr::eq(list, &DIRECT_RESERVATIONS)
        {
            victory_gpu::metal_physical_reserved(address as usize, end - address as usize);
        }
        // SAFETY: as above.
        unsafe { windows_sys::Win32::Foundation::SetLastError(error) };
    }
    released
}

/// [`title_virtual_free`] for the title's imports of `VirtualFree`.
pub(crate) fn virtual_free_module() -> HleModule {
    HleModule {
        name: "xmem-virtual-free",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"],
        exports: vec![crate::HleExport {
            name: "VirtualFree",
            address: title_virtual_free as *const () as usize,
        }],
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll"],
        exports: vec![
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// `VICTORY_XMEM_RESERVATIONS` for this thread's calls, in place of the process's.
        pub(super) static FOLLOWED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn a_new_reservation_takes_only_its_own_range_out_of_the_list() {
        let list = || BTreeMap::from([(1, 2), (2, 5), (5, 6), (6, 9), (9, 10)]);
        let after = |from, to| {
            let mut l = list();
            let touched = forget_reserved(&mut l, from, to).len();
            (touched, l.into_iter().collect::<Vec<_>>())
        };
        assert_eq!(after(3, 8), (3, vec![(1, 2), (2, 3), (8, 9), (9, 10)]));
        assert_eq!(after(3, 4), (1, vec![(1, 2), (2, 3), (4, 5), (5, 6), (6, 9), (9, 10)]), "both ends of one stay");
        assert_eq!(after(2, 5), (1, vec![(1, 2), (5, 6), (6, 9), (9, 10)]), "neighbours that touch it stay");
        assert_eq!(after(10, 20), (0, list().into_iter().collect()));
        assert_eq!(after(0, 20), (5, vec![]));
    }

    /// An entry of a reservation that is gone lies inside a new one: pages of the new one are taken for no direct
    /// reservation's until it is dropped. (Addresses no host gives: above the title's and the host's.)
    #[test]
    fn an_old_entry_does_not_hide_the_new_reservation() {
        const AT: usize = 0x7FF0_0000_0000_0000;
        let listed = |at: usize, pages: usize| DIRECT_RESERVATIONS.write().unwrap().insert(at, at + pages * PAGE);
        listed(AT + 2 * PAGE, 1);
        listed(AT, 8);
        assert!(!in_direct_reservation(AT + 4 * PAGE, PAGE), "the nearest start below is the old entry's");
        DIRECT_RESERVATIONS.write().unwrap().remove(&AT);
        forget_gone(AT, 8 * PAGE);
        listed(AT, 8);
        assert!(in_direct_reservation(AT + 4 * PAGE, PAGE) && in_direct_reservation(AT, 8 * PAGE));
        assert_eq!(take_direct_reservation(AT), Some(8 * PAGE));
        assert!(!in_direct_reservation(AT + 2 * PAGE, PAGE));
    }

    /// A plain reservation at an address the title names is a new one too; a commit in it is not.
    #[test]
    fn a_plain_reservation_at_a_named_address_drops_the_old_entry() {
        let listed = |at: usize| PLACEHOLDER_RESERVATIONS.read().unwrap().get(&at).copied();
        let title = |at: usize, kind| XMemVirtualAlloc(at as *mut c_void, 2 * PAGE, kind, 0, PAGE_READWRITE);
        for (followed, stays) in [(false, true), (true, false)] {
            FOLLOWED.with(|f| f.set(Some(followed)));
            // (Another test may take the freed addresses first: then others.)
            let at = (0..16)
                .find_map(|_| {
                    // SAFETY: a reservation of the test's own, released at once.
                    let free = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_NOACCESS) };
                    assert!(!free.is_null());
                    // SAFETY: as above.
                    assert_ne!(unsafe { VirtualFree(free, 0, MEM_RELEASE) }, 0);
                    let at = free as usize;
                    PLACEHOLDER_RESERVATIONS.write().unwrap().insert(at, at + PAGE);
                    let given = title(at, MEM_RESERVE) as usize == at;
                    if !given {
                        PLACEHOLDER_RESERVATIONS.write().unwrap().remove(&at);
                    }
                    given.then_some(at)
                })
                .expect("an address given again");
            assert_eq!(listed(at).is_some(), stays, "{followed}");
            PLACEHOLDER_RESERVATIONS.write().unwrap().insert(at, at + PAGE);
            assert_eq!(title(at, MEM_COMMIT) as usize, at);
            assert_eq!(listed(at), Some(at + PAGE), "a commit is no new reservation");
            PLACEHOLDER_RESERVATIONS.write().unwrap().remove(&at);
            // SAFETY: the reservation above.
            assert_ne!(unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) }, 0);
        }
        FOLLOWED.with(|f| f.set(None));
    }

    /// An entry comes back only where nothing else of its addresses is listed.
    #[test]
    fn an_entry_comes_back_only_to_an_empty_place() {
        for (others, comes) in [
            (vec![], true),
            (vec![(1, 4), (8, 9)], true),
            (vec![(4, 20)], false),
            (vec![(6, 7)], false),
            (vec![(1, 5)], false),
            (vec![(7, 12)], false),
        ] {
            let list = RwLock::new(BTreeMap::from_iter(others.iter().copied()));
            assert_eq!(still_reserved(&list, 4, 8), comes, "{others:?}");
            let mut after = BTreeMap::from_iter(others.iter().copied());
            if comes {
                after.insert(4, 8);
            }
            assert_eq!(*list.read().unwrap(), after, "{others:?}");
        }
    }

    /// The system refuses to release an address that begins no reservation: the entry stays with the switch, and goes
    /// without it, as before.
    #[test]
    fn a_reservation_that_is_not_released_stays_listed() {
        // SAFETY: a reservation of the test's own, released below.
        let own = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!own.is_null());
        let (at, end) = (own as usize + PAGE, own as usize + 2 * PAGE);
        let listed = || PLACEHOLDER_RESERVATIONS.read().unwrap().get(&at).copied();
        for (followed, stays) in [(false, None), (true, Some(end))] {
            FOLLOWED.with(|f| f.set(Some(followed)));
            PLACEHOLDER_RESERVATIONS.write().unwrap().insert(at, end);
            assert_eq!(title_virtual_free(at as *mut c_void, 0, MEM_RELEASE), 0);
            assert_eq!(listed(), stays, "{followed}");
        }
        PLACEHOLDER_RESERVATIONS.write().unwrap().remove(&at);
        FOLLOWED.with(|f| f.set(None));
        // SAFETY: the reservation above.
        assert_ne!(unsafe { VirtualFree(own, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn page_numbers_freed_are_given_again_past_the_title_s_21_bits() {
        let mut table = Physical {
            next_page: PAGE_LIMIT - 2 * FRAMES,
            ..Default::default()
        };
        // The last numbers that fit, as before.
        assert_eq!(table.take(2), Some(PAGE_LIMIT - 2 * FRAMES));
        assert_eq!(table.next_page, PAGE_LIMIT);
        // Then the lowest free run, still packed into 21 bits.
        assert_eq!(table.take(3), Some(FIRST_PAGE));
        assert_eq!(table.take(usize::MAX), None);
        let f = |k: usize| FIRST_PAGE + k * FRAMES;
        assert_eq!(free_run([f(0), f(1), f(3)], FRAMES), Some(f(2)));
        assert_eq!(free_run([f(0), f(1), f(3)], 2 * FRAMES), Some(f(4)));
        assert_eq!(free_run([], PAGE_LIMIT - FIRST_PAGE), Some(FIRST_PAGE));
        assert_eq!(free_run([f(0)], PAGE_LIMIT - FIRST_PAGE), None);
        assert_eq!(free_run([], PAGE_LIMIT - FIRST_PAGE + FRAMES), None);
        let p = free_run([PAGE_LIMIT - FRAMES], FRAMES).unwrap();
        assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
    }

    /// The free runs kept as pages are given and freed give the same
    /// numbers as sorting every live one each time (`free_run`).
    #[test]
    fn kept_free_runs_give_what_sorting_the_live_numbers_gave() {
        let f = |k: usize| FIRST_PAGE + k * FRAMES;
        let mut runs = free_runs([f(0), f(1), f(3)]);
        assert_eq!(runs.iter().next(), Some((&f(2), &f(3))));
        assert_eq!(take_run(&mut runs.clone(), FRAMES), Some(f(2)));
        assert_eq!(take_run(&mut runs, 2 * FRAMES), Some(f(4)));
        free_number(&mut runs, f(3));
        free_number(&mut runs, f(3)); // twice: no change
        free_number(&mut runs, f(1));
        assert_eq!(runs.iter().next(), Some((&f(1), &f(4))));
        assert_eq!(
            free_runs([]).into_iter().collect::<Vec<_>>(),
            [(FIRST_PAGE, PAGE_LIMIT)]
        );

        // Numbers given and freed at random once they are given again.
        let mut table = Physical {
            next_page: PAGE_LIMIT,
            ..Default::default()
        };
        let mut live: Vec<usize> = Vec::new();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % m) as usize
        };
        // The low numbers mostly in use, so runs there are short and
        // scattered; one long run after them.
        for k in 0..20_000 {
            if k % 7 != 3 {
                table.pages.insert(f(k), dummy_slice());
                live.push(f(k));
            }
        }
        for round in 0..4000 {
            if round % 3 != 2 && !live.is_empty() {
                let number = live.swap_remove(next(live.len() as u64));
                table.free(number);
                // An unknown number freed changes nothing.
                table.free(PAGE_LIMIT + FRAMES);
            } else {
                let n = 1 + next(12);
                let mut used: Vec<usize> = table.pages.keys().copied().collect();
                used.sort_unstable();
                let want = free_run(used, n * FRAMES);
                assert_eq!(table.take(n), want, "round {round}, {n} pages");
                for k in 0..want.map_or(0, |_| n) {
                    let number = want.unwrap() + k * FRAMES;
                    table.pages.insert(number, dummy_slice());
                    live.push(number);
                }
            }
        }
    }

    /// Once the free runs are built they hold the top too: the bump and the
    /// runs once named the same numbers near [`PAGE_LIMIT`] twice.
    #[test]
    fn the_top_is_given_once_when_the_free_runs_hold_it() {
        let f = |k: usize| FIRST_PAGE + k * FRAMES;
        let total = (PAGE_LIMIT - FIRST_PAGE) / FRAMES;
        let mut table = Physical {
            next_page: PAGE_LIMIT - 2 * FRAMES,
            ..Default::default()
        };
        // Pages in use at the bottom; the runs are what is left of the rest.
        let mut given = vec![false; total];
        for k in 0..1024 {
            table.pages.insert(f(k), dummy_slice());
            given[k] = true;
        }
        // Every number given, marked: none may come out twice.
        let mut give = |table: &mut Physical, n: usize| {
            let Some(first) = table.take(n) else { return };
            for k in 0..n {
                let number = first + k * FRAMES;
                let index = (number - FIRST_PAGE) / FRAMES;
                assert!(!given[index], "page number {number:#x} given twice");
                given[index] = true;
            }
        };
        give(&mut table, 3); // builds the runs
        give(&mut table, 2); // the last two that fit the title's 21 bits
        give(&mut table, total - 1024 - 5); // the rest of the runs
        give(&mut table, 2); // at the top, where the old code gave them again
        assert!(given.iter().all(|&given| given));
    }

    /// A slice of no section, for tests that only count page numbers.
    fn dummy_slice() -> Slice {
        // Never dropped: no handle is closed.
        static NONE: LazyLock<Arc<Section>> = LazyLock::new(|| {
            Arc::new(Section {
                handle: std::ptr::null_mut(),
                size: 0,
                shared: None,
                metal: None,
                whole: OnceLock::new(),
            })
        });
        Slice {
            section: Arc::clone(&NONE),
            index: 0,
        }
    }

    fn query(address: *const c_void) -> BasicInformation {
        // SAFETY: plain data; zero is a valid value.
        let mut info: BasicInformation = unsafe { std::mem::zeroed() };
        // SAFETY: a pseudo handle needs no closing.
        let process = unsafe { GetCurrentProcess() };
        assert_eq!(XMemVirtualQuery(process, address, &mut info), 1);
        info
    }

    #[test]
    fn alloc_honours_alignment_and_frees() {
        for (field, align) in [(0, 16), (4, 16), (0xc, 4096), (0x10, 64 * 1024)] {
            let attributes = field << ALIGNMENT_SHIFT | 1 << 29; // a graphics type
            let p = XMemAlloc(100, attributes);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            // SAFETY: 100 bytes were allocated.
            unsafe { p.cast::<u8>().write_bytes(0xab, 100) };
            XMemFree(p, attributes);
        }
        let p = XMemAlloc(4096, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        XMemFree(p, ALLOC_32BIT);
    }

    #[test]
    fn virtual_alloc_meets_console_constraints() {
        const GPU_READ_WRITE: u32 = 0x2000;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            PAGES_2M | MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | 7 << 12, // 40-bit addresses
            PAGE_READWRITE | GPU_READ_WRITE,
        );
        assert!(!p.is_null());
        assert_eq!(p as usize % (2 * MIB), 0);
        assert!((p as usize) < 1 << 40);
        let info = query(p);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert_eq!(info.host.Protect, PAGE_READWRITE);
        assert_eq!(info.flags & GRAPHICS, GRAPHICS);
        // Write-watched, for the GPU side's copies.
        let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
        // SAFETY: room for `count` addresses.
        let watched = unsafe {
            windows_sys::Win32::System::Memory::GetWriteWatch(
                0,
                p,
                4 * MIB,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        // Not under Rosetta (`victory_gpu::fault_tracking`).
        assert_eq!(watched == 0, victory_gpu::fault_tracking());
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        assert_eq!(query(p).flags, 0);
        // No address field: above the 32-bit range and below 2^40, where
        // the console keeps it.
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            16 << 30,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null() && (p as usize) >= 1 << 32, "{p:p}");
        assert!((p as usize) + (16 << 30) <= 1 << 40, "{p:p}");
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn transfers_shrink_the_title_budget() {
        let mut before = WorkingSet::default();
        assert_eq!(XMemGetWorkingSetStatistics(0x2000_0001, &mut before), 1);
        assert!(before.title_used > 0);
        assert_eq!(XMemTransferMemory(0, 128 * MIB - 1), 1);
        assert_eq!(XMemTransferMemory(2, MIB), 0, "no tools memory");
        let standard = victory_gpu::console::current().title_memory().1;
        assert_eq!(XMemTransferMemory(0, standard), 0, "over budget");
        let mut after = WorkingSet::default();
        XMemGetWorkingSetStatistics(0x2000_0001, &mut after);
        assert_eq!(before.title_limit - after.title_limit, 128 * MIB);
    }

    #[test]
    fn the_title_is_told_the_set_figure_and_its_whole_limit_over_the_cap() {
        const MIB: usize = 1 << 20;
        assert_eq!(parse_told_rule("5500"), Some((5500 * MIB, 14_336 * MIB)));
        assert_eq!(parse_told_rule(" 5500 , 12000 "), Some((5500 * MIB, 12_000 * MIB)));
        for bad in ["", "0", "x", "5500,y", "1,2,3"] {
            assert_eq!(parse_told_rule(bad), None, "{bad:?}");
        }
        let (virtual_size, resident) = (100_000 * MIB, 9000 * MIB);
        assert_eq!(told_used(virtual_size, resident, None), virtual_size, "off: PagefileUsage as before");
        let rule = parse_told_rule("5500,12000");
        assert_eq!(told_used(virtual_size, resident, rule), 5500 * MIB);
        assert_eq!(told_used(virtual_size, 12_000 * MIB, rule), 5500 * MIB, "at the cap: still the figure");
        let over = told_used(virtual_size, 12_001 * MIB, rule);
        assert_eq!(over, title_limit().max(12_001 * MIB), "over the cap: full, by the resident size");
    }

    #[test]
    fn this_wine_gives_the_virtual_size_as_pagefile_usage() {
        // What XMemGetWorkingSetStatistics told the title: a bare test
        // process's virtual size (41 GiB, 16 December; a reservation of 64
        // GiB took it to 105, a commit and touches did not move it) is over
        // any title limit, its resident size far under.
        let (pagefile, resident) = our_memory();
        assert!(pagefile > title_limit(), "a bare process is told it is over its limit: {pagefile}");
        assert!(resident < pagefile / 4, "{resident} of {pagefile}");
    }

    #[test]
    fn without_the_switch_the_title_gets_the_host_s_memory_status() {
        // SAFETY: zeroed is a valid MEMORYSTATUSEX.
        let mut ours: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        ours.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        let mut host = MEMORYSTATUSEX { ..ours };
        assert_ne!(title_global_memory_status(&mut ours), 0);
        // SAFETY: a sized structure.
        assert_ne!(unsafe { GlobalMemoryStatusEx(&mut host) }, 0);
        assert!(!console_status());
        assert_eq!(ours.ullTotalPhys, host.ullTotalPhys, "the host's total, untouched");
        let mut short = MEMORYSTATUSEX { dwLength: 8, ..ours };
        assert_eq!(title_global_memory_status(&mut short), 0, "a wrong length is the host's to refuse");
    }

    #[test]
    fn statistics_have_the_console_layout() {
        assert_eq!(size_of::<WorkingSet>(), 0x50);
        assert_eq!(size_of::<BasicInformation>(), 0x40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 0x28);
    }

    #[test]
    fn commit_limit_report_includes_request_and_system_commit() {
        let error = std::io::Error::from_raw_os_error(ERROR_COMMITMENT_LIMIT as i32);
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = commit_limit_message(4 * MIB, "physical pages", &error, Some(&info));
        assert!(report.contains("4194304 bytes of physical pages"));
        assert!(report.contains("2 MiB of 3 MiB in use"));
        let fallback = commit_limit_message(4 * MIB, "virtual memory", &error, None);
        assert!(fallback.contains("4194304 bytes of virtual memory"));
        for report in [&report, &fallback] {
            assert!(report.contains("os error 1455"));
            assert!(report.contains("Windows paging file size"));
        }
        assert!(!fallback.contains("System commit:"));
    }

    thread_local! {
        /// Views this thread mapped for the title (`map`).
        pub(super) static MAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// mac: how many of this thread's next remaps of a view onto its
        /// section's heap fail (`view_on_heap`).
        pub(super) static REFUSE_REMAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// mac: whether this test process runs with `VICTORY_ALIAS_PHYSICAL=cpu`
    /// (with `VICTORY_ALIAS_BUFFERS=1` and `VICTORY_COPY_ORDER=split`, which
    /// it needs): then its sections must be heap-backed, or the switch did
    /// not take. The values whose sections get heaps (victory-gpu's
    /// `AliasPhysical::heaps`).
    fn forced_heap() -> bool {
        std::env::var("VICTORY_ALIAS_PHYSICAL").is_ok_and(|v| {
            matches!(
                v.trim(),
                "cpu" | "gpu" | "gpu-tiles" | "gpu-single" | "verify" | "verify-tiles"
                    | "gpu-sections" | "verify-sections" | "gpu-ranges-old" | "verify-ranges-old"
            )
        })
            || cfg!(feature = "diagnostics")
                && std::env::var("VICTORY_PHYSICAL_TILES").as_deref() == Ok("1")
    }

    /// The heap behind `page`, if its section has one: its CPU address and
    /// the page's offset in it.
    fn heap_of(page: usize) -> Option<(usize, usize)> {
        let physical = physical();
        let slice = &physical.pages[&page];
        let heap = slice.section.shared.as_ref()?;
        Some((heap.cpu_address(), slice.index * PAGE))
    }

    /// mac: with `VICTORY_ALIAS_PHYSICAL=cpu` a page is one RAM at every
    /// title address and in its heap: written at one, through DirectStorage's
    /// writes or the heap, it reads the same everywhere, also after a view is
    /// unmapped and mapped again elsewhere. (Without the switch the file's
    /// pages are shared the same way; the heap checks are skipped.)
    #[test]
    fn heap_backed_pages_are_one_ram_at_every_address() {
        let pages = allocate(2);
        let heap = heap_of(pages[1]);
        assert_eq!(
            heap.is_some(),
            forced_heap(),
            "heap-backed exactly when the switch is on"
        );
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                2 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let second = a.wrapping_byte_add(PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        // The GPU's page-mapping copy: page 1 at `b` too.
        assert!(map_alias(b as u64, second as u64, PAGE as u64));
        // Wine sees committed read-write views, as before.
        assert_eq!(query(second).host.State, MEM_COMMIT);
        assert_eq!(query(b).host.Protect, PAGE_READWRITE);
        let read = |p: *mut c_void, at: usize| {
            // SAFETY: mapped read-write.
            unsafe { p.cast::<u8>().add(at).read_volatile() }
        };
        // SAFETY: mapped read-write.
        unsafe { second.cast::<u8>().add(10).write_volatile(0x41) };
        assert_eq!(read(b, 10), 0x41);
        // DirectStorage: through our view of the whole section (the heap).
        assert!(write_physical(&pages[1..], 20, &[0x42]));
        assert_eq!((read(second, 20), read(b, 20)), (0x42, 0x42));
        if let Some((cpu, offset)) = heap {
            assert_eq!(
                physical().pages[&pages[1]].section.whole(),
                Some(cpu),
                "whole() is the heap"
            );
            // SAFETY: the heap's page, mapped while the section lives.
            unsafe {
                assert_eq!(
                    ((cpu + offset + 10) as *const u8).read_volatile(),
                    0x41,
                    "title writes land in the heap"
                );
                ((cpu + offset + 30) as *mut u8).write_volatile(0x43);
            }
            assert_eq!(
                (read(second, 30), read(b, 30)),
                (0x43, 0x43),
                "heap writes show at both addresses"
            );
        }
        // Unmapped at `a`: `b` still shows it. Mapped again at `a`, page 1
        // first: the same bytes there.
        assert_eq!(XMemMapPhysicalPages(a, 2, std::ptr::null()), a);
        assert_eq!(query(a).host.State, MEM_RESERVE);
        assert_eq!(read(b, 20), 0x42);
        let swapped = [pages[1], pages[0]];
        assert_eq!(XMemMapPhysicalPages(a, 2, swapped.as_ptr()), a);
        assert_eq!((read(a, 10), read(a, 20)), (0x41, 0x42));
        // SAFETY: mapped read-write.
        unsafe { a.cast::<u8>().add(40).write_volatile(0x44) };
        assert_eq!(read(b, 40), 0x44);
        for at in [a, b] {
            assert_eq!(XMemMapPhysicalPages(at, 2, std::ptr::null()), at);
        }
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// mac: a view the heap's remap refuses once is remapped at the second
    /// try; refused twice, the title's map fails and leaves a placeholder,
    /// with no view of the file there (`VICTORY_ALIAS_PHYSICAL=cpu` only).
    #[test]
    fn a_view_the_heap_cannot_take_fails_the_map() {
        let pages = allocate(2);
        if heap_of(pages[0]).is_none() {
            eprintln!("not heap-backed (VICTORY_ALIAS_PHYSICAL unset): nothing to check");
            assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
            return;
        }
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert!(write_physical(&pages, 0, &[0x51]));
        // Refused once: the retry takes it.
        REFUSE_REMAPS.with(|n| n.set(1));
        assert_eq!(XMemMapPhysicalPages(a, 1, pages.as_ptr()), a);
        // SAFETY: mapped read-write.
        let first = unsafe { a.cast::<u8>().read_volatile() };
        assert_eq!(first, 0x51, "the heap's page");
        // Refused twice: the map fails, the address is a placeholder again.
        let second = a.wrapping_byte_add(PAGE);
        REFUSE_REMAPS.with(|n| n.set(2));
        assert!(XMemMapPhysicalPages(second, 1, pages[1..].as_ptr()).is_null());
        assert_eq!(REFUSE_REMAPS.with(std::cell::Cell::get), 0);
        assert_eq!(query(second).host.State, MEM_RESERVE);
        assert!(
            !physical().views.contains_key(&(second as usize)),
            "no view registered"
        );
        assert_eq!(
            shown_at(&pages[1..]),
            Vec::<usize>::new(),
            "page 1 is shown nowhere"
        );
        // The first page is untouched; the second maps once the heap takes it.
        assert_eq!(XMemMapPhysicalPages(second, 1, pages[1..].as_ptr()), second);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(XMemMapPhysicalPages(a, 2, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_what_shows_already_maps_nothing() {
        let pages = allocate(2);
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                2 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let maps = || MAPS.with(std::cell::Cell::get);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        let before = maps();
        // The same pages at the same address: nothing to do.
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        let scattered = [a, a.wrapping_byte_add(PAGE)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(scattered.as_ptr(), 2, pages.as_ptr()),
            1
        );
        assert_eq!(maps(), before);
        // The GPU's page-mapping copy, made twice: the second maps nothing.
        // Direct Metal reservations coalesce consecutive slices into one map call.
        let alias_maps = if victory_gpu::metal_physical_heaps() { 1 } else { 2 };
        assert!(map_alias(b as u64, a as u64, 2 * PAGE as u64));
        assert_eq!(maps(), before + alias_maps);
        assert!(map_alias(b as u64, a as u64, 2 * PAGE as u64));
        assert!(map_alias(
            b.wrapping_byte_add(PAGE) as u64,
            a.wrapping_byte_add(PAGE) as u64,
            PAGE as u64
        ));
        assert_eq!(maps(), before + alias_maps);
        // Another page, or one page of the range changed, maps again.
        assert!(map_alias(
            b as u64,
            a.wrapping_byte_add(PAGE) as u64,
            PAGE as u64
        ));
        assert_eq!(maps(), before + alias_maps + 1);
        // SAFETY: both mapped read-write, showing the second page.
        unsafe {
            a.wrapping_byte_add(PAGE).cast::<u8>().write(6);
            assert_eq!(b.cast::<u8>().read(), 6);
        }
        // Pages swapped at `a`: both differ, so both map again.
        let swapped = [pages[1], pages[0]];
        assert_eq!(XMemMapPhysicalPages(a, 2, swapped.as_ptr()), a);
        assert_eq!(maps(), before + alias_maps + 3);
        // SAFETY: mapped read-write; `a` shows the second page now.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 6);
        for at in [a, b] {
            assert_eq!(XMemMapPhysicalPages(at, 2, std::ptr::null()), at);
        }
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// mac (`VICTORY_RELEASE_TOGETHER=1`): a scattered call whose views are
    /// let go of together maps, unmaps and fails as one that takes the pages
    /// one by one: over pages mapped before, inside a view of many pages, an
    /// address named twice, page number 0, and a page that is unknown.
    #[test]
    fn scattered_pages_mapped_together_show_what_one_by_one_shows() {
        const N: usize = 40;
        let pages = allocate(N);
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 5, &[k as u8 + 1]));
        }
        let metal = physical().pages[&pages[0]].section.metal.is_some();
        println!("scattered pages are {}Metal's", if metal { "" } else { "not " });
        let reserve = || {
            XMemVirtualAlloc(std::ptr::null_mut(), N * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE)
        };
        let one_by_one = |addresses: &[*mut c_void], pages: &[usize]| {
            addresses.iter().zip(pages).all(|(&address, page)| {
                let page = if *page == 0 { std::ptr::null() } else { std::ptr::from_ref(page) };
                !XMemMapPhysicalPages(address, 1, page).is_null()
            })
        };
        let mut seen = Vec::new();
        for way in 0..3 {
            let a = reserve();
            assert!(!a.is_null());
            let at = |k: usize| a.wrapping_byte_add(k * PAGE);
            let scatter = |addresses: &[*mut c_void], pages: &[usize]| {
                let done = match way {
                    0 => one_by_one(addresses, pages),
                    1 => scatter_together(addresses, Some(pages)),
                    _ => scatter_portions(addresses, Some(pages), batch::Mode::Check),
                };
                assert!(physical().released.is_empty(), "nothing let go of is left over");
                done
            };
            let shows = || -> Vec<u8> {
                (0..N)
                    .map(|k| {
                        // SAFETY: read only where it is mapped.
                        if query(at(k)).host.State == MEM_COMMIT { unsafe { at(k).cast::<u8>().add(5).read() } } else { 0 }
                    })
                    .collect()
            };
            // One view of all pages, then pages put into it backwards.
            assert_eq!(XMemMapPhysicalPages(a, N, pages.as_ptr()), a);
            let all: Vec<*mut c_void> = (0..N).map(at).collect();
            let backwards: Vec<usize> = pages.iter().rev().copied().collect();
            assert!(scatter(&all, &backwards));
            let mut steps = vec![shows()];
            assert_eq!(steps[0], (0..N).map(|k| (N - k) as u8).collect::<Vec<_>>());
            // Some shown already, some unmapped, one address twice (its last page stays).
            assert!(scatter(
                &[at(0), at(1), at(2), at(3), at(3), at(4)],
                &[backwards[0], 0, pages[7], pages[8], pages[9], pages[2]]
            ));
            steps.push(shows());
            assert_eq!(steps[1][..5], [N as u8, 0, 8, 10, 3]);
            // A page that is unknown: the pages before it are mapped, those after it are not.
            assert!(!scatter(&[at(5), at(6), at(7)], &[pages[1], 0xdead_0000, pages[1]]));
            steps.push(shows());
            assert_eq!((steps[2][5], steps[2][7]), (2, steps[1][7]));
            // Written at an address, read through the page.
            // SAFETY: mapped read-write.
            unsafe { at(2).cast::<u8>().add(9).write(0x77) };
            assert_eq!(shown_at(&pages[7..8]).contains(&(at(2) as usize)), true);
            assert!(scatter(&[at(30)], &pages[7..8]));
            // SAFETY: mapped read-write.
            assert_eq!(unsafe { at(30).cast::<u8>().add(9).read() }, 0x77);
            // All unmapped in one call.
            assert!(match way {
                0 => one_by_one(&all, &[0; N]),
                1 => scatter_together(&all, None),
                _ => scatter_portions(&all, None, batch::Mode::Check),
            });
            steps.push(shows());
            assert_eq!(steps[3], [0; N]);
            assert!(physical().views.range(a as usize..a as usize + N * PAGE).next().is_none());
            seen.push(steps);
        }
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[0], seen[2]);
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    #[test]
    fn allocator_refusal_report_names_apu_heap_and_system_commit() {
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = allocator_refusal_message(4 * MIB, Some(&info));
        assert!(report.contains("host allocator refused 4194304 bytes of APU heap memory"));
        assert!(report.contains("System commit: 2 MiB of 3 MiB in use"));
        assert!(report.contains("Windows paging file size"));
        let fallback = allocator_refusal_message(4 * MIB, None);
        assert!(fallback.contains("4194304 bytes of APU heap memory"));
        assert!(!fallback.contains("System commit:"));
    }

    #[test]
    fn physical_pages_map_alias_and_unmap() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        assert_eq!(n, 3);
        // mac: forced on (`VICTORY_ALIAS_PHYSICAL=cpu`), the test runs on a
        // heap-backed section.
        if forced_heap() {
            let physical = physical();
            assert!(
                physical.pages[&pages[0]].section.shared.is_some(),
                "the test must use heap-backed physical pages (VICTORY_ALIAS_PHYSICAL=cpu needs \
                 VICTORY_ALIAS_BUFFERS=1 and VICTORY_COPY_ORDER=split, under Rosetta)"
            );
        }
        // Packed into 21 bits as `number >> 4`, as the title keeps them.
        for p in pages {
            assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        }
        // Reservations of 64 KiB pages, as titles make them for mapping.
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);

        // The same page at a second address shows the same bytes.
        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, pages[2..].as_ptr()),
            at(b, 1)
        );
        // SAFETY: both pages are mapped read-write.
        unsafe {
            at(a, 2).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
            a.cast::<u8>().write(1);
        }
        // Each mapping knows the other (the GPU side's change tracking).
        let others = |p: *mut c_void| {
            let mut out = Vec::new();
            aliases(p as usize, PAGE, &mut out);
            out.into_iter().map(|(_, a)| a).collect::<Vec<_>>()
        };
        assert_eq!(others(at(a, 2)), [at(b, 1) as usize]);
        assert_eq!(others(at(b, 1)), [at(a, 2) as usize]);
        assert!(others(a).is_empty());
        // Writes into pages (DirectStorage's) show through their views: at
        // both addresses of the page (mac: through the heap with
        // `VICTORY_ALIAS_PHYSICAL=cpu`, whose `whole()` it is).
        assert!(write_physical(&pages[2..], 1, &[9]));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(b, 1).cast::<u8>().add(1).read() }, 9);
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(a, 2).cast::<u8>().add(1).read() }, 9);

        // Unmapping the middle page keeps its neighbours.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(at(a, 2)).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 7);

        // A scattered page lands in the hole.
        let addresses = [at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, pages.as_ptr()),
            1
        );
        // SAFETY: page 0 is now mapped at both `a` and `a + PAGE`.
        assert_eq!(unsafe { at(a, 1).cast::<u8>().read() }, 1);
        // Page number 0 unmaps.
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, [0usize].as_ptr()),
            1
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        // The GPU's page-mapping copy: what `a + 2 pages` shows, at `b`.
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 7);
        let mut both = others(at(a, 2));
        both.sort_unstable();
        assert_eq!(both, [b as usize, at(b, 1) as usize]);
        assert!(map_alias(b as u64, 0, PAGE as u64));
        assert_eq!(others(at(a, 2)), [at(b, 1) as usize], "unmapped views are forgotten");
        assert_eq!(query(b).host.State, MEM_RESERVE);
        assert!(!map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
        assert_eq!(XMemIsToolsMemAvailable(), 0);
    }

    /// mac: with `VICTORY_ALIAS_PHYSICAL=gpu` (and its prerequisites, under
    /// Wine on Rosetta), xmem's reservations, maps, page-mapping copies and
    /// unmaps reach the reservations' pieces: after a flush each title
    /// address's tile shows its page's heap tile, an unmapped one the sink,
    /// and an unmap's remnants keep theirs.
    #[test]
    fn maps_reach_the_reservations_pieces() {
        if !victory_gpu::physical_gpu_mode() {
            eprintln!("VICTORY_ALIAS_PHYSICAL=gpu unset: nothing to check");
            return;
        }
        let pages = allocate(3);
        let id = physical().pages[&pages[0]]
            .section
            .shared
            .as_ref()
            .and_then(victory_gpu::PhysicalHeap::id);
        let id = id.expect("a heap of the pieces' (the GPU side on)");
        let index = |p: usize| physical().pages[&p].index as u32;
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, k: usize| p as usize + k * PAGE;
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        // The GPU's page-mapping copy: page 2 at `b` too.
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        assert!(victory_gpu::alias_physical_flush_now());
        for k in 0..3 {
            assert_eq!(
                victory_gpu::alias_physical_tile_at(at(a, k)),
                Some((id, index(pages[k]))),
                "page {k}"
            );
        }
        assert_eq!(
            victory_gpu::alias_physical_tile_at(at(b, 0)),
            Some((id, index(pages[2])))
        );
        assert_eq!(
            victory_gpu::alias_physical_tile_at(at(b, 1)),
            None,
            "never mapped"
        );
        // The middle page unmapped: its tile goes to the sink; the view's
        // remnants, mapped again, keep theirs.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1) as *mut c_void, 1, std::ptr::null()),
            at(a, 1) as *mut c_void
        );
        assert!(victory_gpu::alias_physical_flush_now());
        assert_eq!(victory_gpu::alias_physical_tile_at(at(a, 1)), None);
        assert_eq!(
            victory_gpu::alias_physical_tile_at(at(a, 0)),
            Some((id, index(pages[0])))
        );
        assert_eq!(
            victory_gpu::alias_physical_tile_at(at(a, 2)),
            Some((id, index(pages[2])))
        );
        // Swapped pages over mapped ones: nulled, then mapped (unmap then map).
        let swapped = [pages[2], pages[1], pages[0]];
        assert_eq!(XMemMapPhysicalPages(a, 3, swapped.as_ptr()), a);
        assert!(victory_gpu::alias_physical_flush_now());
        for k in 0..3 {
            assert_eq!(
                victory_gpu::alias_physical_tile_at(at(a, k)),
                Some((id, index(swapped[k]))),
                "swapped {k}"
            );
        }
        for p in [a, b] {
            assert_eq!(XMemMapPhysicalPages(p, 3, std::ptr::null()), p);
        }
        assert!(victory_gpu::alias_physical_flush_now());
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// mac: stage 2's counts read what each address shows in xmem's own
    /// views, across views and holes, before a call changes them.
    #[test]
    fn stage2_counts_read_what_each_address_shows() {
        let pages = allocate(3);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            5 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        let k: Vec<_> = pages.iter().map(|p| physical().pages[p].key(0)).collect();
        assert_eq!(XMemMapPhysicalPages(at(1), 2, pages.as_ptr()), at(1));
        assert_eq!(XMemMapPhysicalPages(at(4), 1, pages[2..].as_ptr()), at(4));
        // Page 2 at the first address, page 1 over page 0, page 0 over
        // page 1; then an unmap of all five.
        let to = [k[2], k[1], k[0]];
        let tally = |from: usize, n: usize, to: &[(usize, usize)]| {
            let physical = physical();
            victory_gpu::physical_tally_call(&physical.views, Slice::key, from, n, |i| {
                to.get(i).copied()
            })
        };
        assert_eq!(tally(a as usize, 3, &to), [1, 2, 0, 0]);
        assert_eq!(
            tally(at(2) as usize, 1, &[k[1]]),
            [0, 0, 0, 1],
            "inside a view"
        );
        assert_eq!(tally(a as usize, 5, &[]), [0, 0, 3, 0]);
        let mapped =
            |from: usize, n: usize| victory_gpu::physical_mapped_in(&physical().views, from, n);
        assert_eq!(mapped(a as usize, 5), 3);
        assert_eq!(mapped(at(3) as usize, 1), 0, "the hole");
        assert_eq!(mapped(a as usize, 0), 0);
        let swapped = [pages[2], pages[1], pages[0]];
        assert_eq!(XMemMapPhysicalPages(a, 3, swapped.as_ptr()), a);
        assert_eq!(mapped(a as usize, 5), 4);
        assert_eq!(XMemMapPhysicalPages(a, 5, std::ptr::null()), a);
        assert_eq!(mapped(a as usize, 5), 0);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_no_pages_changes_nothing() {
        let pages = allocate(2);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        // SAFETY: both pages are mapped read-write.
        unsafe { a.cast::<u8>().write(5) };
        let second = a.wrapping_byte_add(PAGE);

        // A count of 0 at the start of a view, inside it and past it: with
        // pages, without (an unmap), and as the GPU's page-mapping copy.
        for at in [a, second, a.wrapping_byte_add(2 * PAGE)] {
            assert_eq!(XMemMapPhysicalPages(at, 0, pages.as_ptr()), at);
            assert_eq!(XMemMapPhysicalPages(at, 0, std::ptr::null()), at);
            assert!(map_alias(at as u64, a as u64, 0));
            assert!(map_alias(at as u64, 0, 0));
        }

        // The view is still the one view it was.
        let view = physical().views.get(&(a as usize)).map(|v| v.0);
        assert_eq!(view, Some(2 * PAGE));
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(second).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 5);

        // A count of 1 still unmaps that page alone.
        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        assert_eq!(query(second).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// `n` pages of one new allocation.
    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        assert_eq!(given, n);
        pages
    }

    /// The bytes of one page, through our view of its section.
    fn page_bytes(page: usize) -> Vec<u8> {
        let slice = physical().pages.get(&page).cloned().expect("known page");
        View::map(&slice, 1).expect("mapped").bytes().to_vec()
    }

    #[test]
    fn incomplete_page_list_keeps_the_prefix_wait_for_the_retry() {
        let a = allocate(1);
        let key = physical().pages[&a[0]].key(0);
        physical().unmapped_until.insert(key, 17);
        // DirectStorage snapshots the page list before the title has filled it.
        // No write is possible yet, even to the known first page.
        let incomplete = runs(&[a[0], 0], 0, PAGE + 1);
        let pending = physical().unmapped_until.remove(&key);
        assert_eq!(XMemFreePhysicalPages(1, a.as_ptr()), 1);
        assert!(incomplete.is_none());
        assert_eq!(pending, Some(17));
    }

    #[test]
    fn runs_group_consecutive_pages_of_one_allocation() {
        let (a, b) = (allocate(3), allocate(1));
        let lengths = |pages: &[usize], offset, len| {
            runs(pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>())
        };
        assert_eq!(lengths(&a, 0, 3 * PAGE), Some(vec![3]));
        // Only the pages the bytes reach.
        assert_eq!(lengths(&a, PAGE + 5, 10), Some(vec![1]));
        assert_eq!(lengths(&a, PAGE - 1, 2), Some(vec![2]));
        assert_eq!(lengths(&a, 0, 0), Some(vec![]));
        // Out of order, or across allocations: one run each.
        assert_eq!(
            lengths(&[a[0], a[2], a[1]], 0, 3 * PAGE),
            Some(vec![1, 1, 1])
        );
        assert_eq!(lengths(&[a[1], a[2], b[0]], 0, 3 * PAGE), Some(vec![2, 1]));
        // A slice that follows on in another section starts a run.
        assert_eq!(lengths(&[b[0], a[1]], 0, 2 * PAGE), Some(vec![1, 1]));
        // Too few pages for the bytes, or an unknown one.
        assert_eq!(lengths(&a, 0, 3 * PAGE + 1), None);
        assert_eq!(lengths(&[a[0], 0x10], 0, 2 * PAGE), None);
        assert_eq!(lengths(&a, usize::MAX, 2), None);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn page_list_wait_stays_visible_and_includes_a_later_unmap() {
        let a = allocate(4);
        let keys = {
            let mut table = physical();
            let keys = [0, 1, 2, 3].map(|i| table.pages[&a[i]].key(0));
            for (key, serial) in keys.into_iter().zip([31, 11, 17, 29]) {
                table.unmapped_until.insert(key, serial);
            }
            keys
        };
        let mut waits = Vec::new();
        // Touch the middle two pages. The injected wait takes the table lock
        // just as a concurrent mapping call could while the worker is waiting.
        let resolved = runs_after(&a, PAGE + 1, PAGE, |serial| {
            waits.push(serial);
            let mut table = physical();
            if waits.len() == 1 {
                assert_eq!(table.unmapped_until.get(&keys[2]), Some(&17));
                table.unmapped_until.insert(keys[1], 23);
            } else {
                assert_eq!(waits.len(), 2);
                assert_eq!(table.unmapped_until.get(&keys[1]), Some(&23));
            }
        });
        let pending = {
            let mut table = physical();
            keys.map(|k| table.unmapped_until.remove(&k))
        };
        assert_eq!(XMemFreePhysicalPages(4, a.as_ptr()), 1);
        assert_eq!(resolved.unwrap().iter().map(|(_, n)| *n).sum::<usize>(), 2);
        assert_eq!(waits, [17, 23]);
        assert_eq!(pending, [Some(31), None, None, Some(29)]);
    }

    #[test]
    fn writes_cross_runs_and_allocations() {
        let (a, b) = (allocate(2), allocate(1));
        let pages = [a[0], a[1], b[0]];
        let data: Vec<u8> = (0..2 * PAGE + 64).map(|i| (i * 7 % 251) as u8).collect();
        let offset = PAGE - 32;
        // Past the third page: the second run is too short.
        assert!(!write_physical(&pages, offset, &data));
        assert!(write_physical(&pages, offset, &data[..2 * PAGE]));
        let seen: Vec<u8> = pages.iter().flat_map(|&p| page_bytes(p)).collect();
        assert!(seen[..offset].iter().all(|&b| b == 0), "before the offset");
        assert_eq!(seen[offset..offset + 2 * PAGE], data[..2 * PAGE]);
        assert!(seen[offset + 2 * PAGE..].iter().all(|&b| b == 0), "after");
        assert!(
            !write_physical(&[a[0], 0x10], 0, &data[..PAGE + 1]),
            "unknown page"
        );
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// A page mapped at a second address while a window writes it is
    /// reported there too when the window is done (the title maps streamed
    /// pages into its GPU heap while their reads decode); an address that
    /// stopped showing it meanwhile is not.
    #[test]
    fn page_windows_report_where_the_pages_show_when_done() {
        let pages = allocate(1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 1, pages.as_ptr()), a);
        REPORTED.with(|r| r.borrow_mut().clear());
        let mut window = page_window(pages.clone(), 0, 16).expect("one run");
        // Mapped at `b`, unmapped from `a`, while the bytes are written.
        assert_eq!(XMemMapPhysicalPages(b, 1, pages.as_ptr()), b);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        window.bytes().fill(3);
        drop(window);
        assert_eq!(REPORTED.with(|r| r.borrow().clone()), [b as usize]);
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 3);
        // `write_physical` the same way.
        REPORTED.with(|r| r.borrow_mut().clear());
        assert!(write_physical(&pages, 0, &[4]));
        assert_eq!(REPORTED.with(|r| r.borrow().clone()), [b as usize]);
        assert_eq!(XMemMapPhysicalPages(b, 1, std::ptr::null()), b);
        assert_eq!(XMemFreePhysicalPages(1, pages.as_ptr()), 1);
    }

    #[test]
    fn page_windows_reuse_the_workers_private_page_snapshot() {
        let a = allocate(3);
        let snapshot = a.clone();
        let original = snapshot.as_ptr();
        let window = page_window(snapshot, 7, 3 * PAGE - 7).unwrap();
        assert_eq!(window.pages.as_ptr(), original);
        assert_eq!(window.pages, a);
        drop(window);

        let subset = a.clone();
        let original = subset.as_ptr();
        let window = page_window(subset, PAGE + 1, 2).unwrap();
        assert_eq!(window.pages.as_ptr(), original);
        assert_eq!(window.pages, [a[1]]);
        drop(window);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
    }

    #[test]
    fn page_windows_cover_one_run_in_place() {
        let (a, b) = (allocate(3), allocate(1));
        let mut window = page_window(a.clone(), PAGE + 3, PAGE).expect("one run");
        assert_eq!(window.bytes().len(), PAGE);
        window.bytes().fill(0x5a);
        drop(window);
        let (second, third) = (page_bytes(a[1]), page_bytes(a[2]));
        assert!(second[..3].iter().all(|&b| b == 0));
        assert!(second[3..].iter().all(|&b| b == 0x5a));
        assert!(third[..3].iter().all(|&b| b == 0x5a));
        assert!(third[3..].iter().all(|&b| b == 0));
        // Several runs, or an unknown page: no window.
        assert!(page_window(vec![a[0], b[0]], 0, PAGE + 1).is_none());
        assert!(page_window(vec![a[1], a[0]], 0, PAGE + 1).is_none());
        assert!(page_window(vec![0x10], 0, 1).is_none());
        // One page of several is still one run.
        assert!(page_window(vec![a[0], b[0]], 0, PAGE).is_some());
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn page_writes_share_one_view_of_their_section() {
        let a = allocate(3);
        let slice = |p| physical().pages.get(&p).cloned().expect("known page");
        let section = Arc::downgrade(&slice(a[0]).section);
        // Every request on the section goes through the same view, each
        // page at its place in it, with no view of its own to map and unmap.
        let (first, third) = (
            View::map(&slice(a[0]), 1).expect("mapped"),
            View::map(&slice(a[2]), 1).expect("mapped"),
        );
        assert_eq!(third.at - first.at, 2 * PAGE);
        assert!(first.own.is_none() && third.own.is_none());
        let at = first.at;
        drop((first, third));
        assert_eq!(View::map(&slice(a[1]), 2).expect("mapped").at, at + PAGE);
        assert!(write_physical(&a, 2 * PAGE + 3, &[4, 5]));
        assert_eq!(page_bytes(a[2])[3..5], [4, 5]);
        // The view lives as long as the section: until its pages are freed.
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert!(section.upgrade().is_none());
    }

    #[test]
    fn own_section_views_start_above_two_tib_under_wine() {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        let pages = allocate(2);
        let slice = physical().pages.get(&pages[1]).cloned().expect("known page");
        let whole = slice.section.whole().expect("whole view");
        // SAFETY: our section's second page, mapped and unmapped here to cover
        // the per-slice `View::map` fallback path as well.
        let fallback = unsafe { map_own_view(slice.section.handle, PAGE as u64, PAGE) };
        assert!(!fallback.Value.is_null());
        if wine_addr_hints() {
            assert!(
                whole >= OWN_VIEW_FLOOR,
                "whole view {whole:#x} below {OWN_VIEW_FLOOR:#x}"
            );
            assert!(
                fallback.Value as usize >= OWN_VIEW_FLOOR,
                "fallback view {:p} below {OWN_VIEW_FLOOR:#x}",
                fallback.Value
            );
        }
        // SAFETY: mapped just above.
        unsafe { UnmapViewOfFile(fallback) };
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }
}

/// The space below 4 GiB, which the title's 32-bit memory (`XMemVirtualAlloc`
/// with the 32-bit address flag) has to fit in.
const FOUR_GIB: usize = 1 << 32;

/// Guards over the space below 4 GiB. Windows places allocations bottom up,
/// so the host's own memory (the driver's, heaps, the shader and pipeline
/// caches read at startup) filled it first: with a large pipeline cache only
/// 22 MB was left, in pieces, when the title asked for a 185 MB
/// 32-bit placeholder at startup, the request was refused
/// (`ERROR_NOT_ENOUGH_MEMORY`) and the title stopped at an assertion. The
/// debug layer's memory did the same. So the free space below 4 GiB is
/// reserved at startup, past [`low_guards::SLACK`] (or
/// [`low_guards::WINE_SLACK`] under Wine) left for the host, and a 32-bit
/// request that finds no room releases guards and tries again.
/// `VICTORY_LOW_GUARDS=0` (`false`, `off`) disables these guards.
pub mod low_guards {
    use std::sync::Mutex;

    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualAlloc,
        VirtualFree, VirtualQuery,
    };

    use super::FOUR_GIB;

    /// Free space left to the host below 4 GiB on native Windows (the lowest
    /// free space).
    pub(crate) const SLACK: usize = 256 << 20;
    /// Free space left to the host below 4 GiB under Wine (`2.75 GiB`). Host
    /// GPU drivers such as D3DMetal/Metal allocate outside Wine above 4 GiB,
    /// while Wine's own heap segments and thread stacks search bottom-up from
    /// `0x10000`: leaving 2.75 GiB at the bottom keeps them out of gigabytes
    /// of host mappings on unpatched Wine (`try_map_free_area` under
    /// `virtual_mutex`), while reserving the top `~1 GiB` below 4 GiB for the
    /// title's 32-bit `XMemVirtualAlloc` requests.
    pub(crate) const WINE_SLACK: usize = 2816 << 20;
    /// The allocation granularity of Windows.
    const GRANULE: usize = 64 << 10;

    /// The guards, `(base, bytes)`.
    static GUARDS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

    fn guards() -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
        GUARDS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `VICTORY_LOW_GUARDS` leaves low-address guards enabled.
    fn enabled_from(value: Option<&str>) -> bool {
        !value.is_some_and(|v| {
            let v = v.trim();
            v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
        })
    }

    /// Low-address slack to leave unguarded at the bottom of `< 4 GiB`.
    const fn slack_for(wine: bool) -> usize {
        if wine { WINE_SLACK } else { SLACK }
    }

    /// Skips the lowest `slack` free bytes across ascending `runs` so the
    /// free headroom stays at the bottom of `< 4 GiB` and the guarded region
    /// sits at the top.
    fn plan_guards(runs: &[(usize, usize)], mut slack: usize) -> Vec<(usize, usize)> {
        let mut planned = Vec::new();
        for &(mut base, mut bytes) in runs {
            let left = slack.min(bytes);
            (base, bytes, slack) = (base + left, bytes - left, slack - left);
            if bytes > 0 {
                planned.push((base, bytes));
            }
        }
        planned
    }

    /// The free runs in `[from, to)`, granule-aligned.
    fn free_runs(from: usize, to: usize) -> Vec<(usize, usize)> {
        let mut runs = Vec::new();
        let mut at = from.max(GRANULE);
        while at < to {
            // SAFETY: plain data filled in by the query.
            let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a valid out pointer of the right size.
            if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
                break;
            }
            let base = m.BaseAddress as usize;
            let end = (base + m.RegionSize).min(to);
            if m.State == MEM_FREE {
                let (start, end) = (
                    base.max(from).next_multiple_of(GRANULE),
                    end & !(GRANULE - 1),
                );
                if end > start {
                    runs.push((start, end - start));
                }
            }
            at = base + m.RegionSize;
        }
        runs
    }

    /// Reserves `[base, base + bytes)` as a guard; false if something took it.
    fn guard(base: usize, bytes: usize) -> bool {
        // SAFETY: a reservation of free address space; nothing refers to it.
        let at = unsafe { VirtualAlloc(base as *const _, bytes, MEM_RESERVE, PAGE_NOACCESS) };
        at as usize == base
    }

    /// Reserves the free space below 4 GiB past the lowest [`SLACK`] (or
    /// [`WINE_SLACK`] under Wine). Call once, before the host allocates much
    /// (the GPU device, the caches).
    pub fn install() {
        if !enabled_from(std::env::var("VICTORY_LOW_GUARDS").ok().as_deref()) {
            tracing::info!("space below 4 GiB left unguarded (VICTORY_LOW_GUARDS)");
            return;
        }
        let mut guards = guards();
        let slack = slack_for(super::wine_addr_hints());
        for (base, bytes) in plan_guards(&free_runs(0, FOUR_GIB), slack) {
            if guard(base, bytes) {
                guards.push((base, bytes));
            }
        }
        let total: usize = guards.iter().map(|g| g.1).sum();
        tracing::info!(
            guards = guards.len(),
            mb = total >> 20,
            slack_mb = slack >> 20,
            "space below 4 GiB kept for the title"
        );
    }

    /// Try the smallest fitting guards first, then try smaller guards in
    /// descending size order. A replacement guard cannot be retried here.
    pub(crate) fn retry(
        bytes: usize,
        mut allocate: impl FnMut() -> *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_void {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

        // Preserve the allocation error across address queries and reservations.
        // SAFETY: reads this thread's last-error value.
        let mut error = unsafe { GetLastError() };
        let mut guards = guards();
        let mut candidates = guards.clone();
        candidates.sort_unstable_by_key(|&(_, size)| {
            let fits = size >= bytes;
            (!fits, if fits { size } else { usize::MAX - size })
        });
        for (base, size) in candidates {
            // SAFETY: our own reservation, with no allocations inside it.
            if unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) } == 0 {
                continue;
            }
            guards.retain(|&(b, _)| b != base);
            let at = allocate();
            // SAFETY: reads this thread's last-error value.
            error = unsafe { GetLastError() };
            for (start, len) in free_runs(base, base + size) {
                if guard(start, len) {
                    guards.push((start, len));
                }
            }
            if !at.is_null() {
                return at;
            }
        }
        // SAFETY: sets this thread's last-error value.
        unsafe { SetLastError(error) };
        std::ptr::null_mut()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        static TEST: Mutex<()> = Mutex::new(());

        #[test]
        fn switch_and_wine_slack_leave_bottom_free_and_guard_top_gib() {
            assert!(enabled_from(None));
            assert!(enabled_from(Some("")));
            assert!(enabled_from(Some("1")));
            assert!(enabled_from(Some("true")));
            assert!(enabled_from(Some("on")));
            for off in ["0", "false", "FALSE", "off", "Off", " 0 "] {
                assert!(!enabled_from(Some(off)), "{off:?}");
            }
            assert_eq!(slack_for(false), 256 << 20);
            assert_eq!(slack_for(true), 2816 << 20);

            // Across two free runs below 4 GiB (~4,073 MiB total, as at Wine
            // startup), `plan_guards` leaves the lowest 2,816 MiB unguarded
            // for bottom-up allocations and guards the top >1 GiB up to 4 GiB.
            let runs = [
                (GRANULE, (2047 << 20) - GRANULE),
                (2048 << 20, (2048 << 20) - GRANULE),
            ];
            let planned = plan_guards(&runs, WINE_SLACK);
            assert_eq!(planned.len(), 1);
            let (guard_base, guard_len) = planned[0];
            assert_eq!(guard_base + guard_len, FOUR_GIB - GRANULE);
            assert!(guard_base > (2816 << 20));
            assert!(guard_len >= (1024 << 20));
        }

        #[test]
        fn a_refused_retry_leaves_the_guards_in_place() {
            let _one = TEST.lock().unwrap();
            // SAFETY: a fresh reservation, released at once.
            let hole =
                unsafe { VirtualAlloc(std::ptr::null(), 4 * GRANULE, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!hole.is_null());
            let first = hole as usize;
            // SAFETY: ours.
            assert_ne!(unsafe { VirtualFree(hole, 0, MEM_RELEASE) }, 0);
            assert!(guard(first, 4 * GRANULE));
            guards().push((first, 4 * GRANULE));
            let mut attempts = 0;
            let result = retry(4 * GRANULE, || {
                attempts += 1;
                std::ptr::null_mut()
            });
            assert!(result.is_null());
            assert_eq!(attempts, 1);
            assert!(guards().contains(&(first, 4 * GRANULE)));
            guards().retain(|&(base, _)| base != first);
            // SAFETY: the guard the retry put back, ours.
            assert_ne!(unsafe { VirtualFree(hole, 0, MEM_RELEASE) }, 0);
        }

        /// A released guard is guarded again around what took part of it.
        #[test]
        fn a_released_guard_is_guarded_again_around_what_took_it() {
            let _one = TEST.lock().unwrap();
            // A known hole of four granules: reserved, then freed.
            // SAFETY: a fresh reservation, released at once.
            let hole =
                unsafe { VirtualAlloc(std::ptr::null(), 4 * GRANULE, MEM_RESERVE, PAGE_NOACCESS) }
                    as usize;
            assert_ne!(hole, 0);
            // SAFETY: ours.
            unsafe { VirtualFree(hole as *mut _, 0, MEM_RELEASE) };
            assert!(guard(hole, 4 * GRANULE));
            guards().push((hole, 4 * GRANULE));
            let taken = retry(GRANULE, || {
                // SAFETY: a reservation of the first granule at a known address.
                unsafe { VirtualAlloc(hole as *const _, GRANULE, MEM_RESERVE, PAGE_NOACCESS) }
            }) as usize;
            assert_eq!(taken, hole);
            assert!(guards().contains(&(hole + GRANULE, 3 * GRANULE)));
            guards().retain(|&(b, _)| b != hole + GRANULE);
            // SAFETY: ours.
            unsafe {
                VirtualFree(taken as *mut _, 0, MEM_RELEASE);
                VirtualFree((hole + GRANULE) as *mut _, 0, MEM_RELEASE);
            }
        }
    }
}
