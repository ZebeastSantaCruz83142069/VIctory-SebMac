//! mac: title textures as Metal textures (`VICTORY_GPU=metal`).
//!
//! One Metal texture per texture memory (`crate::resource::memory_key`), as
//! the D3D12 path has one host texture per memory: title textures at the
//! same memory with the same shape share it, each viewing it in its own
//! format. Render targets, depth targets and textures shaders write live
//! on the GPU only. What the title writes into a texture's memory itself
//! (streamed pages, glyph atlases) is detiled from its console layout into
//! staging memory of ours, wrapped for the GPU, and copied in by a blit:
//! at first use, and again when the memory changed ([`MetalTexture::refresh`],
//! looked at once a frame): as the write watch says (`crate::watch`, as the
//! D3D12 path's staging asks it), which costs nothing while nobody writes,
//! else, for memory it does not track, as a sampled checksum says.
//!
//! shortcut: textures are kept for the run; a change the sampled checksum
//! misses (untracked memory) is not uploaded.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rayon::prelude::*;

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::format::{self, mtl};
use super::small_looks::Mode as SmallMode;
use super::upload_stats::C as Stat;
use super::{Handle, Object, Stream, TextureArgs, ViewArgs};
use crate::object::This;
use crate::resource::{MemoryKey, ResourceDesc};

/// `D3D12_RESOURCE_FLAGS` the texture's uses come from.
const RENDER_TARGET: u32 = 1;
const DEPTH_FLAG: u32 = 2;
const UNORDERED: u32 = 4;

/// D3D12 resource dimensions.
const TEXTURE_1D: u32 = 2;
const TEXTURE_2D: u32 = 3;
const TEXTURE_3D: u32 = 4;

/// `MTLTextureType` values.
#[allow(dead_code)]
pub(crate) mod kind {
    pub(crate) const ONE: u64 = 0;
    pub(crate) const ONE_ARRAY: u64 = 1;
    pub(crate) const TWO: u64 = 2;
    pub(crate) const TWO_ARRAY: u64 = 3;
    pub(crate) const TWO_MULTISAMPLE: u64 = 4;
    pub(crate) const CUBE: u64 = 5;
    pub(crate) const CUBE_ARRAY: u64 = 6;
    pub(crate) const THREE: u64 = 7;
    pub(crate) const TWO_MULTISAMPLE_ARRAY: u64 = 8;
}

/// A view's place in its texture: format, `MTLTextureType`, first level,
/// levels, first slice, slices, and packed `ViewArgs.swizzle` (0: identity).
pub(crate) type ViewKey = (u64, u64, u32, u32, u32, u32, u64);

/// Which side of a depth/stencil texture and its compute twin is newer.
pub(crate) const BOTH: u8 = 0;
pub(crate) const DEPTH: u8 = 1;
pub(crate) const TWIN: u8 = 2;

/// Compute-writable colour planes for a depth/stencil texture that shaders
/// write via UAV (matching `crate::twin` on D3D12): plane 0 holds 16-bit or
/// 32-bit raw depth bits (`R16_UINT` / `R32_UINT`), and plane 1 (when stencil
/// is present) holds 8-bit stencil (`R8_UINT`).
pub(crate) struct DepthTwin {
    pub(crate) planes: Vec<Arc<MetalTexture>>,
    pub(crate) is_u16: bool,
    pub(crate) newer: AtomicU8,
}

/// A title texture memory on Metal.
pub(crate) struct MetalTexture {
    pub(crate) handle: Handle,
    pub(crate) resource_id: u64,
    pub(crate) format: u64,
    pub(crate) console_format: u32,
    pub(crate) kind: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Depth of a 3D texture, else array slices.
    pub(crate) depth_or_layers: u32,
    pub(crate) mips: u32,
    pub(crate) samples: u32,
    /// The GPU writes it (render target, depth, unordered access): never
    /// uploaded from title memory.
    pub(crate) target: bool,
    /// Set if an aliased resource later uses this texture as a GPU target/UAV.
    gpu_written: AtomicBool,
    /// Its `MTLTextureUsage`: render targets and shader writes need theirs.
    pub(crate) usage: u64,
    pub(crate) memory: usize,
    layout: Option<victory_formats::texture::Layout>,
    /// Per-subresource byte spans `(start, end)` in tiled memory (`slice * mips + mip`).
    spans: Vec<(usize, usize)>,
    /// The memory a look asks the write watch about (or sums), start and
    /// length: all of the layout's, or less of it with
    /// `VICTORY_METAL_DETILE_FAST=1` ([`watched_span`]). Length 0 without a layout.
    watched: (usize, usize),
    /// Per-subresource content hash last uploaded (0: never, 1: all zeros) and
    /// 64 KiB page numbers known unmapped from `take_split`.
    state: Mutex<RefreshState>,
    /// Frame of the last change check, and the checksum of the memory last
    /// uploaded (0: not yet).
    checked: AtomicU64,
    sum: AtomicU64,
    uploading: AtomicBool,
    /// In [`VIEWED`], and how many live descriptor-heap slots currently name it.
    listed: AtomicBool,
    /// mac (`VICTORY_METAL_UPLOAD_QUEUE=1`): in [`UNTRIED`] now, so that the
    /// other slots that name it do not queue it again.
    queued_untried: AtomicBool,
    live_slots: AtomicUsize,
    /// Last frame this texture was looked up or bound (`evict_unused` LRU).
    last_used: AtomicU64,
    /// Estimated GPU memory footprint in bytes (for cache budgeting).
    est_bytes: u64,
    /// The same with every level (`VICTORY_METAL_TEX_MIP_DROP` leaves some out).
    full_bytes: u64,
    /// The write watch on its memory, attached lazily while viewed (detached
    /// when `live_slots == 0` or `gpu_written` so dead textures leave `GUARDS`).
    tracked: Mutex<Option<crate::watch::Tracked>>,
    /// `0` = unattached, `1` = attached to write watch, `2` = untracked memory.
    tracked_state: AtomicU8,
    /// mac (`VICTORY_METAL_CPU_PICTURES=1`, [`super::cpu_pictures`]): the lists
    /// whose programs read it bring it up to date; false without the switch.
    pub(crate) picture: bool,
    turn: super::cpu_pictures::Turn,
    /// mac (`VICTORY_METAL_SMALL_LOOKS`, [`super::small_looks`]): every byte of
    /// it is compared, and it has the small ones' turns; false without the switch.
    small: bool,
    /// mac (as `small`): the frame a slot last took it in (`u64::MAX`: none
    /// did), and whether it is to be compared before the next submission.
    slot_took: AtomicU64,
    again: AtomicBool,
    /// Dense dirty bit in `crate::watch` (`u32::MAX` if none).
    tracked_bit: AtomicU32,
    /// An upload was tried (made, or failed: not tried again until the
    /// memory changes).
    tried: AtomicBool,
    /// Lowest mip level viewed by any SRV (or 0 once copied/default-viewed;
    /// `u8::MAX` before any view). Mips finer than this are skipped until viewed.
    min_viewed_mip: AtomicU8,
    /// Set when a new SRV lowers `min_viewed_mip` after initial upload so the
    /// newly exposed finer mips upload without waiting for a memory write.
    needs_mip_upload: AtomicBool,
    views: RwLock<HashMap<ViewKey, Object>>,
    /// Finest mip levels the title has that this texture leaves out
    /// (`VICTORY_METAL_TEX_MIP_DROP`, memory on small Macs): level `n` of the
    /// title is level `n - drop` here. `width`, `height` and `mips` stay the
    /// title's.
    pub(crate) drop: u32,
    /// Compute-writable twin for depth/stencil textures written through UAVs.
    twin: OnceLock<Option<DepthTwin>>,
    /// The frame the GPU last wrote it in, as a target or a copy's
    /// destination (`u64::MAX`: never).
    pub(crate) written: AtomicU64,
    /// mac (`VICTORY_METAL_MESH_PULL`, [`MetalTexture::depth_alone`]): how
    /// passes have used it as their depth attachment: 0 never, `u64::MAX`
    /// in a pass with a colour target, else one more than the frame of the
    /// first pass without.
    depth_use: AtomicU64,
    /// mac: its bits in the census of render targets that could go without
    /// shader write and pixel format views (`super::rt_usage`).
    pub(crate) census: AtomicU8,
    /// mac (`VICTORY_METAL_RT_LAZY_USAGE`): made without shader write and
    /// pixel format views, to be promoted at the first use that needs
    /// either ([`promote`]).
    lazy: Option<Lazy>,
    /// The texture it was promoted to: its views are that one's from then on.
    successor: OnceLock<Arc<MetalTexture>>,
    /// `VICTORY_MIPS_ON_CARD`: a mip handle's texture ([`for_handle`]), fed by
    /// the handles' uploads alone.
    pub(crate) card: bool,
}

#[cfg(test)]
thread_local! {
    /// Tests make lazy render targets on their own thread without the switch.
    pub(crate) static TEST_LAZY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests leave out mip levels on their own thread without `VICTORY_METAL_TEX_MIP_DROP`.
    static TEST_DROP: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

// Keep a synthetic target lazy even when the shipping profile is not.
#[cfg(test)]
pub(crate) fn lazily<T>(f: impl FnOnce() -> T) -> T {
    TEST_LAZY.with(|c| {
        let previous = c.replace(true);
        let made = f();
        c.set(previous);
        made
    })
}

/// Whether candidates are made lazily (`super::rt_usage::lazy`).
fn lazy_on() -> bool {
    #[cfg(test)]
    if TEST_LAZY.with(|c| c.get()) {
        return true;
    }
    super::rt_usage::lazy()
}

/// Where a lazily made texture is in `TEXTURES`, and the description its
/// promoted texture is made from.
struct Lazy {
    key: (MemoryKey, u64),
    desc: ResourceDesc,
}

#[derive(Default)]
struct RefreshState {
    hashes: Vec<u64>,
    /// Per-64 KiB page content hash within `[memory, memory + len)` (0: unknown,
    /// 1: all zeros / unmapped, >= 4: non-zero `hash_bytes`).
    page_hashes: Vec<u64>,
    unmapped: BTreeSet<usize>,
}

// SAFETY: the texture's memory address is only read; the handles are
// retained Metal objects.
unsafe impl Send for MetalTexture {}
// SAFETY: as above.
unsafe impl Sync for MetalTexture {}

impl MetalTexture {
    /// mac: its bytes for the "metal textures held" line: the estimate it
    /// was made with, else (made with none) width x height x depth or
    /// layers x samples x 4 bytes; mips not counted.
    fn bytes_guess(&self) -> u64 {
        if self.est_bytes != 0 {
            return self.est_bytes;
        }
        u64::from(self.width.max(1))
            * u64::from(self.height.max(1))
            * u64::from(self.depth_or_layers.max(1))
            * u64::from(self.samples.max(1))
            * 4
    }

    /// mac (`VICTORY_METAL_MESH_PULL`): notes a pass with this texture as its
    /// depth attachment, with colour targets (`colours`) or without, and
    /// says whether the pass's mesh draws may be pulled: only where the
    /// texture has never been the depth of a pass with a colour target, and
    /// was first a depth attachment two frames ago or more (a frame's
    /// depth-only pass comes before its colour passes).
    ///
    /// A pulled draw's positions are computed by a compute program, a mesh
    /// draw's by a mesh program converted with position invariance
    /// (`metal-bridge.sh` `msc_compat_flags`, 16), which on an M1 Max fuses
    /// a multiply and its add where the compute program rounds both: the
    /// depths differ by a unit in the last place (measured: 25,183 of
    /// 65,536 pixels of one triangle). A depth pre-pass drawn one way and
    /// its colour passes the other fail their depth tests in stripes. A
    /// depth target that only depth-only passes draw to (a shadow map) is
    /// read with a bias and takes either.
    pub(crate) fn depth_alone(&self, colours: bool) -> bool {
        if colours {
            self.depth_use.store(u64::MAX, Ordering::Relaxed);
            return false;
        }
        let now = crate::frame::current() + 1;
        match self.depth_use.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) | Err(u64::MAX) => false,
            Err(first) => now >= first + 2,
        }
    }
}

impl Drop for MetalTexture {
    fn drop(&mut self) {
        if self.census.load(Ordering::Relaxed) & super::rt_usage::CANDIDATE != 0 {
            super::rt_usage::note_gone(self.handle);
        }
        if let Ok(mut views) = self.views.write() {
            for (_, v) in views.drain() {
                if v.handle != 0 {
                    super::memory::bury(v.handle);
                }
            }
        }
        if self.handle != 0 {
            super::memory::bury(self.handle);
        }
    }
}

/// Textures by memory key and, for compressed ones, the format class: the
/// title reads one memory in block formats Metal makes no views between.
///
/// mac (from macbox-gdk 68188b2): in [`TEXTURE_SHARDS`] maps, each with a
/// lock of its own, by the 64 KiB page the memory starts in
/// ([`texture_shard`]). A key holds its memory's address, so every key is in
/// one map only, and what is in the maps together is what the one map held.
/// The threads syncing a heap look textures up side by side
/// ([`texture_of`]); with one lock each of them wrote the same lock word.
static TEXTURES: [RwLock<Option<TextureMap>>; TEXTURE_SHARDS] = [const { RwLock::new(None) }; TEXTURE_SHARDS];
const TEXTURE_SHARDS: usize = 64;
type TextureMap = HashMap<(MemoryKey, u64), Arc<MetalTexture>, crate::fast_keys::Keys>;
/// Secondary index from base memory address to `TEXTURES` keys for O(1) eviction.
static BY_MEMORY: Mutex<Option<HashMap<usize, Vec<(MemoryKey, u64)>>>> = Mutex::new(None);

/// The map of [`TEXTURES`] with the textures of the memory at `memory`.
#[inline]
fn texture_shard(memory: usize) -> &'static RwLock<Option<TextureMap>> {
    &TEXTURES[(memory >> 16) & (TEXTURE_SHARDS - 1)]
}

/// Evicts non-target `MetalTexture`s at `memory` from `TEXTURES` when no live
/// title `Resource` or placed texture remains at that address. Any live
/// descriptor heap slot or in-flight command buffer keeps its `Arc<MetalTexture>`
/// alive until overwritten or finished, and `Drop` defers Metal handle release
/// via `memory::bury`.
pub(crate) fn forget_at(memory: u64) {
    let memory = memory as usize;
    // Cheap negative lookup. Never wait for the shard with BY_MEMORY held.
    {
        let by = BY_MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        if !by.as_ref().is_some_and(|m| m.contains_key(&memory)) {
            return;
        }
    }
    let mut evicted = Vec::new();
    {
        // Match texture_of's lock order. Removing the index and then
        // waiting for the shard could evict a replacement under the same key.
        let mut map = texture_shard(memory).write().unwrap_or_else(|e| e.into_inner());
        let mut by = BY_MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(m), Some(bm)) = (map.as_mut(), by.as_mut()) else { return };
        let Some(keys) = bm.get_mut(&memory) else { return };
        keys.retain(|k| {
            if m.get(k).is_some_and(|t| t.target) {
                return true;
            }
            if let Some(t) = m.remove(k) {
                evicted.push(t);
            }
            false
        });
        if keys.is_empty() {
            bm.remove(&memory);
        }
    }
    drop(evicted);
}

/// mac: a "metal textures held" line at most every 5 s (from
/// [`evict_unused`]'s walk, so it costs a lock of [`REMADE`] and a sum):
/// what [`TEXTURES`] holds, the targets (render targets, depth, unordered
/// access: neither [`forget_at`] nor [`evict_unused`] lets them go) apart,
/// and what [`REMADE`] keeps (never emptied). Bytes are estimates: a
/// texture's tiled size, else width x height x depth or layers x samples x
/// 4 (`bytes_guess`). Log only, always on.
fn say_held(frame: u64, all_n: u64, target_n: u64, target_b: u64, live_b: u64, unused_b: u64, cold: usize) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed().as_secs() < 5) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let (remade_n, remade_b, remade_target) = {
        let r = REMADE.lock().unwrap_or_else(|e| e.into_inner());
        (r.len(), r.iter().map(|t| t.bytes_guess()).sum::<u64>(), r.iter().filter(|t| t.target).count())
    };
    let mib = |b: u64| b as f64 / 1048576.0;
    tracing::info!(
        "metal textures held (frame {frame}): in the map {all_n}, of them targets {target_n} ({:.0} MiB, kept for good), \
         others with live slots {:.0} MiB, others unused {:.0} MiB ({cold} cold); remade and kept {remade_n} ({:.0} MiB, {remade_target} targets)",
        mib(target_b),
        mib(live_b),
        mib(unused_b),
        mib(remade_b)
    );
}

/// Evicts cold, unreferenced non-target `MetalTexture`s (`live_slots == 0`) from
/// `TEXTURES`, releasing their backing slots in `tex_heaps` back to Metal.
pub(crate) fn evict_unused(frame: u64) {
    // mac: 256/64 MiB unused, 3 GiB in all, 30 frames, unless `VICTORY_TEX_EVICT_*` say otherwise.
    let super::evict_limits::Limits {
        unused_high,
        unused_low,
        total_high,
        min_age,
    } = super::evict_limits::get();
    let watch = super::evict_watch::on();
    if watch {
        super::evict_watch::report();
    }
    // mac: the targets' count and bytes, for the "metal textures held" line.
    let (mut target_n, mut target_b, mut all_n) = (0u64, 0u64, 0u64);
    let (live_b, unused_b, mut cands) = {
        let (mut lb, mut ub) = (0u64, 0u64);
        let mut cands: Vec<(u64, (MemoryKey, u64), usize, u64)> = Vec::new();
        // Map by map: a texture made or dropped meanwhile is counted in the next call.
        let mut any = false;
        for shard in &TEXTURES {
            let map = shard.read().unwrap_or_else(|e| e.into_inner());
            let Some(m) = map.as_ref() else { continue };
            any = true;
            for (&k, t) in m {
                all_n += 1;
                if t.target {
                    target_n += 1;
                    target_b += t.bytes_guess();
                    continue;
                }
                if t.live_slots.load(Ordering::Acquire) > 0 {
                    lb += t.est_bytes;
                } else {
                    ub += t.est_bytes;
                    let lu = t.last_used.load(Ordering::Relaxed);
                    if frame.saturating_sub(lu) >= min_age {
                        cands.push((lu, k, t.memory, t.est_bytes));
                    }
                }
            }
        }
        if !any {
            return;
        }
        (lb, ub, cands)
    };
    if std::env::var_os("VICTORY_METAL_MEMLOG").is_some() && frame.is_multiple_of(60) {
        tracing::info!(frame, live_mb = live_b >> 20, unused_mb = unused_b >> 20, cold = cands.len(), "metal textures: live slots / unused (evict_unused)");
    }
    say_held(frame, all_n, target_n, target_b, live_b, unused_b, cands.len());
    if (unused_b > unused_high || live_b + unused_b > total_high) && !cands.is_empty() {
        cands.sort_unstable_by_key(|&(lu, _, _, _)| lu);
        let mut rem_unused = unused_b;
        let mut evicted = Vec::new();
        // In the order of their last use, each under the lock of its memory's map.
        for (_, k, mem, sz) in cands {
            if rem_unused <= unused_low && live_b + rem_unused <= total_high {
                break;
            }
            let mut map = texture_shard(mem).write().unwrap_or_else(|e| e.into_inner());
            let Some(m) = map.as_mut() else { continue };
            let ok = m.get(&k).is_some_and(|t| {
                !t.target
                    && t.live_slots.load(Ordering::Acquire) == 0
                    && frame.saturating_sub(t.last_used.load(Ordering::Relaxed)) >= min_age
            });
            if ok && let Some(t) = m.remove(&k) {
                if watch {
                    super::evict_watch::evicted(k, t.gpu_written.load(Ordering::Relaxed), t.watch_info(frame));
                }
                rem_unused = rem_unused.saturating_sub(sz);
                // Still holding the shard. Once it is unlocked another
                // thread may insert this exact key into both tables.
                let mut by = BY_MEMORY.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(bm) = by.as_mut()
                    && let Some(v) = bm.get_mut(&mem)
                {
                    v.retain(|x| *x != k);
                    if v.is_empty() {
                        bm.remove(&mem);
                    }
                }
                evicted.push(t);
            }
        }
        drop(evicted);
    }
}
/// A viewed texture's place in [`VIEWED`].
///
/// mac (`VICTORY_METAL_VIEWED_FAST=1`, from macbox-gdk 9344fd0): with a copy
/// of its tracker's write-watch bit, kept while a look may pass the texture
/// over as long as the bit is clean: it was uploaded before, no finer mip
/// waits, and its memory has a tracker with a bit. A look then asks the bit
/// alone ([`ViewedEntry::kept_clean`]) and reads nothing of the texture (each
/// is somewhere else in memory; the reference counts over 30,000 viewed). The
/// bit is forgotten ([`ViewedEntry::keep`]) at the next look that reads the
/// texture and finds one of the three no longer so; a look reads it when the
/// kept bit says written, when none is kept, and every texture in the walk
/// that takes entries out ([`scan_all`]).
struct ViewedEntry {
    tex: Arc<MetalTexture>,
    /// `u32::MAX`: none kept.
    bit: AtomicU32,
}

impl ViewedEntry {
    fn new(tex: Arc<MetalTexture>) -> Self {
        Self { tex, bit: AtomicU32::new(u32::MAX) }
    }

    /// Keeps `bit` (its texture's tracker's now, `u32::MAX` for none) if a
    /// look may pass the entry over while it is clean (`passable`), else
    /// forgets the one kept.
    fn keep(&self, passable: bool, bit: u32) {
        let bit = if passable { bit } else { u32::MAX };
        if self.bit.load(Ordering::Relaxed) != bit {
            self.bit.store(bit, Ordering::Relaxed);
        }
    }

    /// What the kept bit says, asked of `clean` (`crate::watch::clean_bit`):
    /// `Some(true)` to pass the entry over, `Some(false)` written since its
    /// pages were taken, `None` with no bit kept.
    fn kept_clean(&self, clean: impl Fn(u32) -> bool) -> Option<bool> {
        match self.bit.load(Ordering::Relaxed) {
            u32::MAX => None,
            bit => Some(clean(bit)),
        }
    }
}

/// Textures a heap views: brought up to date before the frame's first
/// submission ([`refresh_viewed`]).
static VIEWED: RwLock<Vec<ViewedEntry>> = RwLock::new(Vec::new());
/// mac (`VICTORY_METAL_VIEWED_FAST=1`): the frame of the last walk through
/// [`VIEWED`] that took entries out, and the frames from one to the next.
static VIEWED_SWEPT: AtomicU64 = AtomicU64::new(0);
const SWEEP_FRAMES: u64 = 8;
/// mac (`VICTORY_METAL_VIEWED_FAST=1`, from macbox-gdk 9344fd0, c6b97b8): the
/// frames a texture no slot views keeps its place in [`VIEWED`] and its
/// tracker after its last use (a texture that leaves the heaps and comes back
/// within them costs no tracker made again and no first take of all its
/// pages), and the trackers dropped in one frame at most
/// ([`PENDING_DETACH`]).
const DETACH_AGE: u64 = 30;
const DETACHES_A_FRAME: usize = 32;
/// mac (`VICTORY_METAL_VIEWED_FAST=1`, from macbox-gdk c6b97b8): the trackers
/// of textures taken out of [`VIEWED`], waiting to be dropped
/// ([`DETACHES_A_FRAME`] a frame: each drop holds the guard lock and gives
/// its pages write access back, which the title's write faults wait for).
static PENDING_DETACH: Mutex<VecDeque<crate::watch::Tracked>> = Mutex::new(VecDeque::new());

/// Puts the drop of the trackers of `gone` (textures taken out of
/// [`VIEWED`]) off, and drops the [`DETACHES_A_FRAME`] waiting longest: how
/// many were put off and how many dropped.
fn detach_paced(gone: Vec<Arc<MetalTexture>>) -> (usize, usize) {
    let taken: Vec<crate::watch::Tracked> = gone.iter().filter_map(|t| t.take_tracked()).collect();
    // The textures go now (their Metal objects are buried); only the trackers wait.
    drop(gone);
    let deferred = taken.len();
    let dropping: Vec<crate::watch::Tracked> = {
        let mut waiting = PENDING_DETACH.lock().unwrap_or_else(|e| e.into_inner());
        waiting.extend(taken);
        let n = waiting.len().min(DETACHES_A_FRAME);
        waiting.drain(..n).collect()
    };
    let dropped = dropping.len();
    // With the queue's lock let go: each drop takes the guard lock.
    drop(dropping);
    super::streaming::add(super::streaming::C::DetachDeferred, deferred as u64);
    super::streaming::add(super::streaming::C::DetachDropped, dropped as u64);
    (deferred, dropped)
}
/// Newly bound CPU-fed textures that have not been uploaded yet, so a mid-frame
/// `sync_heaps` uploads them before the submission that first references them.
static HAS_UNTRIED: AtomicBool = AtomicBool::new(false);
static UNTRIED: Mutex<Vec<Arc<MetalTexture>>> = Mutex::new(Vec::new());
/// mac (from macbox-gdk 960466e; `VICTORY_METAL_UPLOAD_QUEUE=1`, off by
/// default, `super::streaming`): textures a slot views for the first time,
/// to join [`VIEWED`] at the next look through it ([`list_new_viewed`]), so
/// that the threads syncing a heap do not take `VIEWED`'s lock for writing
/// (which a look holds while it goes through the list).
static HAS_NEW_VIEWED: AtomicBool = AtomicBool::new(false);
static NEW_VIEWED: Mutex<Vec<Arc<MetalTexture>>> = Mutex::new(Vec::new());

/// Whether newly bound CPU-fed textures are waiting for their first upload.
pub(crate) fn has_untried() -> bool {
    HAS_UNTRIED.load(Ordering::Acquire)
}

/// Queues `t` for the upload before the next submission ([`refresh_untried`]).
/// With `VICTORY_METAL_UPLOAD_QUEUE=1` once, however many slots ask: a
/// texture the world streams in is named by several slots in one sync, and
/// each took the queue's lock and a place in it.
fn queue_untried(t: &Arc<MetalTexture>) {
    use super::streaming::{self, C, Switch};
    if streaming::on(Switch::UploadQueue) && t.queued_untried.swap(true, Ordering::AcqRel) {
        streaming::tick(C::QueuedAlready);
        return;
    }
    streaming::tick(C::Queued);
    UNTRIED.lock().unwrap_or_else(|e| e.into_inner()).push(t.clone());
    HAS_UNTRIED.store(true, Ordering::Release);
}

/// The queue's textures are taken (or given up for a whole look): each may
/// be queued again from here on. One queued between the taking and this is
/// in `taken` too, and is looked at with it.
fn unqueued(taken: &[Arc<MetalTexture>]) {
    for t in taken {
        t.queued_untried.store(false, Ordering::Release);
    }
}

/// `VICTORY_METAL_UPLOAD_QUEUE=1`: the textures viewed for the first time
/// since the last look join `viewed` (the caller holds its lock).
fn list_new_viewed(viewed: &mut Vec<ViewedEntry>) {
    if HAS_NEW_VIEWED.swap(false, Ordering::AcqRel) {
        viewed.extend(NEW_VIEWED.lock().unwrap_or_else(|e| e.into_inner()).drain(..).map(ViewedEntry::new));
    }
}

/// Records that an SRV (or copy/default view, `level = 0`) views mip `level`
/// and coarser on `t`. If a previously uploaded texture gains a finer viewed
/// mip, queues it for immediate upload before the next submission.
pub(crate) fn note_viewed_mip(t: &Arc<MetalTexture>, level: u32) {
    if t.target || t.card || t.gpu_written.load(Ordering::Relaxed) {
        return;
    }
    let lvl = level.min(255) as u8;
    let prev = t.min_viewed_mip.fetch_min(lvl, Ordering::AcqRel);
    if prev != u8::MAX && lvl < prev && t.tried.load(Ordering::Acquire) {
        t.needs_mip_upload.store(true, Ordering::Release);
        t.checked.store(u64::MAX, Ordering::Relaxed);
        queue_untried(t);
    }
}

/// Records that a live descriptor-heap slot now views `t` (and lists `t` in
/// [`VIEWED`] once if it is CPU-fed).
pub(crate) fn add_slot(t: &Arc<MetalTexture>) {
    if !t.target && !t.card {
        let f = crate::frame::current();
        if t.last_used.load(Ordering::Relaxed) != f {
            t.last_used.store(f, Ordering::Relaxed);
        }
        t.live_slots.fetch_add(1, Ordering::Relaxed);
        // mac (`VICTORY_METAL_UPLOAD_QUEUE=1`): a listed texture's flag is only
        // read, and one newly viewed waits for the next look in `NEW_VIEWED`.
        let later = super::streaming::on(super::streaming::Switch::UploadQueue);
        if !(later && t.listed.load(Ordering::Relaxed)) && !t.listed.swap(true, Ordering::Relaxed) {
            // Match the opt-in at create_srv. The texture itself is always listed.
            if crate::delivery_log::on() && !t.tried.load(Ordering::Relaxed) && !t.gpu_written.load(Ordering::Relaxed) {
                super::upload_stats::first_bound(t.memory);
            }
            if later {
                NEW_VIEWED.lock().unwrap_or_else(|e| e.into_inner()).push(t.clone());
                HAS_NEW_VIEWED.store(true, Ordering::Release);
                super::streaming::add(super::streaming::C::ListedAtLook, 1);
            } else {
                VIEWED.write().unwrap_or_else(|e| e.into_inner()).push(ViewedEntry::new(t.clone()));
                super::streaming::add(super::streaming::C::ListedAtSlot, 1);
            }
        }
        if !t.tried.load(Ordering::Relaxed) && !t.gpu_written.load(Ordering::Relaxed) {
            queue_untried(t);
        }
        if t.small && super::small_looks::is_back(t.slot_took.swap(f, Ordering::Relaxed), f) {
            look_again(t, f);
        }
    }
}

/// mac (`VICTORY_METAL_SMALL_LOOKS`, [`super::small_looks`]): `t`, uploaded
/// before, comes back into use in frame `frame`: it is compared before the
/// next submission, with the textures bound for the first time
/// ([`refresh_untried`]), looked at in this frame already or not. Not one
/// with a write watch, nor one that the lists that read it bring up to date.
fn look_again(t: &Arc<MetalTexture>, frame: u64) {
    if t.tried.load(Ordering::Relaxed)
        && t.tracked_state.load(Ordering::Relaxed) == 2
        && !t.gpu_written.load(Ordering::Relaxed)
        && !t.turn.is_lists(frame)
    {
        t.again.store(true, Ordering::Release);
        t.checked.store(u64::MAX, Ordering::Relaxed);
        queue_untried(t);
    }
}

/// Records that a live descriptor-heap slot stopped viewing `t`.
pub(crate) fn remove_slot(t: &MetalTexture) {
    if !t.target && !t.card {
        let f = crate::frame::current();
        if t.last_used.load(Ordering::Relaxed) != f {
            t.last_used.store(f, Ordering::Relaxed);
        }
        t.live_slots.fetch_sub(1, Ordering::Relaxed);
    }
}

struct UploadCmd {
    buf: Handle,
    offset: u64,
    row: u64,
    image: u64,
    tex: Handle,
    mip: u32,
    slice: u32,
    origin: [u32; 3],
    size: [u32; 3],
}

/// Dirty pages/checksum taken for one texture in Phase 1 before parallel detiling.
struct DirtyWork {
    tex: Arc<MetalTexture>,
    tracked: bool,
    tried: bool,
    copy: Vec<(usize, usize)>,
    zero: Vec<(usize, usize)>,
    sum: u64,
}

/// Both walks build the same list in viewed order. Keeping small pictures
/// in it preserves the ordinary 64 turns, including the atlas priority
/// window. Removing them can make every turn inspect a large texture,
/// which requires reading the entire backing even for a sampled checksum.
struct Rotation {
    ordinary: Vec<usize>,
    separate: Vec<usize>,
    shared_small: usize,
    mode: SmallMode,
}

impl Rotation {
    fn new() -> Self {
        Self { ordinary: Vec::new(), separate: Vec::new(), shared_small: 0, mode: super::small_looks::mode() }
    }

    #[inline]
    fn push(&mut self, index: usize, small: bool) {
        if small {
            if self.mode != SmallMode::Shared {
                self.separate.push(index);
                return;
            }
            self.shared_small += 1;
        }
        self.ordinary.push(index);
    }

    fn check(self, viewed: &[ViewedEntry], out: &mut Vec<Arc<MetalTexture>>) {
        check_untracked(viewed, &self.ordinary, out);
        match self.mode {
            SmallMode::Shared => super::small_looks::viewed(self.shared_small, self.ordinary.len()),
            SmallMode::Separate(0) => {}
            SmallMode::Separate(n) => check_small(viewed, &self.separate, n, out),
        }
    }
}

/// Viewed textures of untracked memory whose checksum is taken in one
/// frame, in turn.
pub(super) const CHECKS_PER_FRAME: usize = 64;
static NEXT_CHECK: AtomicU64 = AtomicU64::new(0);

/// Reserve the next window in the current list, separately for each
/// rotation. A lifetime count modulo the current length can stand still:
/// after N looks at N entries, adding one entry per look always sends
/// (N + i) * quota back to slot zero. Save a bounded position instead.
/// The low bits count looks modulo four for the independent atlas check.
fn reserve_window(cursor: &AtomicU64, len: usize, quota: usize) -> (usize, bool) {
    if len == 0 || quota == 0 {
        return (0, false);
    }
    let mut state = cursor.load(Ordering::Relaxed);
    loop {
        let position = (state >> 2) as usize;
        let start = if position < len { position } else { 0 };
        // The position is a Vec<usize> offset and quota is at most 4096.
        let end = start + quota;
        let next = if end >= len { end % len } else { end };
        let update = ((next as u64) << 2) | ((state + 1) & 3);
        match cursor.compare_exchange_weak(state, update, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return (start, state & 3 == 0),
            Err(current) => state = current,
        }
    }
}

/// What a look at a texture's memory begins with
/// ([`MetalTexture::look_begin`]): the memory, whether an upload was tried
/// before, and whether a finer mip waits for its upload.
#[derive(Clone, Copy)]
struct Look {
    memory: usize,
    len: usize,
    tried: bool,
    mip_needed: bool,
    /// mac ([`super::cpu_pictures`], [`super::small_looks`]): of memory with
    /// no write watch, every byte is compared and not a sample.
    whole: bool,
}

/// mac (from macbox-gdk 25076a8, 60c3ac4; `VICTORY_METAL_TAKE_DIRTY_BATCH=1`,
/// off by default, `super::streaming`): [`MetalTexture::take_dirty`] of the
/// textures `todo` in frame `frame`, the work in `todo`'s order, with the
/// dirty pages of the tracked ones taken together
/// (`crate::watch::Tracked::take_many`): one hold of the guard lock for up to
/// 1,024 pages, a page several textures hold guarded once, and pages next to
/// each other in one protection call, where each texture's take holds the
/// lock and protects its pages on its own (in the world 400-900 textures a
/// frame, 8-10 microseconds each).
///
/// Each texture goes through its own take's steps in their order: the look
/// begun, its tracker made, nothing for a tracker that is clean, its pages
/// taken, nothing if none changed, then `uploading` claimed, the pages put
/// back if another upload of it runs. Only the takes are made in one call.
///
/// Taken one by one all the same (counted, `streaming::C::TakeAlone`):
///
/// - every texture, where another switch decides something per take
///   (`crate::watch::take_many_allowed`: `VICTORY_HOT_OPEN`,
///   `VICTORY_NMT_PAGES`), or the look is of one texture;
/// - a texture of memory with no write watch (its checksum is taken);
/// - a texture whose tracker another thread holds now (a copy's source
///   refreshed while a list records, [`MetalTexture::refresh_now`]): this
///   thread holds the trackers of the batch until its takes are made, and
///   never waits for one more with them held, so that two looks cannot wait
///   for each other. It is taken after the batch.
fn take_dirty_batch(frame: u64, todo: &[&Arc<MetalTexture>]) -> Vec<DirtyWork> {
    use super::streaming::{self, C};
    let alone = |reason: C| -> Vec<DirtyWork> {
        streaming::add(C::TakeAlone, todo.len() as u64);
        streaming::add(reason, todo.len() as u64);
        todo.iter().filter_map(|t| t.take_dirty(frame)).collect()
    };
    if !crate::watch::take_many_allowed() {
        return alone(C::TakeAloneSwitch);
    }
    if todo.len() < 2 {
        return alone(C::TakeAloneOne);
    }
    // Each look begun and its tracker made with no texture's lock held.
    let looks: Vec<Option<(Look, bool)>> = todo
        .iter()
        .map(|t| {
            let look = t.look_begin(frame, false)?;
            Some((look, t.ensure_tracked()))
        })
        .collect();
    let mut work: Vec<Option<DirtyWork>> = todo.iter().map(|_| None).collect();
    let mut later: Vec<(usize, C)> = Vec::new();
    {
        let mut asked: Vec<(usize, Look, std::sync::MutexGuard<'_, Option<crate::watch::Tracked>>)> = Vec::new();
        for (at, looked) in looks.iter().enumerate() {
            let Some((look, tracked)) = *looked else { continue };
            if !tracked {
                later.push((at, C::TakeAloneUntracked));
                continue;
            }
            let guard = match todo[at].tracked.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    later.push((at, C::TakeAloneBusy));
                    continue;
                }
            };
            // As its own take: nothing with no tracker (detached since), or with a clean one.
            let Some(tracker) = guard.as_ref() else { continue };
            if look.tried && !look.mip_needed && tracker.clean() {
                continue;
            }
            asked.push((at, look, guard));
        }
        let mut reqs: Vec<(&crate::watch::Tracked, usize, usize)> = Vec::with_capacity(asked.len());
        let mut which: Vec<usize> = Vec::with_capacity(asked.len());
        for (k, (_, look, guard)) in asked.iter().enumerate() {
            // (There: seen above under this lock, held since.)
            if let Some(tracker) = guard.as_ref() {
                reqs.push((tracker, look.memory, look.memory + look.len));
                which.push(k);
            }
        }
        if !reqs.is_empty() {
            let taken = crate::watch::Tracked::take_many(&reqs);
            streaming::add(C::TakeBatches, 1);
            streaming::add(C::TakeBatched, reqs.len() as u64);
            for (k, (copy, zero)) in which.into_iter().zip(taken) {
                let (at, look, guard) = &asked[k];
                let t = todo[*at];
                if look.tried && !look.mip_needed && copy.is_empty() && zero.is_empty() {
                    continue;
                }
                if t.uploading.swap(true, Ordering::Acquire) {
                    if look.mip_needed {
                        t.needs_mip_upload.store(true, Ordering::Release);
                    }
                    if let Some(tracker) = guard.as_ref() {
                        tracker.retry(&copy);
                        tracker.retry(&zero);
                    }
                    continue;
                }
                work[*at] = Some(DirtyWork { tex: t.clone(), tracked: true, tried: look.tried, copy, zero, sum: 0 });
            }
        }
    }
    // The rest with no tracker held: a wait for one is a wait for its holder alone.
    for (at, reason) in later {
        streaming::add(C::TakeAlone, 1);
        streaming::add(reason, 1);
        let Some((look, _)) = &looks[at] else { continue };
        if let Some((tracked, tried, copy, zero, sum)) = todo[at].take_dirty_looked(look) {
            work[at] = Some(DirtyWork { tex: todo[at].clone(), tracked, tried, copy, zero, sum });
        }
    }
    work.into_iter().flatten().collect()
}

/// Records into `stream` the uploads viewed textures need in frame `frame`:
/// every currently-bound texture never tried, every one the write watch saw
/// written, and of the rest (untracked memory) the next [`CHECKS_PER_FRAME`]
/// in turn whose checksum changed; the staging memory to keep until the GPU
/// has run it.
/// Uploads any newly bound CPU-fed textures queued by mid-frame `sync_heaps`
/// that have not been tried yet in `frame`.
pub(crate) fn refresh_untried(frame: u64, stream: &mut Stream) -> Vec<Staging> {
    if !HAS_UNTRIED.swap(false, Ordering::AcqRel) {
        return Vec::new();
    }
    // mac: its time and textures, for the upload split's line (`super::upload_stats`).
    let started = std::time::Instant::now();
    let stagings = refresh_untried_taken(frame, stream);
    super::upload_stats::since(Stat::UntriedNs, started);
    stagings
}

fn refresh_untried_taken(frame: u64, stream: &mut Stream) -> Vec<Staging> {
    let todo: Vec<Arc<MetalTexture>> = {
        let mut q = UNTRIED.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q)
    };
    if super::streaming::on(super::streaming::Switch::UploadQueue) {
        unqueued(&todo);
    }
    // mac (`VICTORY_METAL_BG_NO_WAIT=1`): a background look the submission
    // left running takes its pages first if it goes through one of these.
    background::wait_if_shared(&todo);
    // mac (`VICTORY_METAL_SMALL_LOOKS`): small pictures that came back into use, counted.
    let mut back = 0;
    let mut wanted = |t: &MetalTexture| {
        let again = t.again.swap(false, Ordering::AcqRel);
        back += u64::from(again);
        (again || !t.tried.load(Ordering::Relaxed) || t.needs_mip_upload.load(Ordering::Acquire)) && !t.gpu_written.load(Ordering::Relaxed)
    };
    let mut work: Vec<DirtyWork> = Vec::new();
    if super::streaming::on(super::streaming::Switch::TakeDirtyBatch) {
        // mac (`VICTORY_METAL_TAKE_DIRTY_BATCH=1`): the same textures, their dirty pages taken together.
        let picked: Vec<&Arc<MetalTexture>> = todo.iter().filter(|t| wanted(t)).collect();
        work = take_dirty_batch(frame, &picked);
    } else {
        for t in todo {
            if wanted(&t)
                && let Some(dw) = t.take_dirty(frame)
            {
                work.push(dw);
            }
        }
    }
    super::small_looks::back(back);
    if work.is_empty() {
        return Vec::new();
    }
    super::upload_stats::add(Stat::UntriedTextures, work.len() as u64);
    super::upload_stats::add(Stat::UntriedFirst, work.iter().filter(|dw| !dw.tried).count() as u64);
    detile_in_turn(&work, stream)
}

/// The second phase of a look at the queued textures: `work` detiled, each
/// thread's share in turn, the uploads recorded into `stream`.
fn detile_in_turn(work: &[DirtyWork], stream: &mut Stream) -> Vec<Staging> {
    if work.len() >= 2 {
        let workers = work.len().min(rayon::current_num_threads().clamp(2, 8));
        let mut buckets: Vec<Vec<&DirtyWork>> = (0..workers).map(|_| Vec::new()).collect();
        for (i, dw) in work.iter().enumerate() {
            buckets[i % workers].push(dw);
        }
        let results: Vec<(Vec<UploadCmd>, Option<Staging>)> = buckets
            .into_par_iter()
            .map(|slice| {
                let mut cmds = Vec::new();
                let mut batch = StagingBatch::default();
                detile_bucket(&slice, &mut cmds, &mut batch);
                (cmds, batch.finish())
            })
            .collect();
        let mut stagings = Vec::new();
        for (cmds, staging) in results {
            super::upload_stats::add(Stat::Commands, cmds.len() as u64);
            for c in cmds {
                stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
            }
            if let Some(s) = staging {
                stagings.push(s);
            }
        }
        stagings
    } else {
        let mut cmds = Vec::new();
        let mut batch = StagingBatch::default();
        detile_bucket(&work.iter().collect::<Vec<_>>(), &mut cmds, &mut batch);
        super::upload_stats::add(Stat::Commands, cmds.len() as u64);
        for c in cmds {
            stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
        }
        batch.finish().into_iter().collect()
    }
}

/// The second phase for the textures one of its threads goes through
/// (`works`): each detiled into `batch`, its uploads added to `cmds`.
///
/// mac (`VICTORY_METAL_DIRECT_READ=1`, from macbox-gdk 9344fd0, 960466e,
/// `detile_dirty_with_map` and `wrapped_spans_batch`): inside one
/// `crate::watch::with_metal_physical_read` for all of them, the
/// reservations looked up once and the wraps over the textures that lie in
/// one taken under one hold of the wraps' lock; each texture then reads
/// itself what a wrap holds ([`copy_title_bytes`]). A texture outside every
/// reservation gets no wraps: all of it is read through the kernel.
fn detile_bucket(works: &[&DirtyWork], cmds: &mut Vec<UploadCmd>, batch: &mut StagingBatch) {
    if !super::streaming::on(super::streaming::Switch::DirectRead) {
        for dw in works {
            dw.tex.detile_dirty(dw, cmds, batch);
        }
        return;
    }
    crate::watch::with_metal_physical_read(|reserved| {
        let ranges: Vec<(usize, usize)> = works
            .iter()
            .map(|dw| {
                let len = dw.tex.layout.as_ref().map_or(0, |l| l.size as usize);
                if reserved.holds(dw.tex.memory, len) { (dw.tex.memory, dw.tex.memory + len) } else { (0, 0) }
            })
            .collect();
        let wraps = super::memory::wrapped_spans_batch(&ranges);
        for (dw, wraps) in works.iter().zip(&wraps) {
            dw.tex.detile_dirty_inner(dw.tracked, dw.tried, &dw.copy, &dw.zero, dw.sum, cmds, batch, Some(wraps));
        }
    });
}

/// `VICTORY_METAL_UPLOAD_BUDGET_MB` in bytes; 0 when unset.
fn upload_budget() -> u64 {
    static B: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *B.get_or_init(|| {
        let mb = std::env::var("VICTORY_METAL_UPLOAD_BUDGET_MB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        if mb > 0 {
            tracing::info!(mb, "metal: texture uploads looked at a frame capped (VICTORY_METAL_UPLOAD_BUDGET_MB)");
        }
        mb << 20
    })
}

/// The walk through the viewed textures (`viewed`, its lock held for
/// writing) in frame `frame` that takes out the entries no slot views and
/// those the GPU writes (`detach`: the ones with a tracker to drop), and
/// adds to `out` the textures to look at: never tried, written as the write
/// watch says, and of those with no write watch the next
/// [`CHECKS_PER_FRAME`] in turn.
///
/// mac (`fast`: `VICTORY_METAL_VIEWED_FAST=1`): a texture no slot views
/// keeps its place for [`DETACH_AGE`] frames after its last use (not looked
/// at meanwhile; its tracker goes on marking what the title writes), unless
/// only this list still holds it; and each entry's bit is kept or forgotten
/// as the texture is found ([`ViewedEntry::keep`]).
fn scan_all(viewed: &mut Vec<ViewedEntry>, frame: u64, fast: bool, out: &mut Vec<Arc<MetalTexture>>, detach: &mut Vec<Arc<MetalTexture>>) {
    let mut rotation = Rotation::new();
    let mut i = 0usize;
    while i < viewed.len() {
        let t = &viewed[i].tex;
        let unviewed = t.live_slots.load(Ordering::Relaxed) == 0;
        let gpu_written = t.gpu_written.load(Ordering::Relaxed);
        if fast
            && unviewed
            && !gpu_written
            && frame.saturating_sub(t.last_used.load(Ordering::Relaxed)) < DETACH_AGE
            && Arc::strong_count(t) > 1
        {
            i += 1;
            continue;
        }
        if unviewed || gpu_written {
            let t = viewed.swap_remove(i).tex;
            t.listed.store(false, Ordering::Release);
            // Re-check in case `add_slot` raced before `listed` cleared.
            if t.live_slots.load(Ordering::Acquire) > 0 && !t.gpu_written.load(Ordering::Relaxed) {
                if !t.listed.swap(true, Ordering::AcqRel) {
                    viewed.push(ViewedEntry::new(t));
                }
            } else if t.tracked_state.load(Ordering::Relaxed) == 1 {
                detach.push(t);
            }
            continue;
        }
        let e = &viewed[i];
        let tried = t.tried.load(Ordering::Relaxed) && !t.needs_mip_upload.load(Ordering::Acquire);
        match t.tracked_state.load(Ordering::Relaxed) {
            0 => {
                e.keep(false, u32::MAX);
                out.push(t.clone());
            }
            1 => {
                let bit = t.tracked_bit.load(Ordering::Relaxed);
                let clean = bit != u32::MAX && crate::watch::clean_bit(Some(bit));
                e.keep(fast && tried, bit);
                if !tried || !clean {
                    out.push(t.clone());
                }
            }
            _ => {
                e.keep(false, u32::MAX);
                if !tried {
                    out.push(t.clone());
                } else {
                    rotation.push(i, t.small);
                }
            }
        }
        i += 1;
    }
    rotation.check(viewed, out);
}

/// mac (`VICTORY_METAL_VIEWED_FAST=1`, from macbox-gdk 9344fd0): the walk
/// through the viewed textures (`viewed`, its lock held for reading) between
/// two of [`scan_all`]: an entry whose kept bit is clean is passed over,
/// nothing of its texture read; the others are read as [`scan_all`] reads
/// them, but that none is taken out: a texture no slot views or the GPU
/// writes is left where it is, not looked at.
fn scan_kept(viewed: &[ViewedEntry], out: &mut Vec<Arc<MetalTexture>>) {
    let mut rotation = Rotation::new();
    let mut passed = 0u64;
    for (i, e) in viewed.iter().enumerate() {
        if e.kept_clean(|bit| crate::watch::clean_bit(Some(bit))) == Some(true) {
            passed += 1;
            continue;
        }
        let t = &e.tex;
        if t.live_slots.load(Ordering::Relaxed) == 0 || t.gpu_written.load(Ordering::Relaxed) {
            continue;
        }
        let tried = t.tried.load(Ordering::Relaxed) && !t.needs_mip_upload.load(Ordering::Acquire);
        match t.tracked_state.load(Ordering::Relaxed) {
            0 => {
                e.keep(false, u32::MAX);
                out.push(t.clone());
            }
            1 => {
                let bit = t.tracked_bit.load(Ordering::Relaxed);
                let clean = bit != u32::MAX && crate::watch::clean_bit(Some(bit));
                e.keep(tried, bit);
                if !tried || !clean {
                    out.push(t.clone());
                }
            }
            _ => {
                e.keep(false, u32::MAX);
                if !tried {
                    out.push(t.clone());
                } else {
                    rotation.push(i, t.small);
                }
            }
        }
    }
    super::streaming::add(super::streaming::C::ViewedPassed, passed);
    rotation.check(viewed, out);
}

/// The viewed textures with no write watch at the last look, and the most
/// since [`untracked_line`] (log only).
static UNTRACKED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// How long a change of such a texture may wait to be seen.
pub(crate) fn untracked_line() -> String {
    let (now, most) = (UNTRACKED[0].load(Ordering::Relaxed), UNTRACKED[1].swap(0, Ordering::Relaxed));
    format!(
        "{now} at the last look, {most} at most; {CHECKS_PER_FRAME} are checked a look, so each every {} looks",
        most.div_ceil(CHECKS_PER_FRAME)
    )
}

fn first_scene_window(first: &AtomicU64, frame: u64, draws: u64) -> bool {
    const UNSET: u64 = u64::MAX;
    let mut start = first.load(Ordering::Relaxed);
    if start == UNSET {
        if draws < 2000 {
            return false;
        }
        start = match first.compare_exchange(UNSET, frame, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => frame,
            Err(actual) => actual,
        };
    }
    frame >= start && frame - start < 64
}

/// A background look can precede the CPU's first nonzero write. Remember
/// one already checked blank atlas for that frame only. The ordinary sweep
/// and its full check stay responsible for all later or non-prefix writes.
struct BlankAtlas {
    frame: u64,
    texture: std::sync::Weak<MetalTexture>,
    remaining: u8,
}

static BLANK_ATLAS: Mutex<Option<BlankAtlas>> = Mutex::new(None);
static BLANK_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

fn blank_candidate(t: &MetalTexture, frame: u64) -> bool {
    t.checked.load(Ordering::Relaxed) == frame
        && t.tried.load(Ordering::Relaxed)
        && t.live_slots.load(Ordering::Relaxed) != 0
        && t.tracked_state.load(Ordering::Relaxed) == 2
        && !t.target && !t.gpu_written.load(Ordering::Relaxed)
        && !t.uploading.load(Ordering::Acquire)
        && t.state.try_lock().is_ok_and(|s| s.hashes.as_slice() == [1])
}

fn watch_blank(frame: u64, todo: &[Arc<MetalTexture>]) {
    if !verify_early() || background::no_wait() || upload_budget() != 0 {
        return;
    }
    let Some(shape) = verification_shape() else { return };
    if let Some(t) = choose_blank(frame, todo, shape) {
        arm_blank(frame, t);
    }
}

fn choose_blank(frame: u64, todo: &[Arc<MetalTexture>], shape: (u32, u32, u64)) -> Option<&Arc<MetalTexture>> {
    // Shape does not establish identity. Rotate ties between blank views.
    let mut matches = todo.iter().take(1024).filter(|t| verify_shape_matches(t, Some(shape)) && blank_candidate(t, frame));
    let first = matches.next()?;
    let Some(second) = matches.next() else { return Some(first) };
    let more: Vec<_> = [first, second].into_iter().chain(matches).collect();
    Some(more[frame as usize % more.len()])
}

fn arm_blank(frame: u64, t: &Arc<MetalTexture>) {
    let mut slot = BLANK_ATLAS.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|a| a.frame >= frame) {
        return;
    }
    *slot = Some(BlankAtlas { frame, texture: Arc::downgrade(t), remaining: 12 });
    BLANK_FRAME.store(frame, Ordering::Release);
}

pub(crate) fn order_first_scene(frame: u64) -> Option<std::sync::MutexGuard<'static, ()>> {
    // Begin before taking a completed background look. Otherwise a second
    // caller can queue a freshly written atlas before the older blank copy.
    ((verify_early() || blank_pending(frame)) && verification_shape().is_some() && !background::no_wait() && upload_budget() == 0)
        .then(hold_first_scene)
}

fn hold_first_scene() -> std::sync::MutexGuard<'static, ()> {
    static ORDER: Mutex<()> = Mutex::new(());
    ORDER.lock().unwrap_or_else(|e| e.into_inner())
}

/// A cheap gate for the submission lock. Clear only after the upload has
/// been enqueued. A failed refresh can be retried within the original budget.
pub(crate) fn blank_pending(frame: u64) -> bool {
    frame != u64::MAX && BLANK_FRAME.load(Ordering::Acquire) == frame
}

pub(crate) fn blank_queued(frame: u64) {
    let _ = BLANK_FRAME.compare_exchange(frame, u64::MAX, Ordering::AcqRel, Ordering::Relaxed);
}

fn prefix_written(at: usize, len: usize) -> bool {
    // A small read is just a hint. A failed read cannot force an upload.
    const BYTES: usize = 64 * 1024;
    TILED.with(|buf| {
        let mut bytes = buf.borrow_mut();
        let len = len.min(BYTES);
        if bytes.len() < len {
            bytes.resize(len, 0);
        }
        let dst = &mut bytes[..len];
        len > 0 && crate::host::read_into(at as *const u8, dst) && dst.iter().any(|&b| b != 0)
    })
}

/// Check only after joining the background upload and before queueing the
/// drawing commands. Revalidate the live view without retaining the texture
/// between submissions. No host reads while holding a descriptor lock.
pub(crate) fn written_blank(frame: u64, _ordered: &std::sync::MutexGuard<'_, ()>) -> Option<Arc<MetalTexture>> {
    if !blank_pending(frame) {
        return None;
    }
    let (t, last) = {
        let mut slot = BLANK_ATLAS.lock().unwrap_or_else(|e| e.into_inner());
        let atlas = slot.as_mut()?;
        if atlas.frame != frame || atlas.remaining == 0 {
            return None;
        }
        let Some(t) = atlas.texture.upgrade() else {
            blank_queued(frame);
            return None;
        };
        atlas.remaining -= 1;
        (t, atlas.remaining == 0)
    };
    // On the last attempt, let the ordinary full checksum catch writes
    // outside the prefix. The submission guard is still held through enqueue.
    if last {
        blank_queued(frame);
    }
    if !blank_candidate(&t, frame) || (!last && !prefix_written(t.watched.0, t.watched.1)) || !blank_candidate(&t, frame) {
        return None;
    }
    Some(t)
}

fn verify_early() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static FIRST: AtomicU64 = AtomicU64::new(u64::MAX);
    if !*ENABLED.get_or_init(|| crate::switch::on("VICTORY_METAL_VERIFY_FIRST_SCENE")) {
        return false;
    }
    let (frame, draws) = crate::queue::last_presented();
    first_scene_window(&FIRST, frame, draws)
}

/// Of the viewed textures with no write watch (`untracked`, their places in
/// `viewed`), the next [`CHECKS_PER_FRAME`] in turn join `out`: their
/// checksum is taken this frame.
fn check_untracked(viewed: &[ViewedEntry], untracked: &[usize], out: &mut Vec<Arc<MetalTexture>>) {
    UNTRACKED[0].store(untracked.len(), Ordering::Relaxed);
    UNTRACKED[1].fetch_max(untracked.len(), Ordering::Relaxed);
    if untracked.is_empty() {
        return;
    }
    let (start, priority) = reserve_window(&NEXT_CHECK, untracked.len(), CHECKS_PER_FRAME);
    let ordinary = CHECKS_PER_FRAME.min(untracked.len());
    let frame = crate::frame::current();
    for at in super::small_looks::turn(start, ordinary, untracked.len()) {
        let t = &viewed[untracked[at]].tex;
        // mac (`super::cpu_pictures`): the lists that read it look at it, later than this look.
        if !t.turn.is_lists(frame) {
            out.push(t.clone());
        }
    }
    // Keep the normal scan and round-robin priority check intact. Between
    // priority checks, only during the first scene, inspect the first 1,024
    // untracked entries for one exact match outside the ordinary window.
    if ordinary == untracked.len() {
        return;
    }
    if let Some(shape) = verification_shape() {
        if !priority {
            static EARLY_CURSOR: AtomicUsize = AtomicUsize::new(0);
            if verify_early() {
                let next = EARLY_CURSOR.load(Ordering::Relaxed);
                if let Some((slot, tex)) = priority_check(viewed, untracked, start, next, shape, 1024) {
                    EARLY_CURSOR.store(slot + 1, Ordering::Relaxed);
                    out.push(tex.clone());
                }
            }
            return;
        }
        static CURSOR: AtomicUsize = AtomicUsize::new(0);
        let next = CURSOR.load(Ordering::Relaxed);
        let candidate = priority_check(viewed, untracked, start, next, shape, untracked.len());
        if let Some((slot, tex)) = candidate {
            CURSOR.store(slot + 1, Ordering::Relaxed);
            out.push(tex.clone());
        }
    }
}

/// mac (`VICTORY_METAL_SMALL_LOOKS`, [`super::small_looks`]): of the viewed
/// small pictures with no write watch (`small`, their places in `viewed`),
/// the ones whose turn it is join `out`.
fn check_small(viewed: &[ViewedEntry], small: &[usize], n: usize, out: &mut Vec<Arc<MetalTexture>>) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    super::small_looks::viewed(small.len(), 0);
    let (start, _) = reserve_window(&NEXT, small.len(), n);
    let frame = crate::frame::current();
    for at in super::small_looks::turn(start, n, small.len()) {
        let t = &viewed[small[at]].tex;
        // As in `check_untracked`: the lists that read it look at it.
        if !t.turn.is_lists(frame) {
            out.push(t.clone());
        }
    }
}

fn priority_check<'a>(
    viewed: &'a [ViewedEntry],
    untracked: &[usize],
    start: usize,
    cursor: usize,
    shape: (u32, u32, u64),
    limit: usize,
) -> Option<(usize, &'a Arc<MetalTexture>)> {
    let n = untracked.len();
    if n <= CHECKS_PER_FRAME {
        return None;
    }
    let span = n.min(limit);
    // Turn within the priority span. The excluded ordinary window
    // still wraps at the full length, even when only a prefix is scanned.
    let first = start % n;
    let end = first + CHECKS_PER_FRAME;
    let wrapped = end.saturating_sub(n);
    for i in super::small_looks::turn(cursor, span, span) {
        if i < wrapped || (first..end).contains(&i) {
            continue;
        }
        let t = &viewed[untracked[i]].tex;
        if t.format == shape.2 && verify_shape_matches(t, Some(shape)) {
            return Some((i, t));
        }
    }
    None
}

pub(crate) fn refresh_viewed(frame: u64, stream: &mut Stream) -> Vec<Staging> {
    refresh_viewed_as(frame, stream, false)
}

/// mac (`VICTORY_METAL_CPU_PICTURES=1`, [`super::cpu_pictures`]): records into
/// `stream`, which runs in front of a list that reads `pictures`, the uploads
/// that bring them up to date; the staging memory to keep until the GPU has
/// run it. One caller at a time (the submission, under the queue's lock).
pub(crate) fn refresh_for_list(pictures: &[Arc<MetalTexture>], stream: &mut Stream) -> Option<Staging> {
    let frame = crate::frame::current();
    let (mut cmds, mut batch) = (Vec::new(), StagingBatch::default());
    for t in pictures {
        let (started, before) = (std::time::Instant::now(), cmds.len());
        t.take_for_list(frame, &mut cmds, &mut batch);
        super::cpu_pictures::compared(t.watched.1 as u64, cmds.len() > before, started);
    }
    for c in cmds {
        stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
    }
    batch.finish()
}

/// [`refresh_viewed`]; `background` for the look begun at a present
/// (`VICTORY_METAL_BG_REFRESH=1`, [`background`]): the textures bound since
/// stay listed for the next submission's own look ([`refresh_untried`]), which
/// a thread syncing the heaps meanwhile adds to.
fn refresh_viewed_as(frame: u64, stream: &mut Stream, background: bool) -> Vec<Staging> {
    let queue_once = super::streaming::on(super::streaming::Switch::UploadQueue);
    // mac (`VICTORY_METAL_VIEWED_FAST=1`, `super::streaming`).
    let fast = super::streaming::on(super::streaming::Switch::ViewedFast);
    // mac (`VICTORY_METAL_SMALL_LOOKS`): small pictures that came back into use are in the queue too.
    let small = super::small_looks::enabled();
    // mac (`VICTORY_METAL_VIEWED_FAST=1`): the textures of the queue given up
    // below that a walk by the kept bits may pass over.
    let mut waiting: Vec<Arc<MetalTexture>> = Vec::new();
    if !background && HAS_UNTRIED.swap(false, Ordering::AcqRel) {
        if queue_once || fast || small {
            // Before the newly viewed are listed below: a texture queued before
            // this was listed (or set to be) before it was queued (`add_slot`),
            // so the look finds it in `VIEWED`.
            let given_up = std::mem::take(&mut *UNTRIED.lock().unwrap_or_else(|e| e.into_inner()));
            if queue_once {
                unqueued(&given_up);
            }
            if fast || small {
                // But a texture uploaded before that waits for a finer mip
                // (`note_viewed_mip`): its entry may keep a clean bit, and the
                // walk reads nothing more of it. It is looked at from here. (One
                // never uploaded has no bit kept: the walk reads it.)
                let mut back = 0;
                waiting = given_up
                    .into_iter()
                    .filter(|t| {
                        let again = t.again.swap(false, Ordering::AcqRel);
                        back += u64::from(again);
                        t.tried.load(Ordering::Relaxed)
                            && (again || t.needs_mip_upload.load(Ordering::Acquire))
                            && !t.gpu_written.load(Ordering::Relaxed)
                    })
                    .collect();
                super::small_looks::back(back);
            }
        } else {
            UNTRIED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
    // mac: its parts' times and counts, for the upload split's line (`super::upload_stats`).
    let scanned = std::time::Instant::now();
    // mac (`VICTORY_METAL_VIEWED_FAST=1`): every `SWEEP_FRAMES` frames the walk
    // that takes entries out, under the list's lock for writing as without the
    // switch; in the frames between, the walk by the kept bits under the lock
    // for reading, which the threads syncing a heap do not wait for.
    let sweep = !fast || {
        let last = VIEWED_SWEPT.load(Ordering::Relaxed);
        let due = frame < last || frame - last >= SWEEP_FRAMES;
        if due {
            VIEWED_SWEPT.store(frame, Ordering::Relaxed);
        }
        due
    };
    let (todo, to_detach): (Vec<Arc<MetalTexture>>, Vec<Arc<MetalTexture>>) = if sweep {
        let mut viewed = VIEWED.write().unwrap_or_else(|e| e.into_inner());
        if queue_once {
            list_new_viewed(&mut viewed);
        }
        // (With the switch the look goes on: trackers may wait to be dropped.)
        if viewed.is_empty() && !fast {
            return Vec::new();
        }
        let mut out = waiting;
        let mut detach = Vec::new();
        scan_all(&mut viewed, frame, fast, &mut out, &mut detach);
        (out, detach)
    } else {
        if queue_once && HAS_NEW_VIEWED.load(Ordering::Acquire) {
            list_new_viewed(&mut VIEWED.write().unwrap_or_else(|e| e.into_inner()));
        }
        let viewed = VIEWED.read().unwrap_or_else(|e| e.into_inner());
        let mut out = waiting;
        scan_kept(&viewed, &mut out);
        (out, Vec::new())
    };
    if fast {
        // mac (`VICTORY_METAL_VIEWED_FAST=1`): their trackers wait their turn,
        // and those waiting longest are dropped (every frame, not only the
        // ones that took entries out).
        detach_paced(to_detach);
    } else {
        // Drop write-watch trackers for textures no longer viewed or now GPU-written
        // outside all descriptor/VIEWED locks so dead textures leave `GUARDS`.
        for t in to_detach {
            t.detach_tracked();
        }
    }
    super::upload_stats::since(Stat::ScanNs, scanned);
    super::upload_stats::add(Stat::Looked, todo.len() as u64);
    // mac (`VICTORY_METAL_BG_NO_WAIT=1`): what a submission needs to know of
    // this look to leave it running, before any dirty page is taken.
    if background {
        background::scanned(&todo);
    }
    let taking = std::time::Instant::now();
    // Phase 1 (single-threaded): attach trackers and take dirty pages without
    // spawning a multi-thread convoy on `watch::PROTECT_SYSCALL`.
    let mut work: Vec<DirtyWork> = Vec::with_capacity(todo.len());
    // mac: `VICTORY_METAL_UPLOAD_BUDGET_MB=<n>`: at most about n MB of texture memory is looked at a frame (whole
    // textures counted, at least one); the rest stay dirty for the next frames, taken from a rotating start so none
    // waits for ever. Spreads streaming bursts that made single frames last 300 ms or more. Off when unset.
    let budget = upload_budget();
    let start = if budget > 0 && !todo.is_empty() { (frame as usize).wrapping_mul(7) % todo.len() } else { 0 };
    let mut spent = 0u64;
    // mac (`VICTORY_METAL_TAKE_DIRTY_BATCH=1`): the same textures in the same turn, their dirty pages taken together
    // once all are picked ([`take_dirty_batch`]).
    let together = super::streaming::on(super::streaming::Switch::TakeDirtyBatch);
    let mut picked: Vec<&Arc<MetalTexture>> = Vec::new();
    for k in 0..todo.len() {
        let t = &todo[(start + k) % todo.len()];
        if budget > 0 {
            let bytes = t.layout.as_ref().map_or(0, |l| l.size as u64);
            if spent > 0 && spent + bytes > budget {
                continue;
            }
            spent += bytes;
        }
        if together {
            picked.push(t);
        } else if let Some(dw) = t.take_dirty(frame) {
            work.push(dw);
        }
    }
    if together {
        work = take_dirty_batch(frame, &picked);
    }
    super::upload_stats::since(Stat::Phase1Ns, taking);
    let first = work.iter().filter(|dw| !dw.tried).count() as u64;
    super::upload_stats::add(Stat::Work, work.len() as u64);
    super::upload_stats::add(Stat::First, first);
    super::upload_stats::add(Stat::Again, work.len() as u64 - first);
    let detiling = std::time::Instant::now();
    // Phase 2 (parallel): read memory, hash/detile dirty subresources/rows with
    // zero `watch` locks held.
    let stagings: Vec<Staging> = if work.is_empty() {
        Vec::new()
    } else if work.len() >= 2 {
        let workers = work.len().min(rayon::current_num_threads().clamp(2, 8));
        // LPT greedy bin-packing by estimated pixel count so large streamed
        // textures balance across workers instead of stacking on one core.
        // mac (`VICTORY_METAL_DETILE_FAST=1`): by the bytes to read ([`detile_weight`]).
        let by_bytes = super::streaming::on(super::streaming::Switch::DetileFast);
        let mut order: Vec<(usize, u64)> = work.iter().enumerate().map(|(i, dw)| (i, detile_weight(dw, by_bytes))).collect();
        order.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        let mut buckets: Vec<Vec<&DirtyWork>> = (0..workers).map(|_| Vec::new()).collect();
        let mut loads = vec![0u64; workers];
        for (idx, weight) in order {
            let best = loads
                .iter()
                .enumerate()
                .min_by_key(|&(_, &l)| l)
                .map_or(0, |(b, _)| b);
            buckets[best].push(&work[idx]);
            loads[best] = loads[best].saturating_add(weight);
        }
        let results: Vec<(Vec<UploadCmd>, Option<Staging>)> = buckets
            .into_par_iter()
            .map(|slice| {
                let mut cmds = Vec::new();
                let mut batch = StagingBatch::default();
                detile_bucket(&slice, &mut cmds, &mut batch);
                (cmds, batch.finish())
            })
            .collect();
        let mut stagings = Vec::new();
        for (cmds, staging) in results {
            super::upload_stats::add(Stat::Commands, cmds.len() as u64);
            for c in cmds {
                stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
            }
            if let Some(s) = staging {
                stagings.push(s);
            }
        }
        stagings
    } else {
        let mut cmds = Vec::new();
        let mut batch = StagingBatch::default();
        detile_bucket(&work.iter().collect::<Vec<_>>(), &mut cmds, &mut batch);
        super::upload_stats::add(Stat::Commands, cmds.len() as u64);
        for c in cmds {
            stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
        }
        batch.finish().into_iter().collect()
    };
    watch_blank(frame, &todo);
    super::upload_stats::since(Stat::DetileNs, detiling);
    stagings
}

/// mac: `VICTORY_METAL_BG_REFRESH=1` (off by default): the frame's whole look
/// through the viewed textures ([`refresh_viewed`]) is begun at the present
/// before, on a thread of its own, and the next submission takes what it
/// recorded instead of looking itself.
///
/// Why: the look runs on the thread that calls `ExecuteCommandLists`, before
/// the frame's first submission, and costs 7.5-10 ms a frame with nothing
/// streaming (the city run of 2026-12-08, 1080p): time the GPU has nothing
/// new to run whenever the CPU side is the slower one. Between a present and
/// the next submission the title simulates and records; the look fits there.
///
/// What stays as it was: a submission still never goes before the uploads of
/// the textures it may read. Every submission first takes the background
/// look ([`background::take`], waiting for one still running) and queues its
/// uploads, then looks at the textures bound since on its own thread
/// ([`refresh_untried`]): a texture never uploaded is never left to a look
/// that has not finished. With no look to take (none asked, or one the
/// thread had not begun: it is called off), the frame's first submission
/// looks itself, as without the switch.
///
/// What changes: memory the title writes between the present and the next
/// submission is seen by the next frame's look, not this one's (a texture
/// the title fills with the CPU every frame shows a frame later). The
/// second phase runs on a pool of the look's own, so a heap sync on the
/// title's thread meanwhile keeps rayon's.
pub(crate) mod background {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};

    use super::{Staging, Stat, Stream};

    /// Whether the switch is on (read once, said once).
    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = crate::switch::on("VICTORY_METAL_BG_REFRESH");
            if on {
                tracing::info!(
                    "VICTORY_METAL_BG_REFRESH=1: the viewed textures are looked at from each present on, on a thread of \
                     its own; the next submission takes the uploads (the frame line's \"metal upload split\")"
                );
            }
            on
        })
    }

    enum Look {
        /// None asked for, or the last one taken.
        Idle,
        /// Asked for frame `.0`; the thread has not begun it.
        Asked(u64),
        Running,
        Done(Stream, Vec<Staging>),
    }

    static LOOK: Mutex<Look> = Mutex::new(Look::Idle);
    static CHANGED: Condvar = Condvar::new();
    /// Whether [`LOOK`] is anything but idle: [`take`]'s check without the lock.
    static PENDING: AtomicBool = AtomicBool::new(false);

    /// mac: `VICTORY_METAL_BG_NO_WAIT=1` (off by default, with
    /// `VICTORY_METAL_BG_REFRESH=1`): a submission does not wait for a
    /// background look that is still running when the look holds nothing the
    /// submission must not go before.
    ///
    /// Why: in driving the frame's first submission waits 2 ms a frame on
    /// average for the look (up to 5 ms as a window's mean; run pb_base_1d,
    /// 12 Dec 2026), and the slow frames of a drive begin with it
    /// (tails_p95_1213). The look's second phase, the detiling, is what it
    /// waits for.
    ///
    /// What a submission may go before: uploads of textures that were
    /// uploaded before, whose memory the title has written since. They then
    /// reach the GPU with a later submission of the frame (each takes the
    /// look once it is done) or with the next frame's first: such a texture
    /// shows its new bytes that much later, never anything unwritten.
    ///
    /// What it still waits for, as without the switch:
    /// - a look that goes through a texture never uploaded, or one that
    ///   waits for a finer mip ([`scanned`] says so before any page is
    ///   taken): a submission never goes before those;
    /// - a look that goes through a texture the submission's own later look
    ///   ([`super::refresh_untried`]) is about to upload ([`shares_untried`]):
    ///   two uploads of one texture must reach the GPU in the order their
    ///   pages were taken, and the look's were taken first.
    pub(crate) fn no_wait() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = on() && crate::switch::on("VICTORY_METAL_BG_NO_WAIT");
            if on {
                tracing::info!(
                    "VICTORY_METAL_BG_NO_WAIT=1: a submission leaves a running background look to a later one unless the look \
                     goes through a texture never uploaded, one that waits for a finer mip, or one the submission's own later \
                     look uploads (the frame line's \"metal upload split\" counts them)"
                );
            }
            on
        })
    }

    /// What the running look goes through, told once its walk has ended.
    struct Scanned {
        /// A texture never uploaded, or one that waits for a finer mip.
        must_wait: bool,
        /// Its textures, by address.
        textures: std::collections::HashSet<usize>,
    }

    static SCANNED: Mutex<Option<Scanned>> = Mutex::new(None);

    /// The running look's walk has ended with `todo` to look at.
    pub(super) fn scanned(todo: &[std::sync::Arc<super::MetalTexture>]) {
        if !no_wait() {
            return;
        }
        let must_wait = todo
            .iter()
            .any(|t| !t.tried.load(Ordering::Relaxed) || t.needs_mip_upload.load(Ordering::Acquire));
        let textures = todo.iter().map(|t| std::sync::Arc::as_ptr(t) as usize).collect();
        *SCANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Scanned { must_wait, textures });
        // Under the look's lock, so a submission waiting for the walk is not missed.
        let _state = look();
        CHANGED.notify_all();
    }

    /// What is known of the running look for a submission with the textures
    /// `untried` (by address) of its own later look.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Verdict {
        /// Its walk has not ended: nothing is known yet.
        NotYet,
        /// It goes through a texture never uploaded or waiting for a finer mip.
        First,
        /// It goes through one of `untried`.
        Shared,
        /// The submission may go before it.
        Leave,
    }

    fn verdict(scanned: Option<&Scanned>, untried: &[usize]) -> Verdict {
        match scanned {
            None => Verdict::NotYet,
            Some(s) if s.must_wait => Verdict::First,
            Some(s) if untried.iter().any(|t| s.textures.contains(t)) => Verdict::Shared,
            Some(_) => Verdict::Leave,
        }
    }

    fn verdict_now(untried: &[usize]) -> Verdict {
        verdict(SCANNED.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), untried)
    }

    /// Before a submission's own later look takes the dirty pages of `todo`
    /// ([`super::refresh_untried`]): waits for a look the submission left
    /// running if it goes through one of them, so that the look's pages are
    /// all taken first; the caller then queues the look's uploads before its
    /// own ([`take_done`]).
    pub(super) fn wait_if_shared(todo: &[std::sync::Arc<super::MetalTexture>]) {
        if !no_wait() || !PENDING.load(Ordering::Acquire) || todo.is_empty() {
            return;
        }
        let theirs: Vec<usize> = todo.iter().map(|t| std::sync::Arc::as_ptr(t) as usize).collect();
        let waited = std::time::Instant::now();
        let mut shared = false;
        let mut state = look();
        while matches!(*state, Look::Running) {
            match verdict_now(&theirs) {
                Verdict::Leave => break,
                Verdict::Shared => shared = true,
                Verdict::NotYet | Verdict::First => {}
            }
            state = CHANGED.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        drop(state);
        if shared {
            crate::metal::upload_stats::add(Stat::BgWaitedShared, 1);
            crate::metal::upload_stats::since(Stat::BgWaitNs, waited);
            crate::metal::upload_stats::longest(Stat::WorstBgWaitNs, waited.elapsed().as_nanos() as u64);
        }
    }

    /// What [`take`] found.
    pub(crate) enum Taken {
        /// No look: the caller looks itself.
        None,
        /// The look's uploads.
        Uploads(Stream, Vec<Staging>),
        /// `VICTORY_METAL_BG_NO_WAIT=1`: a look still running that the
        /// submission may go before; a later one takes it.
        Running,
    }

    /// The uploads of a look that is done, without waiting; `None` with none.
    pub(crate) fn take_done() -> Option<(Stream, Vec<Staging>)> {
        if !PENDING.load(Ordering::Acquire) {
            return None;
        }
        let mut state = look();
        match std::mem::replace(&mut *state, Look::Idle) {
            Look::Done(stream, stagings) => {
                PENDING.store(false, Ordering::Release);
                Some((stream, stagings))
            }
            other => {
                *state = other;
                None
            }
        }
    }

    fn look() -> std::sync::MutexGuard<'static, Look> {
        LOOK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The second phase's threads: not rayon's own, which the heap sync on
    /// the title's thread uses meanwhile.
    pub(super) fn pool() -> Option<&'static rayon::ThreadPool> {
        static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
        POOL.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .thread_name(|i| format!("victory metal refresh {i}"))
                .build()
                .ok()
        })
        .as_ref()
    }

    fn run() {
        loop {
            let frame = {
                let mut state = look();
                loop {
                    if let Look::Asked(frame) = *state {
                        // mac (`VICTORY_METAL_BG_NO_WAIT=1`): nothing is known of this look yet.
                        *SCANNED.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        *state = Look::Running;
                        break frame;
                    }
                    state = CHANGED.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            };
            let started = std::time::Instant::now();
            let mut stream = Stream::default();
            let stagings = match pool() {
                Some(pool) => pool.install(|| super::refresh_viewed_as(frame, &mut stream, true)),
                None => super::refresh_viewed_as(frame, &mut stream, true),
            };
            crate::metal::upload_stats::since(Stat::BgNs, started);
            crate::metal::upload_stats::add(Stat::BgLooks, 1);
            *look() = Look::Done(stream, stagings);
            CHANGED.notify_all();
        }
    }

    /// At a present: asks for the look of frame `frame` (the one to come),
    /// unless one is still asked for, running or not yet taken.
    pub(crate) fn start(frame: u64) {
        if !on() {
            return;
        }
        static THREAD: OnceLock<bool> = OnceLock::new();
        let spawned = *THREAD.get_or_init(|| {
            std::thread::Builder::new().name("victory metal refresh".into()).spawn(run).is_ok()
        });
        if !spawned {
            return;
        }
        let mut state = look();
        if matches!(*state, Look::Idle) {
            *state = Look::Asked(frame);
            PENDING.store(true, Ordering::Release);
            CHANGED.notify_all();
        }
    }

    /// Before a submission: the uploads a background look recorded, waiting
    /// for one that is running; `None` with no look (one only asked for is
    /// called off: the caller looks itself).
    ///
    /// mac (`VICTORY_METAL_BG_NO_WAIT=1`, [`no_wait`]): a running look is
    /// waited for only until its walk has ended, and left running
    /// ([`Taken::Running`]) unless it goes through a texture never uploaded
    /// or waiting for a finer mip.
    pub(crate) fn take() -> Taken {
        if !PENDING.load(Ordering::Acquire) {
            return Taken::None;
        }
        let waited = std::time::Instant::now();
        let mut first = false;
        let mut state = look();
        loop {
            match std::mem::replace(&mut *state, Look::Idle) {
                Look::Idle | Look::Asked(_) => {
                    PENDING.store(false, Ordering::Release);
                    return Taken::None;
                }
                Look::Running => {
                    *state = Look::Running;
                    if no_wait() {
                        match verdict_now(&[]) {
                            Verdict::Leave | Verdict::Shared => {
                                drop(state);
                                crate::metal::upload_stats::add(Stat::BgLeft, 1);
                                crate::metal::upload_stats::since(Stat::BgWaitNs, waited);
                                return Taken::Running;
                            }
                            Verdict::First => first = true,
                            Verdict::NotYet => {}
                        }
                    }
                    state = CHANGED.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                Look::Done(stream, stagings) => {
                    PENDING.store(false, Ordering::Release);
                    drop(state);
                    crate::metal::upload_stats::since(Stat::BgWaitNs, waited);
                    crate::metal::upload_stats::longest(Stat::WorstBgWaitNs, waited.elapsed().as_nanos() as u64);
                    if first {
                        crate::metal::upload_stats::add(Stat::BgWaitedFirst, 1);
                    }
                    return Taken::Uploads(stream, stagings);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{Scanned, Verdict, verdict};

        #[test]
        fn a_submission_leaves_a_look_only_of_textures_uploaded_before_and_not_its_own() {
            let look = |must_wait: bool| Scanned { must_wait, textures: [0x10usize, 0x20].into_iter().collect() };
            assert_eq!(verdict(None, &[]), Verdict::NotYet);
            assert_eq!(verdict(None, &[0x10]), Verdict::NotYet);
            assert_eq!(verdict(Some(&look(true)), &[]), Verdict::First);
            assert_eq!(verdict(Some(&look(true)), &[0x10]), Verdict::First);
            assert_eq!(verdict(Some(&look(false)), &[0x30, 0x20]), Verdict::Shared);
            assert_eq!(verdict(Some(&look(false)), &[0x30]), Verdict::Leave);
            assert_eq!(verdict(Some(&look(false)), &[]), Verdict::Leave);
        }
    }
}

#[cfg(test)]
static TEST_UPLOADS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static TEST_DETILE_FAILS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    // Refuse one view on the recording thread without submitting an invalid Metal call.
    pub(crate) static REFUSE_DEPTH_VIEW: std::cell::Cell<Option<(Handle, u32)>> = const { std::cell::Cell::new(None) };
}

/// The Metal pixel format a texture of `desc` is made in: its host format's,
/// with a depth target's typeless family as Metal's depth format.
fn pixel(desc: &ResourceDesc) -> u64 {
    let host = crate::resource::pc_format(desc.format);
    if desc.flags & DEPTH_FLAG != 0 {
        return match host {
            39 | 40 | 41 => mtl::DEPTH32_FLOAT,
            53 | 55 | 56 => mtl::DEPTH16_UNORM,
            19..=22 | 44..=47 => mtl::DEPTH32_FLOAT_STENCIL8,
            f => format::pixel(f),
        };
    }
    format::pixel(host)
}

/// The base can be normalized or typeless even when the sampled view
/// is integer. Only an existing view may identify the plane to observe.
pub(crate) fn shadow_view(t: &MetalTexture, id: u64) -> Option<(u64, u32, u32)> {
    if id == 0 || t.samples != 1 || t.drop != 0 || t.kind != kind::TWO {
        return None;
    }
    let (format, kind, level, _, slice, _, swizzle) = if id == t.resource_id {
        (t.format, t.kind, 0, t.mips, 0, t.depth_or_layers, 0)
    } else {
        t.views.try_read().ok()?.iter().find_map(|(k, v)| (v.resource_id == id).then_some(*k))?
    };
    if kind != kind::TWO || level >= t.mips || level >= u32::BITS || slice >= t.depth_or_layers
        || (swizzle != 0 && swizzle & 0xff != 2)
    {
        return None;
    }
    Some((format, level, slice))
}

/// An existing depth target that has a writable side or permits one. The
/// consumer list can be recorded before the producer creates its first UAV.
/// Never create or promote either texture just to inspect a barrier.
pub(crate) fn existing_group_depth(resource: This) -> Option<Arc<MetalTexture>> {
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    if !format::has_depth(pixel(&desc)) {
        return None;
    }
    let t = made_of(memory as usize, &desc)??;
    (format::has_depth(t.format) && (desc.flags & UNORDERED != 0 || t.twin_newer().is_some())).then_some(t)
}

/// The Metal texture for title texture `resource`, made on first use.
pub(crate) fn texture(resource: This) -> Option<Arc<MetalTexture>> {
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let _how = super::mip_keep::making(resource);
    texture_of(memory as usize, &desc)
}

/// The Metal texture of title texture `resource` read in DXGI format
/// `dxgi`: its own where Metal views it so, else one of its memory in that
/// format (block formats of another class), made on first use.
pub(crate) fn texture_as(resource: This, dxgi: u32) -> Option<Arc<MetalTexture>> {
    let (memory, mut desc) = crate::resource::texture_memory(resource)?;
    let _how = super::mip_keep::making(resource);
    let own = texture_of(memory as usize, &desc)?;
    let wanted = format::pixel(crate::resource::pc_format(dxgi));
    if dxgi == 0 || wanted == mtl::INVALID || format::view_compatible(own.format, wanted) {
        return Some(own);
    }
    desc.format = dxgi;
    texture_of(memory as usize, &desc)
}

/// mac (`VICTORY_MIRROR_PUT_OFF=1`, `crate::put_off`): what [`texture_as`]
/// gives where it would make nothing: `Some(Some(t))` a texture already
/// made with all it needs, `Some(None)` no texture (`texture_as` gives
/// none), `None` where `texture_as` would make or promote one. Like
/// `texture_as`'s read path, it marks the texture used this frame.
pub(crate) fn texture_made(resource: This, dxgi: u32) -> Option<Option<Arc<MetalTexture>>> {
    let Some((memory, mut desc)) = crate::resource::texture_memory(resource) else { return Some(None) };
    let Some(own) = made_of(memory as usize, &desc)? else { return Some(None) };
    let wanted = format::pixel(crate::resource::pc_format(dxgi));
    if dxgi == 0 || wanted == mtl::INVALID || format::view_compatible(own.format, wanted) {
        return Some(Some(own));
    }
    desc.format = dxgi;
    made_of(memory as usize, &desc)
}

/// [`texture_of`]'s read path alone: `None` where it would take its write path.
fn made_of(memory: usize, desc: &ResourceDesc) -> Option<Option<Arc<MetalTexture>>> {
    let class = match pixel(desc) {
        f if format::compressed(f) => format::view_class(f),
        _ => 0,
    };
    let Some(key) = crate::resource::memory_key(memory as u64, desc) else { return Some(None) };
    let key = (key, class);
    let needed = usage_for(desc);
    let map = texture_shard(memory).read().unwrap_or_else(|e| e.into_inner());
    let t = map.as_ref()?.get(&key)?;
    if needed & !t.usage & if t.lazy.is_some() { !0x10 } else { !0 } != 0 {
        return None;
    }
    if desc.flags & (RENDER_TARGET | DEPTH_FLAG | UNORDERED) != 0 {
        t.gpu_written.store(true, Ordering::Relaxed);
    }
    let f = crate::frame::current();
    if t.last_used.load(Ordering::Relaxed) != f {
        t.last_used.store(f, Ordering::Relaxed);
    }
    Some(Some(t.clone()))
}

/// mac (`crate::put_off`): whether an unordered view of `t` would promote it
/// ([`note_unordered`]: a lazily made texture not promoted yet).
pub(crate) fn would_promote(t: &MetalTexture) -> bool {
    t.lazy.is_some() && t.promoted().is_none()
}

fn texture_of(memory: usize, desc: &ResourceDesc) -> Option<Arc<MetalTexture>> {
    let class = match pixel(desc) {
        f if format::compressed(f) => format::view_class(f),
        _ => 0,
    };
    // mac: timed every 64th time, for the heap sync split's line (`super::upload_stats`).
    let key = (super::upload_stats::timed_memory_key(|| crate::resource::memory_key(memory as u64, desc))?, class);
    let needed = usage_for(desc);
    // What `t` lacks of it: a lazily made texture gets pixel format views
    // only when a view needs them (`MetalTexture::view`).
    let missing = |t: &MetalTexture| needed & !t.usage & if t.lazy.is_some() { !0x10 } else { !0 };
    // The key's memory is `memory`: its map.
    let shard = texture_shard(memory);
    // Read-only fast path: parallel heap-sync threads avoid serializing on TEXTURES.
    {
        let map = shard.read().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = map.as_ref().and_then(|m| m.get(&key))
            && missing(t) == 0
        {
            if desc.flags & (RENDER_TARGET | DEPTH_FLAG | UNORDERED) != 0 {
                t.gpu_written.store(true, Ordering::Relaxed);
            }
            if desc.flags & UNORDERED != 0 && super::rt_usage::on() {
                super::rt_usage::note_need(t.handle, &t.census, super::rt_usage::Need::AliasedUav);
            }
            let f = crate::frame::current();
            if t.last_used.load(Ordering::Relaxed) != f {
                t.last_used.store(f, Ordering::Relaxed);
            }
            return Some(t.clone());
        }
    }
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(TextureMap::default);
    let mut more = 0;
    // mac: a lazily made texture a resource needs more of is promoted, its
    // texels kept (it would have had that usage from the start).
    if let Some(t) = map.get(&key).filter(|t| t.lazy.is_some() && missing(t) != 0).cloned() {
        let need = if desc.flags & UNORDERED != 0 { super::rt_usage::Need::AliasedUav } else { super::rt_usage::Need::Remade };
        if super::rt_usage::on() {
            super::rt_usage::note_need(t.handle, &t.census, need);
        }
        promote_in(map, &t, need);
    }
    if let Some(t) = map.get(&key) {
        // Resources at the same memory share its texture, but Metal fixes
        // a texture's usage when it is made: a resource rendering into it
        // or writing it in shaders where an earlier one did not needs one
        // made with that usage too (rendering into one without faulted the
        // GPU). Its contents are the title's to set first, as for any
        // resource placed over others' memory.
        if missing(t) == 0 {
            if desc.flags & (RENDER_TARGET | DEPTH_FLAG | UNORDERED) != 0 {
                t.gpu_written.store(true, Ordering::Relaxed);
            }
            if desc.flags & UNORDERED != 0 && super::rt_usage::on() {
                super::rt_usage::note_need(t.handle, &t.census, super::rt_usage::Need::AliasedUav);
            }
            let f = crate::frame::current();
            if t.last_used.load(Ordering::Relaxed) != f {
                t.last_used.store(f, Ordering::Relaxed);
            }
            return Some(t.clone());
        }
        more = t.usage;
        if super::rt_usage::on() {
            super::rt_usage::note_need(t.handle, &t.census, super::rt_usage::Need::Remade);
        }
    }
    let t = Arc::new(make(memory, desc, more, Some(key))?);
    let inserted_new = map.insert(key, t.clone());
    if inserted_new.is_none() && super::evict_watch::on() {
        let frame = crate::frame::current();
        super::evict_watch::made(key, t.handle, frame, t.watch_info(frame));
    }
    if let Some(old) = inserted_new {
        static LOG_REMAKE: AtomicU64 = AtomicU64::new(0);
        if LOG_REMAKE.fetch_add(1, Ordering::Relaxed) < 5 {
            tracing::warn!(
                memory = format_args!("{memory:#x}"),
                old_format = old.format,
                new_format = t.format,
                w = t.width,
                h = t.height,
                d = t.depth_or_layers,
                old_samples = old.samples,
                new_samples = t.samples,
                old_usage = old.usage,
                new_usage = t.usage,
                flags = desc.flags,
                "metal: texture remade"
            );
        }
        // Heap slots made from it may still name it: kept.
        REMADE.lock().unwrap_or_else(|e| e.into_inner()).push(old);
    } else if !t.target {
        let mut by = BY_MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        by.get_or_insert_with(HashMap::new).entry(memory).or_default().push(key);
    }
    Some(t)
}

/// Textures replaced by one with more usage (heap slots may still name them).
static REMADE: Mutex<Vec<Arc<MetalTexture>>> = Mutex::new(Vec::new());

/// `MTLTextureUsage` for a resource: shader read and pixel-format views,
/// render target for render targets and depth, shader write for unordered
/// access.
fn usage_for(desc: &ResourceDesc) -> u64 {
    let raw = pixel(desc);
    let writable = format::shader_writable(raw) || (raw == mtl::RGB9E5_FLOAT && desc.sample_count.max(1) == 1);
    1 | 0x10
        | if desc.flags & (RENDER_TARGET | DEPTH_FLAG) != 0 { 4 } else { 0 }
        | if desc.flags & UNORDERED != 0 && writable { 2 } else { 0 }
}

/// `MTLTextureUsageShaderAtomic` (macOS 14; the bridge leaves it out before).
const ATOMIC: u64 = 0x20;

/// Whether a texture made with `usage` takes [`ATOMIC`] too: one that shaders
/// write, in one of the two formats Metal allows it for, with layers, depth or
/// levels.
///
/// Without it a shader that sets, adds to or exchanges texels in one step does
/// so in the wrong layer or slice: of the 187,200 texels of a 160x90x13 volume
/// 171,584 came out wrong on an M1 Max, and none with it (22 December 2026;
/// arrays the same). A single 2D picture needs no flag there. The title's
/// atomics on volumes: fog volumes, and the light probes' counters.
fn takes_atomics(kind: u64, format: u64, levels: u32, usage: u64) -> bool {
    usage & 2 != 0
        && matches!(format, mtl::R32_UINT | mtl::R32_SINT)
        && (levels > 1 || matches!(kind, kind::THREE | kind::TWO_ARRAY))
}

/// A texture for `desc` at `memory`, with `more` usage than it needs; made
/// without shader write and pixel format views where it is a candidate of
/// `super::rt_usage` and `VICTORY_METAL_RT_LAZY_USAGE` is on, when its place
/// in `TEXTURES` (`key`) is given.
fn make(memory: usize, desc: &ResourceDesc, more: u64, key: Option<(MemoryKey, u64)>) -> Option<MetalTexture> {
    make_as(memory, desc, more, key, None)
}

/// `VICTORY_MIPS_ON_CARD`: a mip handle's texture (`super::mipcard`), of the
/// levels of `desc` from `first` on. It has no title memory: nothing is
/// tracked, checked or uploaded from memory for it,
/// `VICTORY_METAL_TEX_MIP_DROP` changes none of its levels, and it is in no
/// table; its bytes come by the handles' uploads and card copies alone.
pub(crate) fn for_handle(desc: &ResourceDesc, first: u32) -> Option<MetalTexture> {
    make_as(0, desc, 0, None, Some(first))
}

/// [`make`]; `card`: a mip handle's texture from that level ([`for_handle`]).
fn make_as(memory: usize, desc: &ResourceDesc, more: u64, key: Option<(MemoryKey, u64)>, card: Option<u32>) -> Option<MetalTexture> {
    let m = super::metal()?;
    let raw_format = pixel(desc);
    if raw_format == mtl::INVALID {
        return None;
    }
    let samples = desc.sample_count.max(1);
    // Apple GPUs do not allow `MTLTextureUsageShaderWrite` on RGB9E5Float,
    // so titles alias RGB9E5 textures as R32_UINT UAVs. Allocate single-sample
    // RGB9E5 textures as R32_UINT upfront so UAVs work without remaking the
    // backing texture; SRVs view them as RGB9E5Float.
    let format = if raw_format == mtl::RGB9E5_FLOAT && samples == 1 { mtl::R32_UINT } else { raw_format };
    let layers = if desc.dimension == TEXTURE_3D { 1 } else { u32::from(desc.depth_or_array_size).max(1) };
    // Apple's Metal Shader Converter lowers DXIL Texture1D / Texture1DArray to
    // texture2d / texture2d_array (matching D3DMetal), and Apple GPUs silently
    // return zeros when reading MTLTextureType1D / 1DArray through a 2D view.
    // Back 1D textures with 2D / 2DArray of height 1 (which also supports mips
    // > 1 and shader writes).
    let kind = match desc.dimension {
        TEXTURE_1D if layers > 1 => kind::TWO_ARRAY,
        TEXTURE_1D => kind::TWO,
        TEXTURE_2D if samples > 1 && layers > 1 => kind::TWO_MULTISAMPLE_ARRAY,
        TEXTURE_2D if samples > 1 => kind::TWO_MULTISAMPLE,
        TEXTURE_2D if layers > 1 => kind::TWO_ARRAY,
        TEXTURE_2D => kind::TWO,
        TEXTURE_3D => kind::THREE,
        _ => return None,
    };
    // Shader read, pixel-format views; render target; shader write.
    // Give single-sample render/UAV/RGB9E5 textures `MTLTextureUsageShaderWrite`
    // upfront so aliased UAVs never force a remake, while leaving depth/stencil
    // and read-only sampled textures without ShaderWrite so Apple Silicon keeps
    // lossless compression (and never requests invalid depth ShaderWrite).
    let target = desc.flags & (RENDER_TARGET | DEPTH_FLAG | UNORDERED) != 0 || more & 4 != 0;
    let upfront_write = if samples == 1
        && (target || raw_format == mtl::RGB9E5_FLOAT)
        && format::shader_writable(format)
    {
        2
    } else {
        0
    };
    let mut usage = usage_for(desc) | more | upfront_write;
    if !format::shader_writable(format) {
        usage &= !2;
    }
    let candidate = super::rt_usage::candidate(desc.flags, samples, raw_format, more);
    let lazy = key.filter(|_| candidate && lazy_on()).map(|key| Lazy { key, desc: *desc });
    if lazy.is_some() {
        usage &= !(2 | 0x10);
    }
    let mips = crate::resource::mip_count(desc);
    // (Off first: `more` is an earlier texture's, and Metal ends the process on the flag with another format.)
    usage &= !ATOMIC;
    if takes_atomics(kind, format, mips, usage) {
        usage |= ATOMIC;
    }
    let layout =
        if target || card.is_some() { None } else { crate::resource::texture_layout(desc).map(|t| t.planes[0].layout.clone()) };
    let depth = if desc.dimension == TEXTURE_3D { u32::from(desc.depth_or_array_size) } else { 1 };
    let slices = if desc.dimension == TEXTURE_3D { 1 } else { layers };
    let spans = layout.as_ref().map(|l| subresource_spans(l, slices, mips)).unwrap_or_default();
    let est_bytes = spans
        .iter()
        .map(|&(_, e)| e as u64)
        .max()
        .unwrap_or_else(|| {
            desc.width
                .saturating_mul(u64::from(desc.height.max(1)))
                .saturating_mul(u64::from(depth))
                .saturating_mul(u64::from(layers))
                .saturating_mul(u64::from(samples))
                .saturating_mul(4)
        })
        .max(4096);
    let drop = match card {
        Some(first) => first.min(mips.saturating_sub(1)),
        None => mip_drop(memory, desc, kind, samples, more, target, mips, format, est_bytes),
    };
    let full_bytes = est_bytes;
    let est_bytes = est_bytes >> (2 * drop);
    let picture = layout.as_ref().is_some_and(super::cpu_pictures::is_one) && super::cpu_pictures::on();
    let small = !target && card.is_none() && layout.as_ref().is_some_and(|l| super::small_looks::is_one(l.size));
    let watched = match layout.as_ref() {
        Some(l) if drop > 0 && super::streaming::on(super::streaming::Switch::DetileFast) => {
            watched_span(memory, l.size as usize, &spans, slices, mips.min(l.mips.len() as u32), drop)
        }
        Some(l) => (memory, l.size as usize),
        None => (memory, 0),
    };
    // mac (`VICTORY_METAL_R8_ATOMICS`, off unless set; `super::wide_r8`): an
    // R8Uint texture programs write is R32Uint.
    let format = if card.is_none() && super::wide_r8::wanted(desc) { mtl::R32_UINT } else { format };
    let made = m.texture(TextureArgs {
        kind,
        format,
        width: (desc.width >> drop).max(1),
        height: u64::from(desc.height.max(1) >> drop).max(1),
        // (A volume of a handle's starts at a lower level: as deep as that one.)
        depth: u64::from(if card.is_some() { (depth >> drop).max(1) } else { depth }),
        layers: u64::from(layers),
        levels: u64::from(mips - drop),
        samples: u64::from(samples),
        usage,
        // Private: the GPU's memory only; uploads come by blit.
        storage: 2,
        ..Default::default()
    })?;
    if super::wide_r8::is(format, desc.format) {
        super::wide_r8::made(desc);
    }
    if lazy.is_some() {
        let width = (desc.width >> drop).max(1) as u32;
        super::rt_usage::note_lazy(super::rt_usage::bytes_of(width, desc.height.max(1), layers, format));
    }
    let census = if candidate && super::rt_usage::on() {
        let width = (desc.width >> drop).max(1) as u32;
        super::rt_usage::note_made(made.handle, width, desc.height.max(1), layers, format);
        super::rt_usage::CANDIDATE
    } else {
        0
    };
    Some(MetalTexture {
        handle: made.handle,
        resource_id: made.resource_id,
        format,
        console_format: desc.format,
        kind,
        width: desc.width as u32,
        height: desc.height.max(1),
        depth_or_layers: if desc.dimension == TEXTURE_3D { depth } else { layers },
        mips,
        samples,
        target,
        gpu_written: AtomicBool::new(target),
        usage,
        memory,
        layout,
        spans,
        watched,
        state: Mutex::new(RefreshState::default()),
        tracked: Mutex::new(None),
        tracked_state: AtomicU8::new(0),
        picture,
        turn: super::cpu_pictures::Turn::new(),
        small,
        slot_took: AtomicU64::new(u64::MAX),
        again: AtomicBool::new(false),
        tracked_bit: AtomicU32::new(u32::MAX),
        tried: AtomicBool::new(false),
        min_viewed_mip: AtomicU8::new(u8::MAX),
        needs_mip_upload: AtomicBool::new(false),
        checked: AtomicU64::new(u64::MAX),
        sum: AtomicU64::new(0),
        uploading: AtomicBool::new(false),
        listed: AtomicBool::new(false),
        queued_untried: AtomicBool::new(false),
        live_slots: AtomicUsize::new(0),
        last_used: AtomicU64::new(crate::frame::current()),
        est_bytes,
        full_bytes,
        views: RwLock::new(HashMap::new()),
        drop,
        twin: OnceLock::new(),
        written: AtomicU64::new(u64::MAX),
        depth_use: AtomicU64::new(0),
        census: AtomicU8::new(census),
        lazy,
        successor: OnceLock::new(),
        card: card.is_some(),
    })
}

/// How many of the finest mip levels a new texture leaves out: 0 unless
/// `VICTORY_METAL_TEX_MIP_DROP=<n>` is set (or `VICTORY_MIPS_ON_CARD` was asked
/// for and not applied, `crate::mips::left_out`) and the texture is a plain sampled
/// 2D one of at least 1024 texels with at least 4 levels left after the drop.
/// Each level dropped takes 3/4 of its memory. mac
/// (`VICTORY_METAL_TEX_MIP_KEEP_SCREEN=1`, `super::mip_keep`): 0 too for one
/// of a size or a Metal `pixel_format` that is the screen's art rather than the
/// world's, or with its whole chain of `mips` down to 1x1 (rule D), or among
/// the first MiB made while the loading screen shows (rule E); and with the census on, each texture it would cut is counted
/// (`bytes`: with every level).
#[allow(clippy::too_many_arguments)]
fn mip_drop(memory: usize, desc: &ResourceDesc, kind: u64, samples: u32, more: u64, target: bool, mips: u32, pixel_format: u64, bytes: u64) -> u32 {
    use super::mip_keep::{self, Fate};
    let n = crate::mips::left_out();
    #[cfg(test)]
    let n = n.max(TEST_DROP.with(|c| c.get()));
    if n == 0 || target || more != 0 || samples != 1 || !matches!(kind, kind::TWO | kind::TWO_ARRAY) {
        return 0;
    }
    if desc.width.max(u64::from(desc.height)) < 1024 {
        return 0;
    }
    let would = n.min(mips.saturating_sub(4));
    if would == 0 {
        return 0;
    }
    // Rule E counts every texture it would cut made in the loading phase, whatever becomes of it.
    let first = mip_keep::keep_screen() && mip_keep::first(bytes);
    let fate = if KEEP_MIPS.lock().unwrap_or_else(|e| e.into_inner()).contains(&memory) {
        Fate::Copied
    } else if let Some(keep) = mip_keep::keep_screen().then(|| mip_keep::screen_rule(desc.width, desc.height, format::compressed(pixel_format), mips)).flatten() {
        Fate::Kept(keep)
    } else if first {
        Fate::Kept(mip_keep::Keep::First)
    } else {
        Fate::Cut
    };
    let drop = if fate == Fate::Cut { would } else { 0 };
    if mip_keep::census() {
        mip_keep::note(mip_keep::Made {
            memory,
            width: desc.width,
            height: desc.height,
            format: crate::resource::pc_format(desc.format),
            mips,
            drop,
            would,
            bytes,
            fate,
            how: mip_keep::how(),
        });
    }
    drop
}

/// Memory whose texture a GPU copy named a level of that `MIP_DROP` left out
/// (water and other textures the title copies between): made again with
/// every level.
static KEEP_MIPS: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

/// Called when a copy names a level `t` leaves out: `t`'s memory keeps all its
/// levels from now on, and `t` is dropped so the next use makes it whole.
pub(crate) fn keep_all_mips(t: &MetalTexture) {
    let fresh = KEEP_MIPS.lock().unwrap_or_else(|e| e.into_inner()).insert(t.memory);
    if fresh {
        tracing::info!(memory = format_args!("{:#x}", t.memory), width = t.width, height = t.height, drop = t.drop, "metal: texture made again with every mip level (a copy named a left-out level)");
        forget_at(t.memory as u64);
    }
}

/// `t` for a write of ours through shaders (a render target cleared in
/// rectangles, by compute): its promoted texture if it was made without
/// shader write (`VICTORY_METAL_RT_LAZY_USAGE`), else itself.
pub(crate) fn with_shader_write(t: Arc<MetalTexture>) -> Arc<MetalTexture> {
    if t.lazy.is_none() {
        return t;
    }
    if super::rt_usage::on() {
        super::rt_usage::note_need(t.handle, &t.census, super::rt_usage::Need::Uav);
    }
    promote(&t, super::rt_usage::Need::Uav).unwrap_or(t)
}

/// Marks `t` as GPU-written when an unordered-access view is created for
/// it (or it is cleared as one); promotes it if it was made without shader
/// write (its views and handles are the promoted texture's then).
pub(crate) fn note_unordered(t: &MetalTexture) {
    t.gpu_written.store(true, Ordering::Relaxed);
    if super::rt_usage::on() {
        super::rt_usage::note_need(t.handle, &t.census, super::rt_usage::Need::Uav);
    }
    if t.lazy.is_some() {
        promote(t, super::rt_usage::Need::Uav);
    }
}

/// Marks `t` as GPU-written when a render pass targets it.
pub(crate) fn note_target(t: &MetalTexture) {
    t.gpu_written.store(true, Ordering::Relaxed);
}

/// Standard pooled staging chunk size (8 MiB) and maximum chunks retained
/// in the free pool (256 MiB across parallel detile workers). Chunks are
/// suballocated from Metal's shared `buf_heaps` (`make_buffer`), avoiding
/// per-upload `VirtualAlloc` / `newBufferWithBytesNoCopy` / residency-set churn.
const CHUNK_BYTES: usize = 8 << 20;
const MAX_POOLED_CHUNKS: usize = 32;

struct RawChunk {
    at: *mut u8,
    len: usize,
    handle: Handle,
    /// True if `at` came from `VirtualAlloc` (must be freed on drop); false
    /// when backed by `m.make_buffer` (owned by the Metal buffer).
    virtual_alloc: bool,
}

// SAFETY: plain memory of ours and a retained Metal buffer.
unsafe impl Send for RawChunk {}
// SAFETY: as above.
unsafe impl Sync for RawChunk {}

static FREE_CHUNKS: Mutex<Vec<RawChunk>> = Mutex::new(Vec::new());
/// [`stage`]'s chunks: late entries take a few KiB a submission, and an
/// 8 MiB chunk each would empty the pool into new buffers.
const SMALL_CHUNK_BYTES: usize = 64 << 10;
const MAX_POOLED_SMALL: usize = 256;
static FREE_SMALL: Mutex<Vec<RawChunk>> = Mutex::new(Vec::new());

/// The free pool chunks of `len` bytes return to, and its size limit.
fn pool(len: usize) -> Option<(&'static Mutex<Vec<RawChunk>>, usize)> {
    match len {
        CHUNK_BYTES => Some((&FREE_CHUNKS, MAX_POOLED_CHUNKS)),
        SMALL_CHUNK_BYTES => Some((&FREE_SMALL, MAX_POOLED_SMALL)),
        _ => None,
    }
}

struct StagingChunk {
    raw: Option<RawChunk>,
}

impl StagingChunk {
    fn acquire(min_bytes: usize) -> Option<Self> {
        Self::sized(if min_bytes <= CHUNK_BYTES { CHUNK_BYTES } else { min_bytes.next_multiple_of(1 << 16) })
    }

    fn sized(size: usize) -> Option<Self> {
        if let Some((free, _)) = pool(size)
            && let Some(raw) = free.lock().unwrap_or_else(|e| e.into_inner()).pop()
        {
            return Some(Self { raw: Some(raw) });
        }
        let m = super::metal()?;
        if let Some(b) = m.new_buffer_from(size, super::buffer_sources::Source::Staging) {
            return Some(Self {
                raw: Some(RawChunk { at: b.cpu as *mut u8, len: size, handle: b.handle, virtual_alloc: false }),
            });
        }
        // SAFETY: fallback allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        if at.is_null() {
            return None;
        }
        let Some(w) = m.wrap(at, size) else {
            // SAFETY: ours, unused.
            unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
            return None;
        };
        Some(Self { raw: Some(RawChunk { at, len: size, handle: w.handle, virtual_alloc: true }) })
    }

    fn raw(&self) -> &RawChunk {
        self.raw.as_ref().expect("live staging chunk")
    }
}

impl Drop for StagingChunk {
    fn drop(&mut self) {
        let Some(raw) = self.raw.take() else { return };
        if let Some((free, max)) = pool(raw.len) {
            let mut pool = free.lock().unwrap_or_else(|e| e.into_inner());
            if pool.len() < max {
                pool.push(raw);
                return;
            }
        }
        if let Some(m) = super::metal() {
            m.release(raw.handle);
        }
        if raw.virtual_alloc {
            // SAFETY: ours, no longer read by the GPU.
            unsafe { VirtualFree(raw.at.cast(), 0, MEM_RELEASE) };
        }
    }
}

#[derive(Default)]
struct StagingBatch {
    done: Vec<StagingChunk>,
    current: Option<(StagingChunk, usize)>,
    /// Fail this batch after n allocations without exhausting the pool.
    #[cfg(test)]
    refuse_after: Option<usize>,
}

impl StagingBatch {
    fn alloc(&mut self, bytes: usize) -> Option<(Handle, u64, *mut u8, usize)> {
        #[cfg(test)]
        if let Some(left) = &mut self.refuse_after {
            if *left == 0 {
                return None;
            }
            *left -= 1;
        }
        let aligned = bytes.next_multiple_of(256).max(256);
        let need_new = match &self.current {
            Some((chunk, used)) => used.checked_add(aligned).is_none_or(|end| end > chunk.raw().len),
            None => true,
        };
        if need_new {
            if let Some((old, _)) = self.current.take() {
                self.done.push(old);
            }
            let chunk = StagingChunk::acquire(aligned)?;
            self.current = Some((chunk, 0));
        }
        let (chunk, used) = self.current.as_mut()?;
        let offset = *used;
        *used += aligned;
        let raw = chunk.raw();
        // SAFETY: `offset + bytes <= offset + aligned <= raw.len`.
        let ptr = unsafe { raw.at.add(offset) };
        Some((raw.handle, offset as u64, ptr, offset))
    }

    fn rewind(&mut self, prev_used: usize) {
        if let Some((_, used)) = self.current.as_mut() {
            *used = prev_used;
        }
    }

    fn finish(mut self) -> Option<Staging> {
        if let Some((chunk, used)) = self.current.take() {
            if used > 0 {
                self.done.push(chunk);
            }
        }
        (!self.done.is_empty()).then_some(Staging { _late: None, first_write: None, _chunks: self.done })
    }
}

/// Staging memory of ours holding detiled texels, wrapped for the GPU;
/// returned to the pool (or freed) when dropped, which must come after the
/// GPU copied from it.
pub(crate) struct Staging {
    /// Late entries the GPU writes from it (`crate::descriptor::metal::take_late`).
    /// Before the chunks, so dropped first: until then a late entry's copy in
    /// them may be written again (`crate::descriptor::metal::repoint`).
    _late: Option<crate::descriptor::metal::Published>,
    // Follows this staging allocation through both single and merged jobs.
    first_write: Option<Box<FirstWrite>>,
    _chunks: Vec<StagingChunk>,
}

// SAFETY: plain memory of ours and retained Metal buffers.
unsafe impl Send for Staging {}
// SAFETY: as above.
unsafe impl Sync for Staging {}

/// The bytes of a level from which on it is detiled on several threads. Not
/// for a picture a list brings up to date: its caller holds the queue's lock
/// and `BUILDING`, which those threads may wait for.
const PARALLEL_BYTES: usize = 512 << 10;
const _: () = assert!(super::cpu_pictures::MOST_BYTES < PARALLEL_BYTES as u64);

/// `bytes` of staging memory for the GPU to read from: the buffer (from its
/// start), where the CPU writes it, and what keeps it.
pub(crate) fn stage(bytes: usize) -> Option<(Handle, *mut u8, Staging)> {
    let chunk = StagingChunk::sized(bytes.max(1).next_multiple_of(SMALL_CHUNK_BYTES))?;
    let raw = chunk.raw();
    let (handle, at) = (raw.handle, raw.at);
    Some((handle, at, Staging { _late: None, first_write: None, _chunks: vec![chunk] }))
}

/// A late descriptor copy normally owns a small staging buffer. On a failed
/// allocation only, take one idle upload chunk instead, if it fits. No new
/// Metal allocation or wait for an active chunk. Return it via the ordinary pool
/// on retirement, after any outstanding staged descriptor references.
#[cold]
pub(crate) fn spare_for_late(bytes: usize) -> Option<(Handle, *mut u8, Staging)> {
    let chunk = StagingChunk { raw: Some(take_spare(bytes, &FREE_CHUNKS)?) };
    let raw = chunk.raw();
    let (handle, at) = (raw.handle, raw.at);
    Some((handle, at, Staging { _late: None, first_write: None, _chunks: vec![chunk] }))
}

fn take_spare<T>(bytes: usize, available: &Mutex<Vec<T>>) -> Option<T> {
    if bytes == 0 || bytes > CHUNK_BYTES {
        return None;
    }
    available.lock().unwrap_or_else(|e| e.into_inner()).pop()
}

struct FirstWrite {
    texture: std::sync::Weak<MetalTexture>,
    hash: u64,
}

impl FirstWrite {
    fn invalidate(&self) -> Option<Arc<MetalTexture>> {
        let t = self.texture.upgrade()?;
        {
            let mut state = t.state.lock().unwrap_or_else(|e| e.into_inner());
            // A newer upload, detached view, or GPU write supersedes this one.
            if state.hashes.as_slice() != [self.hash] || t.live_slots.load(Ordering::Relaxed) == 0
                || t.gpu_written.load(Ordering::Acquire) || t.tracked_state.load(Ordering::Relaxed) != 2
            {
                return None;
            }
            state.hashes[0] = 0;
            t.sum.store(0, Ordering::Relaxed);
            t.needs_mip_upload.store(true, Ordering::Release);
            t.checked.store(u64::MAX, Ordering::Relaxed);
        }
        Some(t)
    }
}

impl Staging {
    pub(crate) fn remember_first_write(&mut self, t: &Arc<MetalTexture>) {
        let state = t.state.lock().unwrap_or_else(|e| e.into_inner());
        if let &[hash] = state.hashes.as_slice() && hash > 2 {
            self.first_write = Some(Box::new(FirstWrite { texture: Arc::downgrade(t), hash }));
        }
    }

    pub(crate) fn submission_failed(&self) {
        if let Some(t) = self.first_write.as_ref().and_then(|first| first.invalidate()) {
            queue_untried(&t);
        }
    }

    /// Keeps `late` until the GPU ran what reads this memory.
    pub(crate) fn keep(&mut self, late: crate::descriptor::metal::Published) {
        self._late = Some(late);
    }
}

thread_local! {
    /// Reusable tiled-read scratch buffer to avoid allocating/zeroing per texture.
    static TILED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// mac (`VICTORY_METAL_DIRECT_READ=1`, from macbox-gdk 60c3ac4): one page,
    /// for a written page's copy through the kernel when it is hashed again,
    /// so that a look that finds nothing changed does not grow [`TILED`] to
    /// its texture's size.
    static PAGE_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// A look's reads of title memory, counted for the frame line's "metal
/// streaming split" when dropped: those made in place
/// (`VICTORY_METAL_DIRECT_READ=1`) and those through the kernel, with their
/// bytes.
#[derive(Default)]
struct Reads {
    direct: (u64, u64),
    kernel: (u64, u64),
}

impl Drop for Reads {
    fn drop(&mut self) {
        use super::streaming::{C, add};
        if self.direct.0 != 0 {
            add(C::DirectReads, self.direct.0);
            add(C::DirectBytes, self.direct.1);
        }
        if self.kernel.0 != 0 {
            add(C::KernelReads, self.kernel.0);
            add(C::KernelBytes, self.kernel.1);
        }
    }
}

/// Whether one of `wraps` (byte runs in order, apart: `crate::metal::memory::
/// wrapped_spans_batch`) holds all of `[lo, hi)`.
fn covered(wraps: &[(usize, usize)], lo: usize, hi: usize) -> bool {
    let k = wraps.partition_point(|&(start, _)| start <= lo);
    lo < hi && k > 0 && hi <= wraps[k - 1].1
}

/// Copies the `len` bytes of title memory at `src` to `dst`.
///
/// mac (`VICTORY_METAL_DIRECT_READ=1`, from macbox-gdk 60c3ac4): `direct`
/// are the wraps over the texture's memory, for a texture inside a
/// direct-mapped Metal physical reservation and a caller inside
/// `crate::watch::with_metal_physical_read`. Bytes one of them holds all of
/// are copied as our own. Everything else (no `direct`, memory outside every
/// wrap, a run that leaves its wrap) is read through the kernel as before
/// (`crate::host::copy_mapped`), which gives zeros for what is not mapped
/// where a read of our own would fault.
fn copy_title_bytes(dst: *mut u8, src: usize, len: usize, direct: Option<&[(usize, usize)]>, reads: &mut Reads) {
    if len == 0 {
        return;
    }
    if direct.is_some_and(|wraps| covered(wraps, src, src + len)) {
        reads.direct = (reads.direct.0 + 1, reads.direct.1 + len as u64);
        // SAFETY: inside a reservation that is committed and readable until it
        // is released, which waits for this read (`with_metal_physical_read`);
        // the caller vouches for `dst`. The title may write the bytes
        // meanwhile, as during a copy through the kernel: the page is then
        // marked written again, and the next look takes it.
        unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst, len) };
    } else {
        reads.kernel = (reads.kernel.0 + 1, reads.kernel.1 + len as u64);
        crate::host::copy_mapped(dst, src as *const u8, len, false);
    }
}

/// [`page_hash_again`] of the `len` bytes of a page of title memory at `at`
/// (`len` a page at most), for a look with `VICTORY_METAL_DIRECT_READ=1`:
/// hashed where they are if one of `wraps` holds them all (as
/// [`copy_title_bytes`] copies them), else from a copy through the kernel
/// into this thread's page.
fn hash_title_page(at: usize, len: usize, wraps: &[(usize, usize)], previous: u64, fast: bool, hits: &mut u64, reads: &mut Reads) -> u64 {
    if covered(wraps, at, at + len) {
        reads.direct = (reads.direct.0 + 1, reads.direct.1 + len as u64);
        // SAFETY: as in `copy_title_bytes`: readable until the reservation is
        // released, which waits for this. If the title writes the page
        // meanwhile the hash is of bytes in between, and the page is marked
        // written again.
        let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
        return page_hash_again(bytes, previous, fast, hits);
    }
    reads.kernel = (reads.kernel.0 + 1, reads.kernel.1 + len as u64);
    PAGE_SCRATCH.with(|page| {
        let mut page = page.borrow_mut();
        if page.len() < len {
            page.resize(len, 0);
        }
        crate::host::copy_mapped(page.as_mut_ptr(), at as *const u8, len, false);
        page_hash_again(&page[..len], previous, fast, hits)
    })
}

/// Per subresource of `layout` (`mips` per array slice; 3D textures have 1
/// slice), the byte span `[from, to)` in tiled memory rounded out to tile
/// alignment.
fn subresource_spans(layout: &victory_formats::texture::Layout, slices: u32, mips: u32) -> Vec<(usize, usize)> {
    use victory_formats::texture::Dimension;
    let d = &layout.desc;
    let block = layout.alignment.max(256);
    let count = slices.saturating_mul(mips);
    (0..count)
        .map(|i| {
            let (slice, mip) = (i / mips, i % mips);
            let m = layout.mips.get(mip as usize)?;
            let (z0, z1) = if d.dimension == Dimension::Tex3d { (0, m.depth.max(1) - 1) } else { (slice, slice) };
            let first = layout.offset(mip, 0, 0, z0).ok()?;
            let last = layout.offset(mip, m.width.max(1) - 1, m.height.max(1) - 1, z1).ok()? + u64::from(d.element_bytes);
            let (from, to) = (first / block * block, last.div_ceil(block) * block);
            Some((from as usize, (to.min(layout.size)) as usize))
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// Fast content hash of a subresource's tiled bytes: `1` if every byte is 0,
/// else `(hash | 4)` (never a sentinel).
fn hash_bytes(bytes: &[u8]) -> u64 {
    if hash_mix() { verified_hash(bytes) } else { tiled_hash::<false>(bytes) }
}

/// Extend coverage to tracked pages and first uploads as in ZverDVD
/// 0.6.5 (098a8d38, inspired by Florida Driving Sim v0.10.2). Use the
/// existing SebMac verifier's rotation for every path.
/// The switch is per process. No hash here is persistent.
#[inline]
fn hash_mix() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HASH_MIX.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_METAL_HASH_MIX").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_METAL_HASH_MIX=1 enabled for texture uploads and dirty pages");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    static TEST_HASH_MIX: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Use the same hash at verification and upload, including the first upload.
/// An odd multiplier leaves a change in bit 63 in that bit alone. Two such
/// changes in the same lane (e.g. two A8 texels 32 bytes apart) then cancel.
/// Selected untracked textures always swap the halves between blocks.
fn verified_hash(bytes: &[u8]) -> u64 {
    tiled_hash::<true>(bytes)
}

#[inline]
fn tiled_word<const MIX: bool>(h: u64, word: u64) -> u64 {
    let h = (h ^ word).wrapping_mul(HashLanes::PRIME);
    if MIX { h.rotate_left(32) } else { h }
}

fn tiled_hash<const MIX: bool>(bytes: &[u8]) -> u64 {
    const PRIME: u64 = HashLanes::PRIME;
    let mix = tiled_word::<MIX>;
    let mut h0 = 0xcbf2_9ce4_8422_2325u64;
    let mut h1 = 0xaf63_dc4c_8601_ec8cu64;
    let mut h2 = 0x9e37_79b9_7f4a_7c15u64;
    let mut h3 = 0x517c_c1b7_2722_0a95u64;
    let mut nz = 0u64;
    let mut blocks = bytes.chunks_exact(32);
    for b in &mut blocks {
        let w0 = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let w1 = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let w2 = u64::from_le_bytes(b[16..24].try_into().unwrap());
        let w3 = u64::from_le_bytes(b[24..32].try_into().unwrap());
        nz |= w0 | w1 | w2 | w3;
        h0 = mix(h0, w0);
        h1 = mix(h1, w1);
        h2 = mix(h2, w2);
        h3 = mix(h3, w3);
    }
    let mut h = ((h0 ^ h1.rotate_left(17)).wrapping_mul(PRIME) ^ h2.rotate_left(31)).wrapping_mul(PRIME) ^ h3.rotate_left(47);
    let mut tail = blocks.remainder().chunks_exact(8);
    for c in &mut tail {
        let w = u64::from_le_bytes(c.try_into().unwrap());
        nz |= w;
        h = mix(h, w);
    }
    for &b in tail.remainder() {
        nz |= u64::from(b);
        h = (h ^ u64::from(b)).wrapping_mul(PRIME);
    }
    if nz == 0 { 1 } else { h | 4 }
}

/// [`hash_bytes`]' four lanes over whole 32-byte blocks.
#[derive(Clone, Copy)]
struct HashLanes {
    h: [u64; 4],
    nz: u64,
}

impl HashLanes {
    const PRIME: u64 = 0x0100_0000_01b3;
    const NEW: Self =
        Self { h: [0xcbf2_9ce4_8422_2325, 0xaf63_dc4c_8601_ec8c, 0x9e37_79b9_7f4a_7c15, 0x517c_c1b7_2722_0a95], nz: 0 };

    #[inline]
    fn block<const MIX: bool>(&mut self, w: [u64; 4]) {
        self.nz |= w[0] | w[1] | w[2] | w[3];
        for (h, w) in self.h.iter_mut().zip(w) {
            *h = tiled_word::<MIX>(*h, w);
        }
    }

    /// The lanes as one word, before any bytes past the last whole block.
    #[inline]
    fn folded(&self) -> u64 {
        let [h0, h1, h2, h3] = self.h;
        ((h0 ^ h1.rotate_left(17)).wrapping_mul(Self::PRIME) ^ h2.rotate_left(31)).wrapping_mul(Self::PRIME) ^ h3.rotate_left(47)
    }
}

#[inline]
fn hash_words(b: &[u8; 32]) -> [u64; 4] {
    std::array::from_fn(|i| u64::from_le_bytes(b[8 * i..8 * i + 8].try_into().unwrap()))
}

/// mac (from macbox-gdk 960466e; `VICTORY_METAL_HASH_ONE_PASS=1`, off by
/// default, `super::streaming`): [`hash_bytes`] of a subresource's bytes
/// `sub`, and in the same pass over them [`hash_bytes`] of each of `pages`
/// (a page's index and its bytes' range in `sub`; ascending, apart, each
/// range a multiple of 32 bytes from `sub`'s start), added to `out` with the
/// index. The same values as a call per range gives, without reading the
/// subresource twice; ranges that do not fit the blocks are hashed apart.
fn hash_sub_and_pages(sub: &[u8], pages: &[(usize, usize, usize)], out: &mut Vec<(usize, u64)>) -> u64 {
    if hash_mix() {
        sub_and_pages::<true>(sub, pages, out)
    } else {
        sub_and_pages::<false>(sub, pages, out)
    }
}

fn sub_and_pages<const MIX: bool>(sub: &[u8], pages: &[(usize, usize, usize)], out: &mut Vec<(usize, u64)>) -> u64 {
    let fits = pages.iter().all(|&(_, lo, hi)| lo % 32 == 0 && hi % 32 == 0 && lo <= hi && hi <= sub.len())
        && pages.windows(2).all(|w| w[0].2 <= w[1].1);
    if !fits {
        let whole = tiled_hash::<MIX>(sub);
        out.extend(pages.iter().map(|&(index, lo, hi)| (index, if whole == 1 { 1 } else { tiled_hash::<MIX>(&sub[lo..hi]) })));
        return whole;
    }
    let mut whole = HashLanes::NEW;
    let mut at = 0;
    for &(index, lo, hi) in pages {
        for b in sub[at..lo].as_chunks::<32>().0 {
            whole.block::<MIX>(hash_words(b));
        }
        let mut page = HashLanes::NEW;
        for b in sub[lo..hi].as_chunks::<32>().0 {
            let w = hash_words(b);
            whole.block::<MIX>(w);
            page.block::<MIX>(w);
        }
        out.push((index, if page.nz == 0 { 1 } else { page.folded() | 4 }));
        at = hi;
    }
    let (blocks, rest) = sub[at..].as_chunks::<32>();
    for b in blocks {
        whole.block::<MIX>(hash_words(b));
    }
    let (mut h, mut nz) = (whole.folded(), whole.nz);
    let (words, bytes) = rest.as_chunks::<8>();
    for &c in words {
        let w = u64::from_le_bytes(c);
        nz |= w;
        h = tiled_word::<MIX>(h, w);
    }
    for &b in bytes {
        nz |= u64::from(b);
        h = (h ^ u64::from(b)).wrapping_mul(HashLanes::PRIME);
    }
    if nz == 0 { 1 } else { h | 4 }
}

/// [`hash_bytes`] of a page's bytes looked at again, `previous` its hash at
/// the look before. mac (`fast`: `VICTORY_METAL_DETILE_FAST=1`, from
/// macbox-gdk 5fc4f60): a page that was all zeros is compared with zeros
/// first, and one that still is is not hashed (counted in `hits`). The
/// value is [`hash_bytes`]' either way.
#[inline]
fn page_hash_again(bytes: &[u8], previous: u64, fast: bool, hits: &mut u64) -> u64 {
    static ZERO: [u8; crate::watch::PAGE] = [0; crate::watch::PAGE];
    if fast && previous == 1 && ZERO.get(..bytes.len()) == Some(bytes) {
        *hits += 1;
        return 1;
    }
    hash_bytes(bytes)
}

/// The memory a look asks the write watch about, start and length, for a
/// texture at `memory` of `full_len` bytes that leaves out its `drop` finest
/// levels (`VICTORY_METAL_TEX_MIP_DROP`), with `VICTORY_METAL_DETILE_FAST=1`
/// (from macbox-gdk f69e6ff, `tracked_span`): from the first byte to the last
/// of the levels it has (`drop..mips`, in every slice; `spans` by
/// `slice * mips + mip`). Nothing is uploaded from the levels left out, so
/// their pages are not guarded and the title's writes to them cost no fault
/// and no look. All of the memory with nothing left out, or where the spans
/// do not say.
fn watched_span(memory: usize, full_len: usize, spans: &[(usize, usize)], slices: u32, mips: u32, drop: u32) -> (usize, usize) {
    if full_len == 0 || mips == 0 || slices == 0 {
        return (memory, 0);
    }
    if drop == 0 || spans.is_empty() {
        return (memory, full_len);
    }
    let (mut lo, mut hi) = (usize::MAX, 0usize);
    for sub in 0..slices.saturating_mul(mips) as usize {
        if sub as u32 % mips >= drop
            && let Some(&(a, b)) = spans.get(sub)
            && a < b
        {
            lo = lo.min(a);
            hi = hi.max(b);
        }
    }
    if lo < hi && hi <= full_len { (memory + lo, hi - lo) } else { (memory, full_len) }
}

/// What a texture's second phase weighs when a look's work is shared out
/// among its threads (largest first, each to the thread with the least so
/// far): its texels, or with `by_bytes` (`VICTORY_METAL_DETILE_FAST=1`, from
/// macbox-gdk 68188b2) the bytes it has to read: the pages the title wrote
/// for a texture uploaded before, all of it for a first upload or memory
/// with no write watch. A large texture with one page written weighed as
/// much as one streamed in whole, and the others piled up beside it.
fn detile_weight(dw: &DirtyWork, by_bytes: bool) -> u64 {
    if !by_bytes {
        return u64::from(dw.tex.width.max(1)) * u64::from(dw.tex.height.max(1)) * u64::from(dw.tex.depth_or_layers.max(1));
    }
    if dw.tried && dw.tracked {
        dw.copy.iter().map(|&(a, b)| b.saturating_sub(a) as u64).sum::<u64>().max(4096)
    } else {
        dw.tex.est_bytes.max(4096)
    }
}

/// mac: `VICTORY_METAL_PARTIAL_UNMAP=1` (off by default): memory taken away
/// from part of a texture leaves the texels on the card (zeros were uploaded
/// over them, in black bands), and a level finer than any viewed is looked at
/// when it is first viewed (it was marked empty at the first look at memory
/// not mapped yet, and what streamed in since was never uploaded).
/// From WinMac d89a219 (dartersfloss, GPL-3.0-or-later), its part in
/// `metal/texture.rs`, fitted to `VICTORY_METAL_DIRECT_READ` and
/// `VICTORY_METAL_DETILE_FAST`.
fn partial_unmap() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_PARTIAL_UNMAP.with(std::cell::Cell::get) {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_PARTIAL_UNMAP");
        if on {
            tracing::info!("VICTORY_METAL_PARTIAL_UNMAP=1: a texture keeps the texels of memory taken away; finer levels are looked at when first viewed");
        }
        on
    })
}

/// Pages of textures whose texels were kept as their memory went.
static PAGES_KEPT: AtomicU64 = AtomicU64::new(0);

/// The pages kept since the last call (the "building releases" line).
pub(crate) fn pages_kept() -> u64 {
    PAGES_KEPT.swap(0, Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    static TEST_PARTIAL_UNMAP: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn all_pages_unmapped(unmapped: &BTreeSet<usize>, a0: usize, b0: usize) -> bool {
    if a0 >= b0 {
        return true;
    }
    if unmapped.is_empty() {
        return false;
    }
    let page = crate::watch::PAGE;
    (a0 / page..b0.div_ceil(page)).all(|p| unmapped.contains(&p))
}

fn read_span(dst: &mut [u8], start: usize, a: usize, b: usize, unmapped: &BTreeSet<usize>, direct: Option<&[(usize, usize)]>, reads: &mut Reads) {
    if a >= b {
        return;
    }
    let page = crate::watch::PAGE;
    let (a0, b0) = (start + a, start + b);
    if unmapped.is_empty() || unmapped.range(a0 / page..b0.div_ceil(page)).next().is_none() {
        copy_title_bytes(dst[a..b].as_mut_ptr(), a0, b - a, direct, reads);
        return;
    }
    let mut cursor = a0;
    while cursor < b0 {
        if unmapped.contains(&(cursor / page)) {
            let end = ((cursor / page) + 1).saturating_mul(page).min(b0);
            dst[cursor - start..end - start].fill(0);
            cursor = end;
        } else {
            let mut end = ((cursor / page) + 1).saturating_mul(page).min(b0);
            while end < b0 && !unmapped.contains(&(end / page)) {
                end = ((end / page) + 1).saturating_mul(page).min(b0);
            }
            copy_title_bytes(dst[cursor - start..end - start].as_mut_ptr(), cursor, end - cursor, direct, reads);
            cursor = end;
        }
    }
}

/// A checksum of `len` bytes at `at`: a word every 256 bytes of a kernel
/// copy of them (the title may unmap the memory meanwhile; the copy fails
/// instead of faulting; reading word by word through the kernel cost tens
/// of ms per texture); 1 for memory not all there. Only for memory the
/// write watch does not track.
fn sampled_sum(at: usize, len: usize) -> u64 {
    checked_sum(at, len, None).0
}

/// mac ([`super::cpu_pictures`]): [`sampled_sum`] of every byte, by the hash
/// that tells two changes apart where [`hash_bytes`] may not.
fn whole_sum(at: usize, len: usize) -> u64 {
    TILED.with(|buf| {
        let mut bytes = buf.borrow_mut();
        if bytes.len() < len {
            bytes.resize(len, 0);
        }
        let slice = &mut bytes[..len];
        if !crate::host::read_into(at as *const u8, slice) {
            return 1;
        }
        // Only this whole-image checksum distinguishes a successful clear
        // from a failed read. The latter keeps the previous GPU contents if
        // memory is missing. A later all-zero image must still clear them.
        // Sampled checksums are odd, and nonzero verified hashes have bit 2
        // set. Leave the separate per-subresource blank value (1) intact.
        match verified_hash(slice) {
            1 => 2,
            h => h,
        }
    })
}

// Opt in by measured shape, e.g. VICTORY_METAL_VERIFY_UNTRACKED=256x32@10.
// Only a single complete 2D subresource can be compared to hashes[0].
fn parse_verify_shape(s: &str) -> Option<(u32, u32, u64)> {
    let (size, format) = s.split_once('@')?;
    let (w, h) = size.split_once('x')?;
    let key = (w.parse().ok()?, h.parse().ok()?, format.parse().ok()?);
    (key.0 > 0 && key.1 > 0 && key.2 > 0).then_some(key)
}

fn verification_shape() -> Option<(u32, u32, u64)> {
    static SHAPE: OnceLock<Option<(u32, u32, u64)>> = OnceLock::new();
    *SHAPE.get_or_init(|| std::env::var("VICTORY_METAL_VERIFY_UNTRACKED").ok().and_then(|s| parse_verify_shape(&s)))
}

fn verify_untracked(t: &MetalTexture) -> bool {
    verify_shape_matches(t, verification_shape())
}

fn verify_shape_matches(t: &MetalTexture, shape: Option<(u32, u32, u64)>) -> bool {
    shape == Some((t.width, t.height, t.format))
        && t.kind == kind::TWO
        && t.samples == 1
        && t.mips == 1
        && t.depth_or_layers == 1
        && t.drop == 0
        && t.watched.0 == t.memory
        && t.spans.as_slice() == [(0, t.watched.1)]
        && t.layout.as_ref().is_some_and(|l| {
            l.desc.dimension == victory_formats::texture::Dimension::Tex2d && l.size == t.watched.1 as u64
        })
}

// The second return value permits the normal sampled fast path. Never read
// the scratch buffer after a failed copy. Keep the existing failure sentinel.
fn checked_sum(at: usize, len: usize, verify: Option<&MetalTexture>) -> (u64, bool) {
    TILED.with(|buf| {
        let mut bytes = buf.borrow_mut();
        if bytes.len() < len {
            bytes.resize(len, 0);
        }
        let slice = &mut bytes[..len];
        if !crate::host::read_into(at as *const u8, slice) {
            return (1, true);
        }
        let mut sum = 0x9e37_79b9_7f4a_7c15u64;
        for offset in (0..len.saturating_sub(8)).step_by(256) {
            let word = u64::from_le_bytes(slice[offset..offset + 8].try_into().unwrap());
            sum = (sum ^ word).wrapping_mul(0x100_0000_01b3).rotate_left(5);
        }
        let sum = sum | 1;
        let Some(t) = verify else { return (sum, true) };
        if t.sum.load(Ordering::Relaxed) != sum {
            return (sum, false);
        }
        // Reuse this CPU copy. No second title read, persistent snapshot,
        // wait for the uploader or change to the per-frame scan budget.
        let actual = verified_hash(slice);
        let previous = t.state.try_lock().ok().and_then(|s| s.hashes.first().copied());
        (sum, previous == Some(actual))
    })
}

/// The arguments of `texture`'s view at `key` (levels and slices as ours).
fn view_args(texture: Handle, key: ViewKey) -> ViewArgs {
    let (format, kind, level, levels, slice, slices, swizzle) = key;
    ViewArgs {
        texture,
        format,
        kind,
        level: u64::from(level),
        levels: u64::from(levels),
        slice: u64::from(slice),
        slices: u64::from(slices),
        swizzle,
        ..Default::default()
    }
}

/// mac (`VICTORY_METAL_RT_LAZY_USAGE`): held for writing while a texture
/// is promoted, for reading by every submission (`super::Metal::submit`),
/// so that a submission either comes before a promotion, or after it with
/// its slots rewritten ([`repoint_promoted`]).
pub(crate) static PROMOTING: RwLock<()> = RwLock::new(());

/// Promotions whose slots are still to be rewritten: the serial of each
/// one's copy and its texture ids, old and new (its own and its views').
static REPOINTS: Mutex<Vec<(u64, Vec<[u64; 2]>)>> = Mutex::new(Vec::new());
static REPOINTS_WAITING: AtomicUsize = AtomicUsize::new(0);

/// Whether promotions wait for their slots to be rewritten.
pub(crate) fn repoints_waiting() -> bool {
    REPOINTS_WAITING.load(Ordering::Acquire) != 0
}

/// Promotes lazily made texture `t` for `need` ([`promote_in`]): its
/// successor, the texture already made for it, or `None` if it cannot be.
fn promote(t: &MetalTexture, need: super::rt_usage::Need) -> Option<Arc<MetalTexture>> {
    if let Some(n) = t.successor.get() {
        return Some(n.clone());
    }
    let lazy = t.lazy.as_ref()?;
    // Its key was made for its memory (`texture_of`): that memory's map.
    let mut guard = texture_shard(t.memory).write().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(TextureMap::default);
    match map.get(&lazy.key).filter(|c| std::ptr::eq(Arc::as_ptr(c), t)).cloned() {
        Some(own) => promote_in(map, &own, need),
        None => t.successor.get().cloned(),
    }
}

/// Promotes lazily made texture `old`, its memory's map of `TEXTURES` (`map`) locked: a
/// texture of its shape with shader write and pixel format views takes its
/// place there, with a view for each of its views; the bridge copies its
/// texels into that one after everything submitted so far and has every
/// stream submitted after it name that one where it names `old` or one of
/// its views (`Metal::promote`). From then on `old`'s views are the new
/// one's, and the next submission first rewrites the heap slots that name
/// `old`'s texture ids ([`repoint_promoted`]). The new texture is made
/// with more usage than it needs, so it is no candidate and is never
/// promoted again. `None` if a texture or view cannot be made or the copy
/// is refused (the caller then makes one as before, without the texels).
fn promote_in(
    map: &mut TextureMap,
    old: &Arc<MetalTexture>,
    need: super::rt_usage::Need,
) -> Option<Arc<MetalTexture>> {
    if let Some(n) = old.successor.get() {
        return Some(n.clone());
    }
    let lazy = old.lazy.as_ref()?;
    let m = super::metal()?;
    let refuse = |why: &str| {
        super::rt_usage::note_refused();
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 5 {
            tracing::warn!(memory = format_args!("{:#x}", old.memory), w = old.width, h = old.height, format = old.format, ?need, why, "metal: a render target made without shader write and pixel format views was not promoted");
        }
        None
    };
    let full = old.usage | 0x10 | if format::shader_writable(old.format) { 2 } else { 0 };
    let Some(new) = make(old.memory, &lazy.desc, full, None) else {
        return refuse("no texture");
    };
    let shape = |t: &MetalTexture| (t.format, t.kind, t.width, t.height, t.depth_or_layers, t.mips, t.samples, t.drop);
    if shape(&new) != shape(old) || new.usage & (2 | 0x10) == 0 {
        return refuse("another shape");
    }
    new.gpu_written.store(old.gpu_written.load(Ordering::Relaxed), Ordering::Relaxed);
    new.written.store(old.written.load(Ordering::Relaxed), Ordering::Relaxed);
    new.min_viewed_mip.store(old.min_viewed_mip.load(Ordering::Relaxed), Ordering::Relaxed);
    let new = Arc::new(new);
    let _promoting = PROMOTING.write().unwrap_or_else(|e| e.into_inner());
    // No view of `old` is made from here on (`MetalTexture::view` checks
    // its successor under this lock).
    let views = old.views.write().unwrap_or_else(|e| e.into_inner());
    let mut handles = vec![[old.handle, new.handle]];
    let mut ids = vec![[old.resource_id, new.resource_id]];
    {
        let mut new_views = new.views.write().unwrap_or_else(|e| e.into_inner());
        for (&key, v) in views.iter() {
            let Some(nv) = m.texture_view(view_args(new.handle, key)) else {
                return refuse("no view");
            };
            handles.push([v.handle, nv.handle]);
            ids.push([v.resource_id, nv.resource_id]);
            new_views.insert(key, nv);
        }
    }
    let serial = match m.promote(old.handle, new.handle, &handles) {
        Ok(serial) => serial,
        Err(e) => return refuse(&e),
    };
    let _ = old.successor.set(new.clone());
    drop(views);
    map.insert(lazy.key, new.clone());
    {
        let mut repoints = REPOINTS.lock().unwrap_or_else(|e| e.into_inner());
        repoints.push((serial, ids));
        REPOINTS_WAITING.store(repoints.len(), Ordering::Release);
    }
    let width = (old.width >> old.drop).max(1);
    let layers = if old.kind == kind::THREE { 1 } else { old.depth_or_layers };
    super::rt_usage::note_promoted(need, super::rt_usage::bytes_of(width, old.height, layers, old.format));
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 5 {
        tracing::info!(memory = format_args!("{:#x}", old.memory), w = old.width, h = old.height, format = old.format, views = handles.len() - 1, ?need, serial, "metal: render target promoted to shader write and pixel format views");
    }
    Some(new)
}

/// Before a submission (`super::Metal::submit`): waits until the GPU has
/// copied each promoted texture, then rewrites the heap slots naming its old
/// texture ids. Earlier submissions read those slots until then, so they
/// must be done first; the copy comes after all of them on the one queue.
/// Called with no slot lock held.
pub(crate) fn repoint_promoted(m: &super::Metal) {
    let taken = {
        let mut repoints = REPOINTS.lock().unwrap_or_else(|e| e.into_inner());
        REPOINTS_WAITING.store(0, Ordering::Release);
        std::mem::take(&mut *repoints)
    };
    let Some(serial) = taken.iter().map(|(s, _)| *s).max() else { return };
    let start = std::time::Instant::now();
    if m.wait(serial, std::time::Duration::from_secs(10)) < serial {
        tracing::warn!(serial, "metal: a promoted render target's copy did not finish in 10 s; its slots are rewritten anyway");
    }
    let wait_ns = start.elapsed().as_nanos() as u64;
    let ids: HashMap<u64, u64> = taken.iter().flat_map(|(_, ids)| ids.iter().map(|&[a, b]| (a, b))).collect();
    let slots = crate::descriptor::metal::repoint(&ids);
    super::rt_usage::note_repointed(slots, wait_ns);
}

impl MetalTexture {
    /// Can a compute pass write the target, keeping the usual promotion checks?
    pub(crate) fn shader_write_possible(&self) -> bool {
        self.usage & 2 != 0 || (self.lazy.is_some() && format::shader_writable(self.format))
    }

    /// mac (`VICTORY_METAL_R8_ATOMICS`): an R8Uint texture kept as R32Uint
    /// ([`super::wide_r8`]).
    pub(crate) fn wide_r8(&self) -> bool {
        super::wide_r8::is(self.format, self.console_format)
    }

    /// What `super::evict_watch` says of it (`frame`: of an eviction).
    fn watch_info(&self, frame: u64) -> super::evict_watch::Info {
        super::evict_watch::Info {
            bytes: self.est_bytes,
            format: self.format,
            width: self.width,
            height: self.height,
            depth_or_layers: self.depth_or_layers,
            mips: self.mips,
            frame,
        }
    }

    /// A view of it in `format` (a Metal pixel format) as `kind`, over
    /// levels `[level, level + levels)` and slices `[slice, slice + slices)`,
    /// with optional channel `swizzle` (0: identity); the texture itself when
    /// that is all of it in its own format with identity swizzle.
    pub(crate) fn view(&self, key: ViewKey) -> Option<Object> {
        #[cfg(test)]
        if REFUSE_DEPTH_VIEW.get() == Some((self.handle, key.4)) {
            REFUSE_DEPTH_VIEW.set(None);
            return None;
        }
        let title_key = key;
        // mac: a promoted texture's views are its successor's.
        if let Some(n) = self.successor.get() {
            return n.view(title_key);
        }
        let (format, kind, level, levels, slice, slices, swizzle) = key;
        // mac (`VICTORY_METAL_R8_ATOMICS`): the format its views have.
        let format = if self.wide_r8() { super::wide_r8::view_format(format)? } else { format };
        // Metal stops the process on a view it does not make.
        if !format::view_compatible(self.format, format) {
            return None;
        }
        // mac: a view in another layout of a texture made without pixel
        // format views promotes it first (`VICTORY_METAL_RT_LAZY_USAGE`).
        if self.lazy.is_some() && super::rt_usage::layout_view(self.format, format) {
            if super::rt_usage::on() {
                super::rt_usage::note_need(self.handle, &self.census, super::rt_usage::Need::View);
            }
            return promote(self, super::rt_usage::Need::View).and_then(|n| n.view(title_key));
        }
        let full_slices = if self.kind == kind::THREE { 1 } else { self.depth_or_layers };
        // The title's levels `[level, level + levels)` as ours, never empty.
        let (level, levels) = if self.drop == 0 {
            (level, levels)
        } else {
            let (first, end) = (level.max(self.drop) - self.drop, (level + levels).max(self.drop + 1) - self.drop);
            (first, end - first)
        };
        let key = (format, kind, level, levels, slice, slices, swizzle);
        if format == self.format
            && kind == self.kind
            && level == 0
            && levels == self.mips - self.drop
            && slice == 0
            && slices == full_slices
            && swizzle == 0
        {
            super::streaming::tick(super::streaming::C::ViewWhole);
            return Some(Object { handle: self.handle, resource_id: self.resource_id });
        }
        if let Some(v) = self.views.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
            super::streaming::tick(super::streaming::C::ViewKept);
            return Some(*v);
        }
        let mut views = self.views.write().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = views.get(&key) {
            super::streaming::tick(super::streaming::C::ViewKept);
            return Some(*v);
        }
        // Promoted meanwhile: no view of it is made after its views were
        // copied to its successor's (`promote_in` holds this lock then).
        if let Some(n) = self.successor.get() {
            drop(views);
            return n.view(title_key);
        }
        if super::rt_usage::on() && super::rt_usage::layout_view(self.format, format) {
            super::rt_usage::note_need(self.handle, &self.census, super::rt_usage::Need::View);
        }
        let v = super::metal()?.texture_view(view_args(self.handle, key))?;
        views.insert(key, v);
        super::streaming::tick(super::streaming::C::ViewMade);
        Some(v)
    }

    /// A promotion redirects the old texture's handle and all its views
    /// at submit time. Its successor cannot itself be promoted. Compare
    /// the recorded targets directly, even if promotion happened while
    /// a batch was being gathered. No cloned Arc or map lookup is needed.
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        self.handle == other.handle
            || self.successor.get().is_some_and(|n| n.handle == other.handle)
            || other.successor.get().is_some_and(|n| n.handle == self.handle)
    }

    /// The texture it was promoted to, if it was (`VICTORY_METAL_RT_LAZY_USAGE`).
    pub(crate) fn promoted(&self) -> Option<Arc<MetalTexture>> {
        self.successor.get().cloned()
    }

    /// Lazily creates a compute-writable twin (colour textures for the depth
    /// and optional stencil planes) so compute UAV writes of 16-bit/32-bit
    /// depth and 8-bit stencil can be converted cleanly into this depth texture.
    pub(crate) fn depth_twin(&self) -> Option<&DepthTwin> {
        self.twin
            .get_or_init(|| {
                if self.samples != 1 || !format::has_depth(self.format) || self.kind == kind::THREE {
                    return None;
                }
                let (formats, is_u16): (&[u64], bool) = match self.console_format {
                    53 | 55 => (&[mtl::R16_UINT], true),
                    39..=41 => (&[mtl::R32_UINT], false),
                    118..=120 => (&[mtl::R16_UINT, mtl::R8_UINT], true),
                    19..=22 | 44..=47 => (&[mtl::R32_UINT, mtl::R8_UINT], false),
                    _ if self.format == mtl::DEPTH16_UNORM => (&[mtl::R16_UINT], true),
                    _ if self.format == mtl::DEPTH32_FLOAT => (&[mtl::R32_UINT], false),
                    _ if self.format == mtl::DEPTH32_FLOAT_STENCIL8 => (&[mtl::R32_UINT, mtl::R8_UINT], false),
                    _ => return None,
                };
                let m = super::metal()?;
                let mut planes = Vec::with_capacity(formats.len());
                for &fmt in formats {
                    let made = m.texture(TextureArgs {
                        kind: self.kind,
                        format: fmt,
                        width: u64::from(self.width),
                        height: u64::from(self.height),
                        depth: 1,
                        layers: u64::from(self.depth_or_layers.max(1)),
                        levels: u64::from(self.mips.max(1)),
                        samples: 1,
                        usage: 1 | 2 | 0x10,
                        storage: 2,
                        ..Default::default()
                    })?;
                    planes.push(Arc::new(MetalTexture {
                        handle: made.handle,
                        resource_id: made.resource_id,
                        format: fmt,
                        console_format: 0,
                        kind: self.kind,
                        width: self.width,
                        height: self.height,
                        depth_or_layers: self.depth_or_layers,
                        mips: self.mips,
                        samples: 1,
                        target: true,
                        gpu_written: AtomicBool::new(true),
                        usage: 1 | 2 | 0x10,
                        memory: 0,
                        layout: None,
                        spans: Vec::new(),
                        watched: (0, 0),
                        state: Mutex::new(RefreshState::default()),
                        tracked: Mutex::new(None),
                        tracked_state: AtomicU8::new(2),
                        picture: false,
                        turn: crate::metal::cpu_pictures::Turn::new(),
                        small: false,
                        slot_took: AtomicU64::new(u64::MAX),
                        again: AtomicBool::new(false),
                        tracked_bit: AtomicU32::new(u32::MAX),
                        tried: AtomicBool::new(true),
                        min_viewed_mip: AtomicU8::new(0),
                        needs_mip_upload: AtomicBool::new(false),
                        checked: AtomicU64::new(u64::MAX),
                        sum: AtomicU64::new(0),
                        uploading: AtomicBool::new(false),
                        listed: AtomicBool::new(false),
                        queued_untried: AtomicBool::new(false),
                        live_slots: AtomicUsize::new(0),
                        last_used: AtomicU64::new(0),
                        est_bytes: 0,
                        full_bytes: 0,
                        views: RwLock::new(HashMap::new()),
                        drop: 0,
                        twin: OnceLock::new(),
                        written: AtomicU64::new(u64::MAX),
                        depth_use: AtomicU64::new(0),
                        census: AtomicU8::new(0),
                        lazy: None,
                        successor: OnceLock::new(),
                        card: false,
                    }));
                }
                tracing::info!(
                    console = self.console_format,
                    format = self.format,
                    w = self.width,
                    h = self.height,
                    layers = self.depth_or_layers,
                    mips = self.mips,
                    is_u16,
                    planes = planes.len(),
                    "metal: created writable depth twin"
                );
                Some(DepthTwin { planes, is_u16, newer: AtomicU8::new(DEPTH) })
            })
            .as_ref()
    }

    pub(crate) fn twin_newer(&self) -> Option<&AtomicU8> {
        self.twin.get().and_then(Option::as_ref).map(|t| &t.newer)
    }

    /// Records compute conversions between this depth/stencil texture and its
    /// writable twin (`to_depth`: twin -> depth/stencil, else depth/stencil -> twin).
    pub(crate) fn record_twin_sync(&self, to_depth: bool, stream: &mut Stream) -> bool {
        let Some(twin) = self.twin.get().and_then(Option::as_ref) else {
            return false;
        };
        let layers = self.depth_or_layers.max(1);
        let mips = self.mips.max(1);
        let depth_mode = match (twin.is_u16, to_depth) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        let twin_fmt = if twin.is_u16 { mtl::R16_UINT } else { mtl::R32_UINT };
        // A single missing view leaves the copy incomplete even when
        // another layer was recorded. Keep the source authoritative.
        let stencil = twin.planes.len() > 1 && format::has_stencil(self.format);
        let mut recorded = 0u64;
        for slice in 0..layers {
            for level in 0..mips {
                let w = (self.width >> level).max(1);
                let h = (self.height >> level).max(1);
                if let (Some(tv), Some(dv)) = (
                    twin.planes[0].view((twin_fmt, kind::TWO, level, 1, slice, 1, 0)),
                    self.view((self.format, kind::TWO, level, 1, slice, 1, 0)),
                ) {
                    let (src, dst) = if to_depth { (tv.handle, dv.handle) } else { (dv.handle, tv.handle) };
                    stream.sync_depth(depth_mode, src, dst, w, h);
                    recorded += 1;
                }
                if stencil
                    && let Some(st_plane) = twin.planes.get(1)
                    && let (Some(tv), Some(sv)) = (
                        st_plane.view((mtl::R8_UINT, kind::TWO, level, 1, slice, 1, 0)),
                        self.view((mtl::X32_STENCIL8, kind::TWO, level, 1, slice, 1, 0)),
                    )
                {
                    let (src, dst) = if to_depth { (tv.handle, sv.handle) } else { (sv.handle, tv.handle) };
                    stream.sync_depth(if to_depth { 4 } else { 5 }, src, dst, w, h);
                    recorded += 1;
                }
            }
        }
        recorded == u64::from(layers) * u64::from(mips) * (1 + u64::from(stencil))
    }

    /// Attaches a write-watch tracker for this texture if eligible (`tracked_state == 0`).
    fn ensure_tracked(&self) -> bool {
        match self.tracked_state.load(Ordering::Acquire) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        if self.layout.is_none() {
            self.tracked_state.store(2, Ordering::Release);
            return false;
        }
        // All of its memory, or with `VICTORY_METAL_DETILE_FAST=1` what it uploads from ([`watched_span`]).
        let (start, len) = self.watched;
        let made = crate::watch::track(start, len, true).filter(|t| t.untracked(start, start + len).is_empty());
        let mut g = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        if self.tracked_state.load(Ordering::Relaxed) != 0 {
            let st = self.tracked_state.load(Ordering::Relaxed);
            drop(g);
            drop(made);
            return st == 1;
        }
        match made {
            Some(t) => {
                self.tracked_bit.store(t.bit().unwrap_or(u32::MAX), Ordering::Relaxed);
                *g = Some(t);
                self.tracked_state.store(1, Ordering::Release);
                true
            }
            None => {
                self.tracked_bit.store(u32::MAX, Ordering::Relaxed);
                self.tracked_state.store(2, Ordering::Release);
                false
            }
        }
    }

    /// Drops this texture's write-watch tracker (called outside `VIEWED` / descriptor locks).
    fn detach_tracked(&self) {
        drop(self.take_tracked());
    }

    /// Takes this texture's write-watch tracker from it, for the caller to
    /// drop ([`MetalTexture::detach_tracked`] at once; [`detach_paced`] in
    /// its turn).
    fn take_tracked(&self) -> Option<crate::watch::Tracked> {
        let mut g = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        self.tracked_bit.store(u32::MAX, Ordering::Relaxed);
        if self.tracked_state.load(Ordering::Relaxed) == 1 {
            self.tracked_state.store(0, Ordering::Release);
        }
        g.take()
    }

    /// The GPU wrote the texture (a copy into it): mark it GPU-written so
    /// stale CPU memory is never uploaded over it (matching D3D12's `host_written`).
    pub(crate) fn gpu_wrote(&self) {
        self.written.store(crate::frame::current(), Ordering::Relaxed);
        self.gpu_written.store(true, Ordering::Relaxed);
        self.tried.store(true, Ordering::Relaxed);
    }

    /// Records into `stream` the upload of what the title wrote into the
    /// memory, if it was never uploaded or changed since (looked at once in
    /// frame `frame`); the staging memory to keep until the GPU has run the
    /// stream.
    #[cfg(test)]
    pub(crate) fn refresh(&self, frame: u64, stream: &mut Stream) -> Option<Staging> {
        let (tracked, tried, copy, zero, sum) = self.take_dirty_inner(frame, false)?;
        let mut cmds = Vec::new();
        let mut batch = StagingBatch::default();
        self.detile_dirty_inner(tracked, tried, &copy, &zero, sum, &mut cmds, &mut batch, None);
        for c in cmds {
            stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
        }
        batch.finish()
    }

    /// Like [`refresh`], without the once-per-frame `checked` short-circuit,
    /// for copy sources (`CopyTextureRegion`) whose memory may have been
    /// written again later in the same frame.
    pub(crate) fn refresh_now(&self, frame: u64, stream: &mut Stream) -> Option<Staging> {
        let prev = self.min_viewed_mip.swap(0, Ordering::AcqRel);
        if prev != 0 {
            self.needs_mip_upload.store(true, Ordering::Release);
        }
        let (tracked, tried, copy, zero, sum) = self.take_dirty_inner(frame, true)?;
        let mut cmds = Vec::new();
        let mut batch = StagingBatch::default();
        // (Read through the kernel, with `VICTORY_METAL_DIRECT_READ=1` too: one texture, on a recording thread.)
        self.detile_dirty_inner(tracked, tried, &copy, &zero, sum, &mut cmds, &mut batch, None);
        for c in cmds {
            stream.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
        }
        batch.finish()
    }

    /// mac ([`super::cpu_pictures`]): the uploads the texture needs in frame
    /// `frame`, before a list that reads it runs. None of memory with a write
    /// watch, which tells the looks of every write.
    fn take_for_list(&self, frame: u64, cmds: &mut Vec<UploadCmd>, batch: &mut StagingBatch) {
        if self.tracked_state.load(Ordering::Acquire) != 2 {
            return;
        }
        if self.turn.taken(frame) && self.tried.load(Ordering::Relaxed) {
            // The upload of a look begun before may still be queued after the
            // list's: every level is sent again whatever its hash.
            self.sum.store(0, Ordering::Relaxed);
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.hashes.iter_mut().filter(|h| **h != 0).for_each(|h| *h = 2);
        }
        let Some(look) = self.look_begin(frame, true) else { return };
        let Some((tracked, tried, copy, zero, sum)) = self.take_dirty_looked(&Look { whole: true, ..look }) else { return };
        self.detile_dirty_inner(tracked, tried, &copy, &zero, sum, cmds, batch, None);
    }

    fn take_dirty(self: &Arc<Self>, frame: u64) -> Option<DirtyWork> {
        let (tracked, tried, copy, zero, sum) = self.take_dirty_inner(frame, false)?;
        Some(DirtyWork { tex: self.clone(), tracked, tried, copy, zero, sum })
    }

    fn take_dirty_inner(&self, frame: u64, force_check: bool) -> Option<(bool, bool, Vec<(usize, usize)>, Vec<(usize, usize)>, u64)> {
        let look = self.look_begin(frame, force_check)?;
        self.take_dirty_looked(&look)
    }

    /// The start of a look at the texture's memory in frame `frame`: none
    /// for a texture the GPU writes, one looked at in this frame already
    /// (unless `force_check`), or one with nothing to upload. Takes the
    /// frame's look and the wait of a finer mip
    /// ([`MetalTexture::take_dirty_looked`] goes on from it; apart for
    /// [`take_dirty_batch`]).
    fn look_begin(&self, frame: u64, force_check: bool) -> Option<Look> {
        if self.target || self.gpu_written.load(Ordering::Relaxed) {
            return None;
        }
        let prev_frame = self.checked.swap(frame, Ordering::Relaxed);
        if !force_check && prev_frame == frame {
            return None;
        }
        let layout = self.layout.as_ref()?;
        // What the write watch is asked about (the tracker's own memory).
        let (memory, len) = self.watched;
        if len == 0 {
            return None;
        }
        let tried = self.tried.load(Ordering::Relaxed);
        let mip_needed = self.needs_mip_upload.swap(false, Ordering::AcqRel);
        let slices = if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d { 1 } else { self.depth_or_layers };
        let mips = self.mips.min(layout.mips.len() as u32);
        if slices.saturating_mul(mips) == 0 {
            return None;
        }
        Some(Look { memory, len, tried, mip_needed, whole: self.small })
    }

    /// The rest of a look begun ([`MetalTexture::look_begin`]): the dirty
    /// pages taken (or the checksum of memory with no write watch) and the
    /// upload claimed.
    fn take_dirty_looked(&self, look: &Look) -> Option<(bool, bool, Vec<(usize, usize)>, Vec<(usize, usize)>, u64)> {
        let Look { memory, len, tried, mip_needed, whole } = *look;
        let is_tracked = self.ensure_tracked();
        let (copy, zero, sum) = if is_tracked {
            let g = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = g.as_ref() else { return None };
            if tried && !mip_needed && t.clean() {
                return None;
            }
            let (copy, zero) = t.take_split(memory, memory + len);
            if tried && !mip_needed && copy.is_empty() && zero.is_empty() {
                return None;
            }
            (copy, zero, 0)
        } else {
            // mac: a whole copy of the memory each time (`super::upload_stats`, log only).
            let summing = std::time::Instant::now();
            let (sum, can_skip) = if whole {
                (whole_sum(memory, len), true)
            } else if tried && !mip_needed && verify_untracked(self) {
                checked_sum(memory, len, Some(self))
            } else {
                (sampled_sum(memory, len), true)
            };
            super::upload_stats::since(Stat::SumNs, summing);
            super::upload_stats::add(Stat::Sums, 1);
            super::upload_stats::add(Stat::SumBytes, len as u64);
            if can_skip && tried && !mip_needed && self.sum.load(Ordering::Relaxed) == sum {
                return None;
            }
            (Vec::new(), Vec::new(), sum)
        };
        if self.uploading.swap(true, Ordering::Acquire) {
            if mip_needed {
                self.needs_mip_upload.store(true, Ordering::Release);
            }
            if is_tracked {
                let g = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = g.as_ref() {
                    t.retry(&copy);
                    t.retry(&zero);
                }
            }
            return None;
        }
        Some((is_tracked, tried, copy, zero, sum))
    }

    fn detile_dirty(&self, dw: &DirtyWork, cmds: &mut Vec<UploadCmd>, batch: &mut StagingBatch) {
        self.detile_dirty_inner(dw.tracked, dw.tried, &dw.copy, &dw.zero, dw.sum, cmds, batch, None);
    }

    /// mac (`VICTORY_METAL_DIRECT_READ=1`): `direct` for a caller inside
    /// `crate::watch::with_metal_physical_read`: the wraps over the
    /// texture's memory if a reservation holds all of it, none if not
    /// ([`detile_bucket`]). `None` reads everything through the kernel, as
    /// without the switch.
    #[allow(clippy::too_many_arguments)]
    fn detile_dirty_inner(
        &self,
        is_tracked: bool,
        tried: bool,
        copy: &[(usize, usize)],
        zero: &[(usize, usize)],
        sum: u64,
        cmds: &mut Vec<UploadCmd>,
        batch: &mut StagingBatch,
        direct: Option<&[(usize, usize)]>,
    ) {
        let Some(layout) = self.layout.as_ref() else {
            self.uploading.store(false, Ordering::Release);
            return;
        };
        if super::evict_watch::on() {
            super::evict_watch::filling(self.handle);
        }
        // Counted when it goes, at whichever return.
        let mut reads = Reads::default();
        // mac (`VICTORY_METAL_DELIVERY_LOG=1`, log only): timed by step, and all of it.
        use crate::delivery_log::{Step, clock, step};
        let _all = crate::delivery_log::timed_all();
        let (memory, len) = (self.memory, layout.size as usize);
        let slices = if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d { 1 } else { self.depth_or_layers };
        let mips = self.mips.min(layout.mips.len() as u32);
        let sub_count = slices.saturating_mul(mips) as usize;
        // mac (`VICTORY_METAL_DIRTY_WHY=1`, log only): what marked the pages
        // this look took, asked before the state's lock is taken.
        let whys = (crate::dirty_why::on() && is_tracked && tried).then(|| {
            let runs: Vec<(usize, usize)> = copy.iter().chain(zero).copied().collect();
            let g = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref().map(|t| t.why_taken(&runs)).unwrap_or_default()
        });
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.hashes.len() != sub_count {
            st.hashes.resize(sub_count, 0);
        }
        let span = |sub: usize| self.spans.get(sub).copied().unwrap_or((0, len));
        let page = crate::watch::PAGE;
        let first_page = memory / page;
        let num_pages = (memory + len).div_ceil(page).saturating_sub(first_page);
        if is_tracked && st.page_hashes.len() != num_pages {
            st.page_hashes.resize(num_pages, 0);
        }
        let page_range = |pi: usize| -> (usize, usize) {
            let p = first_page + pi;
            ((p * page).max(memory) - memory, ((p + 1) * page).min(memory + len) - memory)
        };
        let mut tiled_vec = TILED.with(|buf| buf.take());
        let ensure_tiled = |v: &mut Vec<u8>| {
            if v.len() < len {
                v.resize(len, 0);
            }
        };
        type Band = Option<(std::ops::Range<u32>, std::ops::Range<usize>)>;
        // mac (`VICTORY_METAL_DETILE_FAST=1`, `super::streaming`).
        let fast = super::streaming::on(super::streaming::Switch::DetileFast);
        let mut changed_pages: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut plan: Vec<(usize, Band)> = Vec::new();
        let mut first_upload_subs: Vec<usize> = Vec::new();
        if is_tracked {
            for &(f, e) in copy {
                for p in f / page..e.div_ceil(page) {
                    st.unmapped.remove(&p);
                }
            }
            for &(f, e) in zero {
                for p in f / page..e.div_ceil(page) {
                    st.unmapped.insert(p);
                }
            }
            let min_mip = {
                let v = self.min_viewed_mip.load(Ordering::Acquire);
                if v == u8::MAX || u32::from(v) >= mips { 0 } else { u32::from(v) }
            };
            // The pages wholly inside a subresource, by their index here.
            let own_pages = |sub: usize| {
                let (a, b) = span(sub);
                let (p0, p1) = ((memory + a) / page, (memory + b).div_ceil(page));
                (p0.max(first_page)..p1.min(first_page + num_pages)).map(move |p| p - first_page).filter(move |&pi| {
                    let (olo, ohi) = page_range(pi);
                    olo >= a && ohi <= b
                })
            };
            let keeps = partial_unmap();
            if !tried && copy.is_empty() {
                if keeps {
                    // Empty now: the levels viewed. A finer one is looked at when it is first viewed.
                    for sub in (0..sub_count).filter(|&sub| sub as u32 % mips >= min_mip) {
                        st.hashes[sub] = 1;
                        for pi in own_pages(sub) {
                            st.page_hashes[pi] = 1;
                        }
                    }
                } else {
                    st.hashes.fill(1);
                    st.page_hashes.fill(1);
                }
                self.tried.store(true, Ordering::Relaxed);
                self.uploading.store(false, Ordering::Release);
                TILED.with(|buf| {
                    let mut slot = buf.borrow_mut();
                    if tiled_vec.capacity() > slot.capacity() {
                        *slot = tiled_vec;
                    }
                });
                return;
            }
            // Writes to levels finer than any viewed are taken here and uploaded nowhere:
            // those levels are new again, for when they are first viewed.
            if keeps && tried && min_mip > 0 {
                for sub in (0..sub_count).filter(|&sub| (sub as u32 % mips) < min_mip) {
                    let (a, b) = span(sub);
                    if copy.iter().chain(zero).any(|&(f, e)| f < memory + b && memory + a < e) {
                        st.hashes[sub] = 0;
                        for pi in own_pages(sub) {
                            st.page_hashes[pi] = 0;
                        }
                    }
                }
            }
            let mut unmapped_pages: Vec<(usize, usize, usize)> = Vec::new();
            // On re-uploads, hash each touched 64 KiB page slice belonging to this
            // texture first so false-dirty, shared-page and unchanged re-faults
            // skip detiling and GPU blits altogether.
            let real_changed: Vec<(usize, usize)> = if tried {
                let mut dirty_pis: Vec<usize> = Vec::new();
                for &(f, e) in copy.iter().chain(zero) {
                    let lo = f.max(memory) / page;
                    let hi = e.min(memory + len).div_ceil(page);
                    for p in lo..hi {
                        if p >= first_page && p - first_page < num_pages {
                            dirty_pis.push(p - first_page);
                        }
                    }
                }
                dirty_pis.sort_unstable();
                dirty_pis.dedup();
                if !dirty_pis.is_empty() {
                    if direct.is_none() {
                        ensure_tiled(&mut tiled_vec);
                    }
                    // mac (`VICTORY_METAL_DETILE_FAST=1`): the pages found all zeros as before, without a hash.
                    let mut zero_pages = 0u64;
                    for pi in dirty_pis {
                        let p = first_page + pi;
                        let (off_lo, off_hi) = page_range(pi);
                        if off_lo >= off_hi {
                            continue;
                        }
                        let t = clock();
                        if t.is_some()
                            && let Some(w) = &whys
                        {
                            let why = w.iter().find(|&&(q, _)| q == p).and_then(|&(_, w)| w);
                            crate::delivery_log::page_marked(crate::dirty_why::marked_as(why), off_hi - off_lo);
                        }
                        let read = if st.unmapped.contains(&p) { 0 } else { off_hi - off_lo };
                        if keeps && read == 0 {
                            // Gone, not zeroed: what is on the card stays, no black band is uploaded.
                            if st.page_hashes[pi] != 1 {
                                unmapped_pages.push((pi, off_lo, off_hi));
                            }
                            continue;
                        }
                        let new_hash = if st.unmapped.contains(&p) {
                            1
                        } else if let Some(wraps) = direct {
                            // mac (`VICTORY_METAL_DIRECT_READ=1`): where it is, or from a page's copy.
                            hash_title_page(memory + off_lo, off_hi - off_lo, wraps, st.page_hashes[pi], fast, &mut zero_pages, &mut reads)
                        } else {
                            let tiled = &mut tiled_vec[..len];
                            reads.kernel = (reads.kernel.0 + 1, reads.kernel.1 + (off_hi - off_lo) as u64);
                            crate::host::copy_mapped(
                                tiled[off_lo..off_hi].as_mut_ptr(),
                                (memory + off_lo) as *const u8,
                                off_hi - off_lo,
                                false,
                            );
                            page_hash_again(&tiled[off_lo..off_hi], st.page_hashes[pi], fast, &mut zero_pages)
                        };
                        step(Step::PageHash, t, read);
                        if st.page_hashes[pi] == new_hash {
                            continue;
                        }
                        changed_pages.push((pi, off_lo, off_hi, new_hash));
                    }
                    super::streaming::add(super::streaming::C::ZeroPages, zero_pages);
                }
                let mut merged: Vec<(usize, usize)> = Vec::with_capacity(changed_pages.len());
                for &(_, a, b, _) in &changed_pages {
                    match merged.last_mut() {
                        Some((_, end)) if *end >= a => *end = (*end).max(b),
                        _ => merged.push((a, b)),
                    }
                }
                merged
            } else {
                Vec::new()
            };
            // Memory mapped there again is uploaded whatever it holds.
            for &(pi, olo, ohi) in &unmapped_pages {
                PAGES_KEPT.fetch_add(1, Ordering::Relaxed);
                st.page_hashes[pi] = 1;
                for sub in 0..sub_count {
                    let (a, b) = span(sub);
                    if st.hashes[sub] > 1 && olo < b && a < ohi {
                        st.hashes[sub] = 2;
                    }
                }
            }
            let overlaps = |runs: &[(usize, usize)], a: usize, b: usize| {
                runs.iter().any(|&(f, e)| f < b && a < e)
            };
            // mac (`VICTORY_METAL_DETILE_FAST=1`, from macbox-gdk 5fc4f60): no page's
            // bytes changed since the last look, and every subresource the texture
            // uploads was hashed at an earlier one: the walk below would plan
            // nothing, and is left out. (A subresource of a level left out,
            // `VICTORY_METAL_TEX_MIP_DROP`, is never planned: it does not count.)
            let nothing_to_plan = fast
                && tried
                && changed_pages.is_empty()
                && (0..sub_count).all(|sub| sub as u32 % mips < min_mip.max(self.drop) || st.hashes[sub] != 0);
            if nothing_to_plan {
                super::streaming::add(super::streaming::C::CleanLooks, 1);
            }
            if let Some(w) = &whys {
                crate::dirty_why::look(w, memory, memory + len, changed_pages.is_empty());
            }
            let walked = if nothing_to_plan { 0 } else { sub_count };
            for sub in 0..walked {
                let (slice, mip) = (sub as u32 / mips, sub as u32 % mips);
                if mip < min_mip {
                    continue;
                }
                let (a, b) = span(sub);
                let unmapped_all = all_pages_unmapped(&st.unmapped, memory + a, memory + b);
                if !tried || st.hashes[sub] == 0 {
                    if unmapped_all {
                        st.hashes[sub] = 1;
                        let p0 = (memory + a) / page;
                        let p1 = (memory + b).div_ceil(page);
                        for p in p0..p1 {
                            if p >= first_page && p - first_page < num_pages {
                                let (olo, ohi) = page_range(p - first_page);
                                if olo >= a && ohi <= b {
                                    st.page_hashes[p - first_page] = 1;
                                }
                            }
                        }
                        continue;
                    }
                    first_upload_subs.push(sub);
                    plan.push((sub, None));
                    continue;
                }
                if real_changed.is_empty() || !overlaps(&real_changed, a, b) {
                    continue;
                }
                if st.hashes[sub] == 1 && unmapped_all {
                    continue;
                }
                let depth = layout.subresource_depth(mip);
                let info = &layout.mips[mip as usize];
                if depth == 1
                    && let Some(bands) = layout.touched_row_bands(mip, slice, &real_changed, 16)
                {
                    if bands.is_empty() {
                        continue;
                    }
                    let band_rows_total: usize = bands.iter().map(|(r, _)| r.len()).sum();
                    if band_rows_total < info.height as usize {
                        for (rows, tiled_range) in bands {
                            plan.push((sub, Some((rows, tiled_range))));
                        }
                        continue;
                    }
                }
                plan.push((sub, None));
            }
        } else {
            // (The memory the sum was taken of.)
            if sum == 1 && !crate::texture::committed(self.watched.0 as *const u8, self.watched.1) {
                self.sum.store(1, Ordering::Relaxed);
                self.tried.store(true, Ordering::Relaxed);
                self.uploading.store(false, Ordering::Release);
                TILED.with(|buf| {
                    let mut slot = buf.borrow_mut();
                    if tiled_vec.capacity() > slot.capacity() {
                        *slot = tiled_vec;
                    }
                });
                return;
            }
            for sub in 0..sub_count {
                plan.push((sub, None));
            }
        }
        if self.drop > 0 {
            plan.retain(|&(sub, _)| sub as u32 % mips >= self.drop);
            first_upload_subs.retain(|&sub| sub as u32 % mips >= self.drop);
        }
        if plan.is_empty() {
            if is_tracked && tried {
                for &(pi, _, _, h) in &changed_pages {
                    st.page_hashes[pi] = h;
                }
            }
            self.tried.store(true, Ordering::Relaxed);
            self.sum.store(sum, Ordering::Relaxed);
            self.uploading.store(false, Ordering::Release);
            TILED.with(|buf| {
                let mut slot = buf.borrow_mut();
                if tiled_vec.capacity() > slot.capacity() {
                    *slot = tiled_vec;
                }
            });
            return;
        }
        ensure_tiled(&mut tiled_vec);
        let incomplete = {
            let tiled = &mut tiled_vec[..len];
            // Read only the tiled bytes actually needed by the plan.
            let mut read_spans: Vec<(usize, usize)> = Vec::new();
            for &(sub, ref band) in &plan {
                let (a, b) = match band {
                    Some((_, tr)) => (tr.start.min(len), tr.end.min(len)),
                    None => span(sub),
                };
                if a < b && !read_spans.contains(&(a, b)) {
                    let t = clock();
                    read_span(tiled, memory, a, b, &st.unmapped, direct, &mut reads);
                    step(Step::Copy, t, b - a);
                    read_spans.push((a, b));
                }
            }
            let element = layout.desc.element_bytes;
            let block_h = if format::compressed(self.format) { 4u32 } else { 1u32 };
            let level = |n: u32, mip: u32| (n >> mip).max(1);
            let mut uploaded_any = false;
            let mut failed_subs: Vec<usize> = Vec::new();
            // mac (`VICTORY_METAL_HASH_ONE_PASS=1`): a first upload's page hashes
            // (subresource, page, hash), taken while the subresource is hashed.
            let one_pass = super::streaming::on(super::streaming::Switch::HashOnePass);
            let mut first_page_hashes: Vec<(usize, usize, u64)> = Vec::new();
            let mut sub_pages: Vec<(usize, usize, usize)> = Vec::new();
            let mut sub_hashes: Vec<(usize, u64)> = Vec::new();
            // mac (`VICTORY_METAL_UPLOAD_REPEATS=1`, log only): the first
            // uploads' levels, by mip, and whether each was uploaded before.
            let repeats = is_tracked && super::upload_repeats::on();
            let mut repeats_seen: Vec<(u32, bool)> = Vec::new();
            let verify = !is_tracked && (self.picture || self.small || verify_untracked(self));
            for (sub, band) in plan {
                let (slice, mip) = (sub as u32 / mips, sub as u32 % mips);
                let info = &layout.mips[mip as usize];
                let row = u64::from(info.width) * u64::from(element);
                let rows_total = u64::from(info.height);
                let depth = layout.subresource_depth(mip);
                let image = row * rows_total;
                let sub_bytes = (image * u64::from(depth)) as usize;
                let mip_w = level(self.width, mip);
                let mip_h = level(self.height, mip);
                if let Some((rows, _)) = band {
                    let y_px = rows.start.saturating_mul(block_h);
                    let h_px = rows.end.saturating_mul(block_h).min(mip_h).saturating_sub(y_px);
                    let band_rows = rows.len();
                    let band_bytes = band_rows * row as usize;
                    if h_px > 0 && band_bytes > 0 {
                        let Some((handle, offset, ptr, saved)) = batch.alloc(band_bytes) else {
                            #[cfg(test)]
                            TEST_DETILE_FAILS.fetch_add(1, Ordering::Relaxed);
                            failed_subs.push(sub);
                            continue;
                        };
                        // SAFETY: `batch.alloc(band_bytes)` returned a unique slice of at least `band_bytes`.
                        let band_lin = unsafe { std::slice::from_raw_parts_mut(ptr, band_bytes) };
                        let t = clock();
                        let res = layout.detile_rows_band(tiled, mip, slice, band_lin, row as usize, rows.clone());
                        step(Step::Detile, t, band_bytes);
                        if let Err(e) = res {
                            batch.rewind(saved);
                            tracing::debug!(?e, mip, slice, "metal: texture rows not detiled");
                            #[cfg(test)]
                            TEST_DETILE_FAILS.fetch_add(1, Ordering::Relaxed);
                            failed_subs.push(sub);
                            continue;
                        }
                        cmds.push(UploadCmd {
                            buf: handle,
                            offset,
                            row,
                            image: band_bytes as u64,
                            tex: self.handle,
                            mip: mip - self.drop,
                            slice,
                            origin: [0, y_px, 0],
                            size: [mip_w, h_px, 1],
                        });
                        // Sentinel 2: uploaded via partial rows, so `st.hashes[sub] == 0`
                        // ("never uploaded") does not re-upload clean subresources, while
                        // a later full-subresource touch still re-uploads rather than hash-skipping.
                        st.hashes[sub] = 2;
                        uploaded_any = true;
                        continue;
                    }
                }
                let (a, b) = span(sub);
                // The subresources uploaded for the first time, ascending as planned.
                let first_sub = is_tracked && first_upload_subs.binary_search(&sub).is_ok();
                if first_sub {
                    super::streaming::add(super::streaming::C::FirstSubs, 1);
                    super::streaming::add(super::streaming::C::FirstBytes, (b - a) as u64);
                }
                let t = clock();
                let hash = if first_sub && one_pass {
                    // Its pages wholly inside it, as the pass after the uploads takes them.
                    sub_pages.clear();
                    sub_hashes.clear();
                    for p in (memory + a) / page..(memory + b).div_ceil(page) {
                        if p >= first_page && p - first_page < num_pages {
                            let pi = p - first_page;
                            let (olo, ohi) = page_range(pi);
                            if olo >= a && ohi <= b {
                                if st.unmapped.contains(&p) {
                                    sub_hashes.push((pi, 1));
                                } else {
                                    sub_pages.push((pi, olo - a, ohi - a));
                                }
                            }
                        }
                    }
                    super::streaming::add(super::streaming::C::PagesOnePass, sub_pages.len() as u64);
                    hash_sub_and_pages(&tiled[a..b], &sub_pages, &mut sub_hashes)
                } else if verify {
                    verified_hash(&tiled[a..b])
                } else {
                    hash_bytes(&tiled[a..b])
                };
                step(Step::SubHash, t, b - a);
                if tried && st.hashes[sub] != 2 && st.hashes[sub] == hash {
                    continue;
                }
                if !tried && hash == 1 {
                    // Fresh Metal private textures already contain zeros.
                    st.hashes[sub] = 1;
                    if first_sub && one_pass {
                        for &(pi, h) in &sub_hashes {
                            st.page_hashes[pi] = h;
                        }
                    }
                    continue;
                }
                if first_sub && one_pass {
                    first_page_hashes.extend(sub_hashes.iter().map(|&(pi, h)| (sub, pi, h)));
                }
                let Some((handle, offset, ptr, saved)) = batch.alloc(sub_bytes) else {
                    #[cfg(test)]
                    if batch.refuse_after.is_none() {
                        TEST_DETILE_FAILS.fetch_add(1, Ordering::Relaxed);
                    }
                    failed_subs.push(sub);
                    break;
                };
                // SAFETY: `batch.alloc(sub_bytes)` returned a unique slice of at least `sub_bytes`.
                let linear = unsafe { std::slice::from_raw_parts_mut(ptr, sub_bytes) };
                let t = clock();
                let detile_res = if depth == 1 && sub_bytes >= PARALLEL_BYTES && info.height >= 128 && row > 0 {
                    // Split large 2D frames (e.g. 1920x1088 video textures) across rayon workers.
                    // mac (`VICTORY_METAL_DETILE_MACRO=1`): each band begins on a micro tile
                    // (16 rows at most), so that it is detiled block by block (64 KiB blocks
                    // only: smaller ones are walked, and split, as without the switch).
                    let band_rows = if layout.alignment >= victory_formats::texture::MACROTILE_BLOCK_LEAST
                        && super::streaming::on(super::streaming::Switch::DetileMacro)
                    {
                        info.height.div_ceil(4).next_multiple_of(16)
                    } else {
                        (info.height.div_ceil(4) + 1) & !1
                    };
                    let chunk_bytes = band_rows as usize * row as usize;
                    linear
                        .par_chunks_mut(chunk_bytes)
                        .enumerate()
                        .try_for_each(|(bi, dst)| {
                            let r0 = bi as u32 * band_rows;
                            let r1 = (r0 + band_rows).min(info.height);
                            layout.detile_rows_band(tiled, mip, slice, dst, row as usize, r0..r1)
                        })
                } else {
                    layout.detile(tiled, mip, slice, linear, row as usize, image as usize)
                };
                step(Step::Detile, t, sub_bytes);
                if let Err(e) = detile_res {
                    batch.rewind(saved);
                    tracing::debug!(?e, mip, slice, "metal: texture not detiled");
                    #[cfg(test)]
                    TEST_DETILE_FAILS.fetch_add(1, Ordering::Relaxed);
                    failed_subs.push(sub);
                    continue;
                }
                cmds.push(UploadCmd {
                    buf: handle,
                    offset,
                    row,
                    image,
                    tex: self.handle,
                    mip: mip - self.drop,
                    slice,
                    origin: [0; 3],
                    size: [mip_w, mip_h, depth],
                });
                st.hashes[sub] = hash;
                uploaded_any = true;
                if repeats && first_sub {
                    let seen = super::upload_repeats::level(self.format, [mip_w, mip_h, depth], hash, self.memory, sub_bytes as u64);
                    repeats_seen.push((mip, seen));
                }
            }
            if repeats {
                super::upload_repeats::texture(&repeats_seen);
            }
            if is_tracked && one_pass {
                // mac: the page hashes taken with their subresources' (above), but
                // for the subresources that were not detiled or staged.
                for (sub, pi, h) in first_page_hashes {
                    if !failed_subs.contains(&sub) {
                        st.page_hashes[pi] = h;
                    }
                }
            } else if is_tracked {
                // Record page hashes for newly uploaded full subresources (only pages
                // wholly contained inside that subresource's span).
                let (mut again, mut again_bytes) = (0u64, 0u64);
                let t = clock();
                for sub in first_upload_subs {
                    if failed_subs.contains(&sub) {
                        continue;
                    }
                    let (a, b) = span(sub);
                    let p0 = (memory + a) / page;
                    let p1 = (memory + b).div_ceil(page);
                    for p in p0..p1 {
                        if p >= first_page && p - first_page < num_pages {
                            let pi = p - first_page;
                            let (olo, ohi) = page_range(pi);
                            if olo >= a && ohi <= b {
                                st.page_hashes[pi] = if st.unmapped.contains(&p) {
                                    1
                                } else {
                                    again += 1;
                                    again_bytes += (ohi - olo) as u64;
                                    hash_bytes(&tiled[olo..ohi])
                                };
                            }
                        }
                    }
                }
                step(Step::SubHash, t, again_bytes as usize);
                super::streaming::add(super::streaming::C::PagesAgain, again);
                super::streaming::add(super::streaming::C::PagesAgainBytes, again_bytes);
            }
            if is_tracked {
                // Commit changed page hashes unless an overlapping subresource failed.
                for &(pi, olo, ohi, h) in &changed_pages {
                    let failed = failed_subs.iter().any(|&sub| {
                        let (a, b) = span(sub);
                        olo < b && a < ohi
                    });
                    st.page_hashes[pi] = if failed { 0 } else { h };
                }
            }
            #[cfg(test)]
            if uploaded_any {
                TEST_UPLOADS.fetch_add(1, Ordering::Relaxed);
            }
            if uploaded_any && self.small && tried {
                super::small_looks::uploaded();
            }
            !failed_subs.is_empty()
        };
        TILED.with(|buf| {
            let mut slot = buf.borrow_mut();
            if tiled_vec.capacity() > slot.capacity() {
                *slot = tiled_vec;
            }
        });
        if !self.tried.swap(true, Ordering::Relaxed) {
            for (count, n) in FIRST_UPLOADS.iter().zip([1, self.est_bytes, self.full_bytes]) {
                count.fetch_add(n, Ordering::Relaxed);
            }
        }
        if !is_tracked && incomplete {
            // An untracked image may have staged only its first few levels.
            // Never cache a checksum for the whole input in that case. Zero
            // matches neither sampled_sum nor whole_sum. Leave good levels'
            // hashes intact so the next look can skip their uploads.
            let had_sum = self.sum.swap(0, Ordering::Relaxed) != 0;
            // Give one early retry at the next ordinary sweep if still used.
            // On repeated failure the regular rotation still checks it,
            // without making a permanent error a job every frame.
            if !tried || had_sum {
                self.needs_mip_upload.store(true, Ordering::Release);
            }
        } else {
            self.sum.store(sum, Ordering::Relaxed);
        }
        self.uploading.store(false, Ordering::Release);
    }
}

/// First uploads of textures from title memory: how many, their bytes as made
/// and with the levels `VICTORY_METAL_TEX_MIP_DROP` left out.
static FIRST_UPLOADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`FIRST_UPLOADS`] since the last call.
pub(crate) fn take_first_uploads() -> [u64; 3] {
    FIRST_UPLOADS.each_ref().map(|n| n.swap(0, Ordering::Relaxed))
}

/// The textures uploaded from title memory that stand now (no targets; mip
/// handles' are in no table): how many, their bytes as made, and as they
/// would be with every level.
pub(crate) fn from_memory() -> [u64; 3] {
    let mut all = [0; 3];
    for shard in &TEXTURES {
        let map = shard.read().unwrap_or_else(|e| e.into_inner());
        for t in map.iter().flat_map(|m| m.values()).filter(|t| !t.target) {
            for (sum, n) in all.iter_mut().zip([1, t.est_bytes, t.full_bytes]) {
                *sum += n;
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `VICTORY_MIPS_ON_CARD` asked for and not applied: a large texture made
    /// from then on leaves out two levels or more, whatever
    /// `VICTORY_METAL_TEX_MIP_DROP` says; before, as many as it says. In a
    /// process of its own (the refusal is for the whole process).
    #[cfg(windows)]
    #[test]
    fn a_refused_mip_switch_cuts_the_textures_made_after() {
        const CHILD: &str = "VICTORY_TEST_REFUSED_MIPS";
        let name = "metal::texture::tests::a_refused_mip_switch_cuts_the_textures_made_after";
        if std::env::var_os(CHILD).is_none() {
            for asked in ["0", "1", "2", "3"] {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", name, "--nocapture"])
                    .env(CHILD, asked)
                    .env("VICTORY_METAL_TEX_MIP_DROP", asked)
                    .env("VICTORY_METAL_TEX_MIP_KEEP_SCREEN", "0")
                    .output()
                    .expect("this test run again");
                let text = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success() && text.contains("1 passed"), "asked for {asked}: {text}{}", String::from_utf8_lossy(&out.stderr));
            }
            return;
        }
        let asked: u32 = std::env::var(CHILD).unwrap().parse().unwrap();
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(2048, 2048, 98, 1)).expect("desc");
        desc.mip_levels = 10;
        let cut = || mip_drop(0x7000_0000, &desc, kind::TWO, 1, 0, false, 10, crate::metal::format::mtl::BC7_RGBA_UNORM, 1 << 20);
        assert_eq!(cut(), asked);
        assert_eq!(crate::mips::not_applied(), (asked, asked.max(2)));
        assert_eq!(cut(), asked.max(2));
    }

    /// mac (`VICTORY_METAL_TEX_MIP_KEEP_SCREEN`, `super::mip_keep`): with the
    /// switch, a texture of a screen's size or a plain format keeps every
    /// level and one of the world's is cut as before; without it, all are
    /// cut as before.
    #[test]
    fn the_screen_rule_only_changes_mip_drop_with_its_switch() {
        const BC3_UNORM: u32 = 77;
        let desc = |w: u64, h: u32| {
            let (_, mut d) = crate::resource::texture_memory(crate::resource::test_texture(w, h, BC3_UNORM, 1)).expect("desc");
            d.mip_levels = 11;
            d
        };
        let drop_mips = |w: u64, h: u32, f: u64, keep: bool, mips: u32| {
            TEST_DROP.with(|c| c.set(2));
            super::super::mip_keep::TEST_KEEP.with(|c| c.set(Some(keep)));
            // Rule E off here (its count is the process's): `mip_keep`'s own test.
            super::super::mip_keep::TEST_FIRST_MIB.with(|c| c.set(Some(0)));
            let d = mip_drop(0x7000_0000, &desc(w, h), kind::TWO, 1, 0, false, mips, f, 1 << 20);
            TEST_DROP.with(|c| c.set(0));
            super::super::mip_keep::TEST_KEEP.with(|c| c.set(None));
            super::super::mip_keep::TEST_FIRST_MIB.with(|c| c.set(None));
            d
        };
        let drop = |w: u64, h: u32, f: u64, keep: bool| drop_mips(w, h, f, keep, 11);
        // Without the switch rule E is never asked, at its default 64 MiB
        // too: the loading phase's textures (frame 0 here) are cut as before.
        TEST_DROP.with(|c| c.set(2));
        super::super::mip_keep::TEST_KEEP.with(|c| c.set(Some(false)));
        let before = (0..3).map(|_| mip_drop(0x7000_0000, &desc(1024, 1024), kind::TWO, 1, 0, false, 9, mtl::BC7_RGBA_UNORM, 1 << 20)).collect::<Vec<_>>();
        TEST_DROP.with(|c| c.set(0));
        super::super::mip_keep::TEST_KEEP.with(|c| c.set(None));
        assert_eq!(before, [2, 2, 2], "no switch: the first screen's 1024² with 9 levels cut as before");
        // Rule D: 2048² BC with 12 levels (down to 1x1) is kept whole, with
        // 10 (down to 4x4, as the world's) it is cut; without the switch both are cut.
        assert_eq!(drop_mips(2048, 2048, mtl::BC3_RGBA, true, 12), 0, "a whole chain is kept");
        assert_eq!(drop_mips(2048, 2048, mtl::BC3_RGBA, true, 10), 2, "a chain to 4x4 is cut");
        assert_eq!(drop_mips(2048, 2048, mtl::BC3_RGBA, false, 12), 2, "no switch: cut as before");
        for keep in [false, true] {
            assert_eq!(drop(2048, 2048, mtl::BC3_RGBA, keep), 2, "the world is cut (switch {keep})");
            assert_eq!(drop(2048, 1024, mtl::BC7_RGBA_UNORM, keep), 2, "the world is cut (switch {keep})");
        }
        assert_eq!(drop(1920, 1080, mtl::BC3_RGBA_SRGB, false), 2, "no switch: cut as before");
        assert_eq!(drop(2048, 2048, mtl::RGBA8_UNORM, false), 2, "no switch: cut as before");
        assert_eq!(drop(1920, 1080, mtl::BC3_RGBA_SRGB, true), 0, "a screen's size is kept");
        assert_eq!(drop(2048, 2048, mtl::RGBA8_UNORM, true), 0, "a plain format is kept");
        // Small textures and short chains are left alone either way.
        assert_eq!(drop(512, 512, mtl::RGBA8_UNORM, false), 0);
    }

    #[test]
    fn verify_shape_requires_an_exact_nonzero_tuple() {
        assert_eq!(parse_verify_shape("256x32@10"), Some((256, 32, 10)));
        for bad in ["", "0", "256x32", "0x32@10", "256x0@10", "256x32@0", "256x32@10,64x64@10"] {
            assert_eq!(parse_verify_shape(bad), None);
        }
    }

    #[test]
    fn verification_only_covers_the_whole_selected_subresource() {
        use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let mut tex = bare_texture();
        let t = Arc::get_mut(&mut tex).unwrap();
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 256,
            height: 32,
            depth: 1,
            mips: 1,
            element_bytes: 1,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        }).unwrap();
        t.width = 256;
        t.height = 32;
        t.format = 10;
        t.watched = (t.memory, layout.size as usize);
        t.spans = subresource_spans(&layout, 1, 1);
        t.layout = Some(layout);
        let shape = parse_verify_shape("256x32@10");
        assert!(verify_shape_matches(t, shape));
        assert!(!verify_shape_matches(t, None));
        assert!(!verify_shape_matches(t, Some((256, 32, 70))));
        t.mips = 2;
        assert!(!verify_shape_matches(t, shape));
        t.mips = 1;
        t.samples = 4;
        assert!(!verify_shape_matches(t, shape));
        t.samples = 1;
        t.depth_or_layers = 2;
        assert!(!verify_shape_matches(t, shape));
        t.depth_or_layers = 1;
        t.watched.1 -= 1;
        assert!(!verify_shape_matches(t, shape));
        t.watched.1 += 1;
        t.spans[0].0 = 256;
        assert!(!verify_shape_matches(t, shape));
    }

    fn atlas_candidate_for_test() -> Arc<MetalTexture> {
        use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let mut t = bare_texture();
        let tex = Arc::get_mut(&mut t).unwrap();
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 256,
            height: 32,
            depth: 1,
            mips: 1,
            element_bytes: 1,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        }).unwrap();
        tex.width = 256;
        tex.height = 32;
        tex.format = 10;
        tex.watched = (tex.memory, layout.size as usize);
        tex.spans = subresource_spans(&layout, 1, 1);
        tex.layout = Some(layout);
        t
    }

    #[test]
    fn equally_shaped_blank_views_take_turns_and_skip_gpu_writes() {
        let todo = [atlas_candidate_for_test(), atlas_candidate_for_test()];
        let shape = (256, 32, 10);
        for frame in 0..4 {
            for t in &todo {
                t.tried.store(true, Ordering::Relaxed);
                t.checked.store(frame, Ordering::Relaxed);
                t.live_slots.store(1, Ordering::Relaxed);
                t.state.lock().unwrap().hashes = vec![1];
            }
            let got = choose_blank(frame, &todo, shape).unwrap();
            assert!(Arc::ptr_eq(got, &todo[frame as usize % 2]));
        }
        todo[1].gpu_written.store(true, Ordering::Release);
        assert!(Arc::ptr_eq(choose_blank(3, &todo, shape).unwrap(), &todo[0]));
        assert!(choose_blank(4, &todo, shape).is_none());
    }

    #[test]
    fn failed_late_staging_respects_the_available_chunk_capacity() {
        // Use small tokens instead of live Metal allocations.
        let free = Mutex::new(Vec::new());
        assert!(take_spare(24, &free).is_none());
        free.lock().unwrap().extend([1, 2]);
        for bad in [0, CHUNK_BYTES + 1, usize::MAX] {
            assert!(take_spare(bad, &free).is_none());
        }
        assert_eq!(take_spare(CHUNK_BYTES, &free), Some(2));
        assert_eq!(take_spare(24, &free), Some(1));
        assert!(take_spare(24, &free).is_none());
    }

    #[test]
    fn shared_and_numeric_rotation_advance_when_the_list_grows() {
        // The shared 64 checks and an independent numeric quota should
        // cover the original entries even as new pictures join the end.
        let original = 14_784usize;
        for quota in [CHECKS_PER_FRAME, 32] {
            let cursor = AtomicU64::new(0);
            for i in 0..original {
                let (start, priority) = reserve_window(&cursor, original, quota);
                assert_eq!(start, (i * quota) % original);
                assert_eq!(priority, i % 4 == 0);
            }
            let mut visits = vec![0; original];
            for i in 0..original.div_ceil(quota) {
                let len = original + i;
                let lifetime = (original + i) * quota;
                assert_eq!(lifetime % len, 0, "the old cursor stays on the same entries");
                let (start, priority) = reserve_window(&cursor, len, quota);
                assert_eq!(priority, (original + i) % 4 == 0);
                for at in crate::metal::small_looks::turn(start, quota, len) {
                    if at < original {
                        visits[at] += 1;
                    }
                }
            }
            assert!(visits.iter().all(|&n| n == 1));
        }
    }

    #[test]
    fn rotation_wraps_and_shrinks_without_shifting_the_priority_cadence() {
        let main = AtomicU64::new(0);
        let small = AtomicU64::new(0);
        assert_eq!(reserve_window(&main, 140, 64), (0, true));
        assert_eq!(reserve_window(&main, 140, 64), (64, false));
        assert_eq!(reserve_window(&small, 71, 32), (0, true));
        assert_eq!(reserve_window(&main, 0, 64), (0, false));
        assert_eq!(reserve_window(&main, 110, 64), (0, false));
        assert_eq!(reserve_window(&small, 71, 32), (32, false));
        assert_eq!(reserve_window(&main, 110, 64), (64, false));
        assert_eq!(reserve_window(&main, 112, 64), (18, true));
        assert_eq!(reserve_window(&main, 1, 64), (0, false));
        assert_eq!(reserve_window(&main, 200, 64), (0, false));
    }

    #[test]
    fn shared_rotation_preserves_the_original_order_and_priority_candidates() {
        use crate::metal::small_looks::TEST_MODE;
        let before = TEST_MODE.replace(Some(SmallMode::Shared));
        let mut rotation = Rotation::new();
        let mut numeric = Rotation::new();
        numeric.mode = SmallMode::Separate(32);
        for i in 0..14_800 {
            let small = i % 50 != 0;
            rotation.push(i, small);
            numeric.push(i, small);
        }
        TEST_MODE.set(before);
        assert!(rotation.ordinary.iter().copied().eq(0..14_800));
        assert_eq!(rotation.shared_small, 14_504);
        assert_eq!(rotation.separate.capacity(), 0);
        assert_eq!(rotation.ordinary.len().div_ceil(CHECKS_PER_FRAME), 232);
        assert!(numeric.ordinary.iter().copied().eq((0..14_800).step_by(50)));
        assert_eq!(numeric.separate.len(), 14_504);
        assert!(numeric.separate.iter().copied().eq((0..14_800).filter(|i| i % 50 != 0)));
    }

    #[test]
    fn shared_rotation_both_walks_take_one_contiguous_window() {
        use crate::metal::small_looks::TEST_MODE;
        let _alone = PENDING_DETACH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<_> = (0..2 * CHECKS_PER_FRAME).map(|i| {
            let mut t = bare_texture();
            Arc::get_mut(&mut t).unwrap().small = i % 5 != 0;
            t.live_slots.store(1, Ordering::Relaxed);
            t.tried.store(true, Ordering::Relaxed);
            ViewedEntry::new(t)
        }).collect();
        let before = TEST_MODE.replace(Some(SmallMode::Shared));
        let mut todo = Vec::new();
        let mut detached = Vec::new();
        scan_all(&mut entries, 1, true, &mut todo, &mut detached);
        assert_eq!(todo.len(), CHECKS_PER_FRAME);
        scan_kept(&entries, &mut todo);
        TEST_MODE.set(before);
        assert!(detached.is_empty());
        assert_eq!(todo.len(), entries.len());
        // Other test threads can advance NEXT_CHECK between the walks.
        for window in todo.chunks_exact(CHECKS_PER_FRAME) {
            let first = entries.iter().position(|e| Arc::ptr_eq(&e.tex, &window[0])).unwrap();
            for (i, t) in window.iter().enumerate() {
                assert!(Arc::ptr_eq(t, &entries[(first + i) % entries.len()].tex));
            }
        }
    }

    #[test]
    fn priority_scan_skips_the_ordinary_window_and_wraps() {
        let t = atlas_candidate_for_test();
        let mut viewed: Vec<_> = (0..70).map(|_| ViewedEntry::new(bare_texture())).collect();
        viewed[65] = ViewedEntry::new(t.clone());
        viewed[68] = ViewedEntry::new(t);
        let indices: Vec<_> = (0..70).collect();
        let pick = |start, cursor| priority_check(&viewed, &indices, start, cursor, (256, 32, 10), indices.len()).map(|p| p.0);
        assert_eq!(pick(0, 0), Some(65));
        assert!(priority_check(&viewed, &indices, 0, 0, (256, 32, 10), 65).is_none());
        assert_eq!(priority_check(&viewed, &indices, 0, 0, (256, 32, 10), 66).unwrap().0, 65);
        assert_eq!(pick(0, 66), Some(68));
        assert_eq!(pick(0, 69), Some(65));
        assert_eq!(pick(10, 0), None);
        assert_eq!(pick(3, 0), Some(68));
        assert!(priority_check(&viewed, &indices, 0, 0, (256, 32, 1), indices.len()).is_none());
    }

    #[test]
    fn priority_rotation_matches_the_original_window_at_both_bounds() {
        let n = 129usize;
        let shape = (256, 32, 10);
        let t = atlas_candidate_for_test();
        let viewed: Vec<_> = (0..n).map(|_| ViewedEntry::new(t.clone())).collect();
        let indices: Vec<_> = (0..n).collect();
        for start in [0, 1, 64, 65, 66, 97, 128, 129, 230, usize::MAX] {
            for cursor in [0, 2, 44, 64, 65, 83, 128, 129, usize::MAX] {
                for limit in [0, 1, 32, 65, 92, n, n + 1] {
                    let span = n.min(limit);
                    let expected = (0..span).map(|k| (cursor % span + k) % span)
                        .find(|&i| (i + n - start % n) % n >= CHECKS_PER_FRAME);
                    let got = priority_check(&viewed, &indices, start, cursor, shape, limit);
                    assert_eq!(got.map(|(i, _)| i), expected, "{start} {cursor} {limit}");
                }
            }
        }
    }

    #[test]
    fn first_scene_checks_have_a_single_bounded_window() {
        let first = AtomicU64::new(u64::MAX);
        assert!(!first_scene_window(&first, 9_900, 1_999));
        assert_eq!(first.load(Ordering::Relaxed), u64::MAX);
        assert!(first_scene_window(&first, 10_000, 2_000));
        assert!(!first_scene_window(&first, 9_999, 3_000));
        for frame in 10_001..10_064 {
            assert!(first_scene_window(&first, frame, 0));
        }
        assert!(!first_scene_window(&first, 10_064, 3_000));
        assert!(!first_scene_window(&first, 14_000, 9_000));
        assert_eq!(first.load(Ordering::Relaxed), 10_000);
    }

    #[test]
    fn submission_probe_accepts_only_a_live_blank_already_checked_this_frame() {
        let t = bare_texture();
        t.live_slots.store(1, Ordering::Relaxed);
        t.checked.store(5, Ordering::Relaxed);
        t.tried.store(true, Ordering::Relaxed);
        assert!(!blank_candidate(&t, 5));
        t.state.lock().unwrap().hashes = vec![1];
        assert!(blank_candidate(&t, 5));
        assert!(!blank_candidate(&t, 6));
        {
            let _lock = t.state.lock().unwrap();
            assert!(!blank_candidate(&t, 5));
        }
        t.state.lock().unwrap().hashes[0] = 7;
        assert!(!blank_candidate(&t, 5));
        t.state.lock().unwrap().hashes[0] = 1;
        t.tracked_state.store(1, Ordering::Relaxed);
        assert!(!blank_candidate(&t, 5));
        t.tracked_state.store(2, Ordering::Relaxed);
        t.live_slots.store(0, Ordering::Relaxed);
        assert!(!blank_candidate(&t, 5));
        t.live_slots.store(1, Ordering::Relaxed);
        t.uploading.store(true, Ordering::Relaxed);
        assert!(!blank_candidate(&t, 5));
        t.uploading.store(false, Ordering::Relaxed);
        t.gpu_written.store(true, Ordering::Relaxed);
        assert!(!blank_candidate(&t, 5));
    }

    #[test]
    fn a_blank_probe_is_retriable_until_queued_and_cannot_overtake() {
        let frame = u64::MAX - 10;
        let bytes = vec![1u8; 32];
        let mut t = bare_texture();
        Arc::get_mut(&mut t).unwrap().watched = (bytes.as_ptr() as usize, bytes.len());
        t.live_slots.store(1, Ordering::Relaxed);
        t.checked.store(frame, Ordering::Relaxed);
        t.tried.store(true, Ordering::Relaxed);
        t.state.lock().unwrap().hashes = vec![1];
        let first = hold_first_scene();
        arm_blank(frame, &t);
        assert!(written_blank(frame - 1, &first).is_none());
        assert!(written_blank(frame, &first).is_some());
        // No staging data was enqueued by the first attempt.
        drop(first);
        assert!(blank_pending(frame));
        let ordered = hold_first_scene();
        assert!(written_blank(frame, &ordered).is_some());
        assert!(blank_pending(frame));
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let other = scope.spawn(move || {
                assert!(blank_pending(frame));
                tx.send(()).unwrap();
                let _guard = hold_first_scene();
                assert!(!blank_pending(frame));
            });
            rx.recv().unwrap();
            blank_queued(frame - 1);
            assert!(blank_pending(frame));
            blank_queued(frame);
            drop(ordered);
            other.join().unwrap();
        });
        let ordered = hold_first_scene();
        arm_blank(frame, &t);
        assert!(!blank_pending(frame));
        let next = frame + 1;
        t.checked.store(next, Ordering::Relaxed);
        for _ in 0..12 {
            arm_blank(next, &t);
            assert!(written_blank(next, &ordered).is_some());
        }
        assert!(!blank_pending(next));
        arm_blank(next, &t);
        assert!(written_blank(next, &ordered).is_none());
        arm_blank(next + 1, &t);
        drop(t);
        assert!(written_blank(next + 1, &ordered).is_none());
        assert!(!blank_pending(next + 1));
        *BLANK_ATLAS.lock().unwrap() = None;
        drop(bytes);
    }

    #[test]
    fn a_failed_first_upload_invalidates_only_the_matching_cpu_copy() {
        let t = bare_texture();
        t.live_slots.store(1, Ordering::Relaxed);
        t.checked.store(42, Ordering::Relaxed);
        t.state.lock().unwrap().hashes = vec![124];
        let retry = FirstWrite { texture: Arc::downgrade(&t), hash: 123 };
        assert!(retry.invalidate().is_none());
        t.state.lock().unwrap().hashes = vec![123];
        t.gpu_written.store(true, Ordering::Release);
        assert!(retry.invalidate().is_none());
        t.gpu_written.store(false, Ordering::Release);
        assert_eq!(t.checked.load(Ordering::Relaxed), 42);
        assert!(retry.invalidate().is_some());
        assert_eq!(t.checked.load(Ordering::Relaxed), u64::MAX);
        assert!(t.needs_mip_upload.load(Ordering::Acquire));
        assert_eq!(t.state.lock().unwrap().hashes, vec![0]);
        assert!(retry.invalidate().is_none());
    }

    #[test]
    fn a_failed_or_outside_prefix_read_cannot_trigger_the_blank_upload() {
        let mut a = vec![0u8; 65537];
        let at = a.as_ptr() as usize;
        assert!(!prefix_written(at, a.len()));
        a[65536] = 1;
        assert!(!prefix_written(at, a.len()));
        a[65535] = 1;
        assert!(prefix_written(at, a.len()));
        assert!(!prefix_written(0, a.len()));
        assert!(!prefix_written(at, 0));
    }

    #[test]
    fn whole_check_distinguishes_an_unreadable_image_from_a_clear() {
        let blank = [0; 256];
        let t = bare_texture();
        let failed = whole_sum(0, blank.len());
        assert_eq!(failed, 1);
        // An uncommitted read remembered its failure but left old GPU colors.
        t.sum.store(failed, Ordering::Relaxed);
        let look = Look { memory: blank.as_ptr() as usize, len: blank.len(), tried: true, mip_needed: false, whole: true };
        let (_, _, _, _, clear) = t.take_dirty_looked(&look).expect("a readable blank must clear the old colors");
        assert_ne!(clear, 0);
        assert_ne!(clear, failed);
        assert_eq!(verified_hash(&blank), 1, "subresource sentinel is unchanged");
        t.sum.store(clear, Ordering::Relaxed);
        t.uploading.store(false, Ordering::Release);
        assert!(t.take_dirty_looked(&look).is_none(), "clear only once");
        assert_eq!(whole_sum(0, blank.len()), failed);
    }

    #[test]
    fn whole_check_clears_old_strip_colors_after_recommit() {
        use windows_sys::Win32::System::Memory::MEM_DECOMMIT;
        let Some(m) = super::super::metal() else {
            println!("SKIPPED whole_check_clears_old_strip_colors_after_recommit: no Metal bridge");
            return;
        };
        let (_, desc) = crate::resource::texture_memory(crate::resource::test_texture(13, 1, 28, 1)).unwrap();
        const LEN: usize = 1 << 16;
        // SAFETY: fresh, independent allocations for this test only.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let (mem, out) = (alloc(), alloc());
        assert!(!mem.is_null() && !out.is_null());
        // SAFETY: this test owns the allocation. No live GPU view of its CPU data.
        unsafe { mem.cast::<u8>().write_bytes(0x7a, LEN) };
        let mut t = make(mem as usize, &desc, 0, None).expect("a test texture");
        t.small = true;
        let w = m.wrap(out.cast::<u8>(), LEN).expect("download buffer");
        let mut s = Stream::default();
        let first = t.refresh(1, &mut s).expect("first upload");
        assert_eq!(t.tracked_state.load(Ordering::Relaxed), 2);
        s.download(t.handle, 0, 0, [0; 3], [13, 1, 1], w.handle, 0, 256, 256);
        // SAFETY: only the staged copy is used by the GPU. Keep the reservation.
        assert_ne!(unsafe { VirtualFree(mem, LEN, MEM_DECOMMIT) }, 0);
        assert!(t.refresh(2, &mut s).is_none());
        assert_eq!(t.sum.load(Ordering::Relaxed), 1);
        // SAFETY: recommit within the test's retained reservation. New pages are zero.
        assert_eq!(unsafe { VirtualAlloc(mem, LEN, MEM_COMMIT, PAGE_READWRITE) }, mem);
        let clear = t.refresh(3, &mut s);
        assert!(t.refresh(4, &mut s).is_none());
        s.download(t.handle, 0, 0, [0; 3], [13, 1, 1], w.handle, 256, 256, 256);
        let errors = m.errors();
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        assert_eq!(m.errors(), errors);
        // SAFETY: both downloads have completed within the output allocation.
        let read = |row: usize| unsafe { out.cast::<u32>().add(64 * row).read() };
        let colors = [read(0), read(1)];
        drop((w, first, clear, t));
        // SAFETY: the test is finished using both allocations.
        unsafe {
            VirtualFree(mem, 0, MEM_RELEASE);
            VirtualFree(out, 0, MEM_RELEASE);
        }
        assert_eq!(colors, [0x7a7a_7a7a, 0], "old strip survived a successful clear");
    }

    #[test]
    fn full_verification_rejects_an_unchanged_sample_on_sparse_writes() {
        let mut bytes = vec![0u8; 8192];
        let t = bare_texture();
        let at = bytes.as_ptr() as usize;
        let old = sampled_sum(at, bytes.len());
        t.sum.store(old, Ordering::Relaxed);
        t.state.lock().unwrap().hashes = vec![verified_hash(&bytes)];
        // The platform read rejects an unmapped source without reading
        // the remainder of the previous scratch buffer.
        assert_eq!(checked_sum(0, bytes.len(), Some(&t)), (1, true));
        assert_eq!(checked_sum(at, bytes.len(), Some(&t)), (old, true));
        for i in [8, 17, 31, 47, 255, 4095, 8191] {
            bytes[i] = 1;
            assert_eq!(sampled_sum(at, bytes.len()), old);
            assert_eq!(checked_sum(at, bytes.len(), Some(&t)), (old, false));
            bytes[i] = 0;
        }
        let _busy = t.state.lock().unwrap();
        assert_eq!(checked_sum(at, bytes.len(), Some(&t)), (old, false));
    }

    #[test]
    fn full_verification_detects_paired_alpha_writes_in_one_lane() {
        // Keep the atlas nonempty so the all-zero sentinel cannot reveal the change.
        let mut bytes = [0u8; 256];
        bytes[8] = 255;
        let at = bytes.as_ptr() as usize;
        let t = bare_texture();
        let sum = sampled_sum(at, bytes.len());
        t.sum.store(sum, Ordering::Relaxed);
        t.state.lock().unwrap().hashes = vec![verified_hash(&bytes)];
        assert_eq!(checked_sum(at, bytes.len(), Some(&t)), (sum, true));

        // The high bit of the last word in each of two successive blocks.
        bytes[223] = 128;
        bytes[255] = 128;
        assert_eq!(sampled_sum(at, bytes.len()), sum);
        assert_eq!(checked_sum(at, bytes.len(), Some(&t)), (sum, false));
        t.state.lock().unwrap().hashes[0] = verified_hash(&bytes);
        assert_eq!(checked_sum(at, bytes.len(), Some(&t)), (sum, true));
    }

    fn with_hash_mix(on: bool, f: impl FnOnce()) {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_HASH_MIX.set(self.0);
            }
        }
        let _restore = Restore(TEST_HASH_MIX.replace(Some(on)));
        f();
    }

    #[test]
    fn paired_alpha_matches_verified_pages_and_odd_tails() {
        let page = crate::watch::PAGE;
        for n in (64..=128).chain([page - 1, page, page + 1]) {
            let mut bytes = vec![0u8; n];
            bytes[0] = 27;
            let old = verified_hash(&bytes);
            let ordinary = tiled_hash::<false>(&bytes);
            for alpha in [7, 15, 23, 31] {
                bytes[alpha] = 128;
                bytes[alpha + 32] = 128;
                let changed = verified_hash(&bytes);
                assert_ne!(changed, old, "{alpha}, {n} bytes");
                for on in [false, true] {
                    with_hash_mix(on, || {
                        let expected = if on { changed } else { ordinary };
                        assert_eq!(hash_bytes(&bytes), expected);
                        assert_eq!(verified_hash(&bytes), changed);
                        for fast in [false, true] {
                            let mut hits = 0;
                            assert_eq!(page_hash_again(&bytes, old, fast, &mut hits), expected);
                            assert_eq!(hits, 0);
                        }
                        for end in [64, n] {
                            let mut out = Vec::new();
                            assert_eq!(hash_sub_and_pages(&bytes, &[(3, 0, end)], &mut out), expected);
                            assert_eq!(out, [(3, hash_bytes(&bytes[..end]))]);
                        }
                    });
                }
                bytes[alpha] = 0;
                bytes[alpha + 32] = 0;
            }
        }
    }

    #[test]
    fn paired_alpha_uploads_match_for_tracked_sampled_and_verified_strips() {
        use crate::metal::small_looks::TEST_MODE;
        use crate::metal::streaming::{Switch, test_set};
        let Some(m) = super::super::metal() else {
            println!("SKIPPED paired_alpha_uploads_match_for_tracked_sampled_and_verified_strips: no Metal bridge");
            return;
        };
        if !crate::watch::fault_tracking() {
            println!("SKIPPED paired_alpha_uploads_match_for_tracked_sampled_and_verified_strips: needs write watch");
            return;
        }
        let (_, desc) = crate::resource::texture_memory(crate::resource::test_texture(13, 1, 28, 1)).unwrap();
        let layout = crate::resource::texture_layout(&desc).unwrap().planes[0].layout.clone();
        assert_eq!(layout.size, 256);
        // Same odd-width RGBA8 strip in watched memory and ordinary RAM.
        // One changed alpha is visible to the sampled check, one isn't.
        const LEN: usize = 1 << 16;
        let watched = crate::watch::tests::pool(1);
        // SAFETY: two fresh test allocations, released after GPU completion.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize };
        let (plain, out) = (alloc(), alloc());
        assert_ne!(plain, 0);
        assert_ne!(out, 0);
        let w = m.wrap(out as *const u8, LEN).unwrap();
        with_hash_mix(true, || {
            for one_pass in [false, true] {
                let _mode = test_set(Switch::HashOnePass, one_pass);
                let make_strip = |mem, small| {
                    let previous = TEST_MODE.replace(Some(SmallMode::Separate(if small { 8 } else { 0 })));
                    let t = make(mem, &desc, 0, None).unwrap();
                    TEST_MODE.set(previous);
                    assert_eq!(t.small, small);
                    t
                };
                let strips = [make_strip(watched, false), make_strip(plain, false), make_strip(plain, true)];
                let put = |x: usize, value: u32| {
                    assert!(x < 13);
                    for mem in [watched, plain] {
                        // SAFETY: both own at least 256 aligned bytes. A watched store opens its page.
                        unsafe { ((mem + 4 * x) as *mut u32).write_volatile(value) };
                    }
                };
                let rgb = if one_pass { 0x0056_7800 } else { 0x0012_3400 };
                for x in 0..13 {
                    put(x, rgb | x as u32);
                }
                let mut s = Stream::default();
                let mut holds = Vec::new();
                for (i, t) in strips.iter().enumerate() {
                    holds.push(t.refresh(1, &mut s).expect("initial upload"));
                    assert_eq!(t.tracked_state.load(Ordering::Relaxed), if i == 0 { 1 } else { 2 });
                    assert!(t.refresh(2, &mut s).is_none());
                }
                for x in [1, 9] {
                    put(x, 0x8000_0000 | rgb | x as u32);
                }
                for (i, t) in strips.iter().enumerate() {
                    holds.push(t.refresh(3, &mut s).expect("two changed alpha bytes"));
                    assert!(t.refresh(4, &mut s).is_none());
                    s.download(t.handle, 0, 0, [0; 3], [13, 1, 1], w.handle, i as u64 * 256, 256, 256);
                }
                let errors = m.errors();
                let serial = m.submit(&mut s).expect("submit");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
                assert_eq!(m.errors(), errors);
                for i in 0..3 {
                    for x in 0..13 {
                        // SAFETY: submitted readbacks are complete, each row has space for 64 words.
                        let got = unsafe { ((out + i * 256 + 4 * x) as *const u32).read() };
                        let alpha = if matches!(x, 1 | 9) { 0x8000_0000 } else { 0 };
                        assert_eq!(got, alpha | rgb | x as u32, "one pass {one_pass}, path {i}, x {x}");
                    }
                }
                drop((holds, strips));
            }
        });
        m.release(w.handle);
        crate::watch::tests::free(watched);
        // SAFETY: our allocations, no remaining GPU users.
        unsafe {
            VirtualFree(plain as *mut _, 0, MEM_RELEASE);
            VirtualFree(out as *mut _, 0, MEM_RELEASE);
        }
    }

    /// Exercise the real staging and checksum paths. Refuse the second
    /// allocation twice, both on a first upload and on changed memory.
    #[test]
    fn incomplete_untracked_upload_retries_only_missing_levels() {
        let Some(m) = super::super::metal() else {
            println!("SKIPPED incomplete_untracked_upload_retries_only_missing_levels: no Metal bridge");
            return;
        };
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(64, 64, 28, 1)).expect("desc");
        desc.mip_levels = 4;
        let len = crate::resource::texture_layout(&desc).unwrap().planes[0].layout.size as usize;
        let mut input = vec![0; len];
        let t = Arc::new(make(input.as_ptr() as usize, &desc, 0, None).expect("texture"));
        const OUT: usize = 1 << 16;
        // SAFETY: a fresh test allocation, released after GPU completion.
        let out = unsafe { VirtualAlloc(std::ptr::null(), OUT, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize };
        assert_ne!(out, 0);
        let w = m.wrap(out as *const u8, OUT).unwrap();
        let errors = m.errors();
        for (start, colour) in [(1, 0x52u8), (10, 0x7b)] {
            input.fill(colour);
            let mut s = Stream::default();
            let mut holds = Vec::new();
            for (i, refusal) in [Some(1), Some(0), None].into_iter().enumerate() {
                let frame = start + i as u64;
                let dirty = t.take_dirty(frame).expect("the same input is eligible after a staging refusal");
                assert!(!dirty.tracked);
                let mut batch = StagingBatch { refuse_after: refusal, ..Default::default() };
                let mut cmds = Vec::new();
                t.detile_dirty(&dirty, &mut cmds, &mut batch);
                assert!(t.take_dirty(frame).is_none(), "no retry in the same sweep");
                assert_eq!(t.needs_mip_upload.load(Ordering::Acquire), i == 0, "only one priority retry");
                assert_eq!(t.sum.load(Ordering::Relaxed), if refusal.is_some() { 0 } else { dirty.sum });
                let expected: &[u32] = match i { 0 => &[0], 1 => &[], _ => &[1, 2, 3] };
                assert_eq!(cmds.iter().map(|c| c.mip).collect::<Vec<_>>(), expected);
                for c in cmds {
                    s.upload(c.buf, c.offset, c.row, c.image, c.tex, c.mip, c.slice, c.origin, c.size);
                }
                holds.push(batch.finish());
            }
            assert!(t.take_dirty(start + 3).is_none(), "the successful retry cached the input");
            for level in 0..4 {
                s.download(t.handle, level, 0, [0; 3], [1; 3], w.handle, 256 * u64::from(level), 256, 256);
            }
            let serial = m.submit(&mut s).unwrap();
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
            assert_eq!(m.errors(), errors);
            for level in 0..4 {
                // SAFETY: readback completed, each output row is 256 bytes.
                let pixel = unsafe { ((out + 256 * level) as *const [u8; 4]).read() };
                assert_eq!(pixel, [colour; 4], "level {level}");
            }
            drop(holds);
        }
        m.release(w.handle);
        // SAFETY: our allocation with no remaining GPU users.
        unsafe { VirtualFree(out as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn the_sampled_checksum_sees_a_changed_sample_and_is_never_zero() {
        let mut bytes = vec![0u8; 8192];
        let a = sampled_sum(bytes.as_ptr() as usize, bytes.len());
        bytes[256] = 1;
        let b = sampled_sum(bytes.as_ptr() as usize, bytes.len());
        assert_ne!(a, b);
        assert_ne!(a, 0);
        assert_ne!(b, 0);
    }

    /// mac (`VICTORY_METAL_DETILE_FAST=1`, from macbox-gdk f69e6ff): the
    /// memory watched is from the first to the last byte of the levels a
    /// texture has, in every slice, and all of it where nothing is left out
    /// or the spans do not say.
    #[test]
    fn the_watched_span_is_the_levels_a_texture_has_in_every_slice() {
        let base = 0x1000_0000usize;
        let kib = |n: usize| n << 10;
        // One slice, four levels: 1 MiB, 256 KiB, 64 KiB, 64 KiB.
        let one = [(0, kib(1024)), (kib(1024), kib(1280)), (kib(1280), kib(1344)), (kib(1344), kib(1408))];
        let full = kib(1408);
        assert_eq!(watched_span(base, full, &one, 1, 4, 0), (base, full), "nothing left out");
        assert_eq!(watched_span(base, full, &one, 1, 4, 1), (base + kib(1024), kib(384)));
        assert_eq!(watched_span(base, full, &one, 1, 4, 2), (base + kib(1280), kib(128)));
        // Two slices, three levels each, slice after slice: from the first slice's level 1 to the
        // end of the second slice (its level 0 lies between).
        let two = [(0, kib(512)), (kib(512), kib(640)), (kib(640), kib(704)), (kib(704), kib(1216)), (kib(1216), kib(1344)), (kib(1344), kib(1408))];
        assert_eq!(watched_span(base, full, &two, 2, 3, 1), (base + kib(512), kib(896)));
        // No spans, a span past the memory, no level left: all of it; no memory: none.
        assert_eq!(watched_span(base, full, &[], 1, 4, 1), (base, full));
        assert_eq!(watched_span(base, kib(1344), &one, 1, 4, 1), (base, kib(1344)));
        assert_eq!(watched_span(base, full, &one, 1, 4, 4), (base, full));
        assert_eq!(watched_span(base, 0, &one, 1, 4, 1), (base, 0));
    }

    /// mac (`VICTORY_METAL_DETILE_FAST=1`, from macbox-gdk 5fc4f60): a page
    /// looked at again has [`hash_bytes`]' value whether it is compared with
    /// zeros first or not, and only a page that was and is all zeros is
    /// counted as not hashed.
    #[test]
    fn a_page_looked_at_again_has_the_hash_of_its_bytes_with_and_without_the_compare() {
        let page = crate::watch::PAGE;
        for n in (0..=96).chain([4095, 4096, 4097, page - 1, page, page + 1]) {
            let mut data = vec![0u8; n];
            let mut hits = 0;
            assert_eq!(page_hash_again(&data, 1, true, &mut hits), hash_bytes(&data));
            assert_eq!(hits, u64::from(n <= page), "{n} bytes of zeros that were zeros");
            assert_eq!(page_hash_again(&data, 1, false, &mut hits), 1);
            assert_eq!(page_hash_again(&data, 0x1234, true, &mut hits), 1, "zeros that were not");
            assert_eq!(hits, u64::from(n <= page), "counted without the switch, or for a page that was not zeros");
            for i in [0, n / 2, n.saturating_sub(1)] {
                if i < n {
                    data[i] = 128;
                    let expected = hash_bytes(&data);
                    assert_ne!(expected, 1);
                    assert_eq!(page_hash_again(&data, 1, true, &mut hits), expected, "{n} bytes, byte {i} written");
                    assert_eq!(page_hash_again(&data, expected, true, &mut hits), expected);
                    data[i] = 0;
                }
            }
            assert_eq!(hits, u64::from(n <= page));
        }
    }

    /// mac (`VICTORY_METAL_HASH_ONE_PASS=1`, from macbox-gdk 960466e): one
    /// pass gives a subresource's hash and its pages' as a call each gives
    /// them: pages of data and of zeros, a start and an end that are no
    /// pages, a tail that is no block, nothing but zeros, and ranges that do
    /// not fit the blocks.
    #[test]
    fn one_pass_hashes_a_subresource_and_its_pages_as_a_call_each_does() {
        let page = crate::watch::PAGE;
        let noise = |i: usize| ((i.wrapping_mul(2_654_435_761) >> 11) ^ i) as u8 | 1;
        for (head, pages, tail) in [(64, 3, 77), (0, 2, 0), (32, 1, 8), (256, 4, 31), (0, 0, 500), (96, 0, 0)] {
            let mut sub: Vec<u8> = (0..head + pages * page + tail).map(noise).collect();
            // Its second page all zeros.
            if pages >= 2 {
                sub[head + page..head + 2 * page].fill(0);
            }
            let ranges: Vec<(usize, usize, usize)> = (0..pages).map(|k| (10 + k, head + k * page, head + (k + 1) * page)).collect();
            let mut out = vec![(99, 7)];
            assert_eq!(hash_sub_and_pages(&sub, &ranges, &mut out), hash_bytes(&sub), "{head}+{pages} pages+{tail}");
            let apart: Vec<(usize, u64)> =
                std::iter::once((99, 7)).chain(ranges.iter().map(|&(index, lo, hi)| (index, hash_bytes(&sub[lo..hi])))).collect();
            assert_eq!(out, apart, "{head}+{pages} pages+{tail}: added to what was there");
            if pages >= 2 {
                assert_eq!(out[2], (11, 1), "a page of zeros");
            }
            // Every other page only: what lies between is hashed with the rest.
            let some: Vec<(usize, usize, usize)> = ranges.iter().copied().step_by(2).collect();
            let mut out = Vec::new();
            assert_eq!(hash_sub_and_pages(&sub, &some, &mut out), hash_bytes(&sub));
            assert!(out.iter().zip(&some).all(|(&(i, h), &(index, lo, hi))| i == index && h == hash_bytes(&sub[lo..hi])));
        }
        let zeros = vec![0u8; 2 * page + 128];
        let mut out = Vec::new();
        assert_eq!(hash_sub_and_pages(&zeros, &[(0, 64, 64 + page)], &mut out), 1);
        assert_eq!(out, [(0, 1)]);
        // Ranges that are no whole blocks from the start, or out of order: hashed apart.
        let sub: Vec<u8> = (0..3 * page).map(noise).collect();
        for ranges in [vec![(0, 13, 13 + page)], vec![(1, page, 2 * page), (0, 0, page)], vec![(0, 0, page), (1, page - 32, 2 * page)]] {
            let mut out = Vec::new();
            assert_eq!(hash_sub_and_pages(&sub, &ranges, &mut out), hash_bytes(&sub));
            let apart: Vec<(usize, u64)> = ranges.iter().map(|&(index, lo, hi)| (index, hash_bytes(&sub[lo..hi]))).collect();
            assert_eq!(out, apart);
        }
    }

    /// A texture of the tests' own, with no Metal object behind it.
    fn bare_texture() -> Arc<MetalTexture> {
        Arc::new(MetalTexture {
            handle: 0,
            resource_id: 0,
            format: mtl::R32_UINT,
            console_format: 0,
            kind: kind::TWO,
            width: 4,
            height: 4,
            depth_or_layers: 1,
            mips: 1,
            samples: 1,
            target: false,
            gpu_written: AtomicBool::new(false),
            usage: 1,
            memory: 0x1234_0000,
            layout: None,
            spans: Vec::new(),
            watched: (0x1234_0000, 0),
            state: Mutex::new(RefreshState::default()),
            checked: AtomicU64::new(u64::MAX),
            sum: AtomicU64::new(0),
            uploading: AtomicBool::new(false),
            listed: AtomicBool::new(false),
            queued_untried: AtomicBool::new(false),
            live_slots: AtomicUsize::new(0),
            last_used: AtomicU64::new(0),
            est_bytes: 0,
            full_bytes: 0,
            tracked: Mutex::new(None),
            tracked_state: AtomicU8::new(2),
            picture: false,
            turn: crate::metal::cpu_pictures::Turn::new(),
            small: false,
            slot_took: AtomicU64::new(u64::MAX),
            again: AtomicBool::new(false),
            tracked_bit: AtomicU32::new(u32::MAX),
            tried: AtomicBool::new(false),
            min_viewed_mip: AtomicU8::new(u8::MAX),
            needs_mip_upload: AtomicBool::new(false),
            views: RwLock::new(HashMap::new()),
            drop: 0,
            twin: OnceLock::new(),
            written: AtomicU64::new(u64::MAX),
            depth_use: AtomicU64::new(0),
            census: AtomicU8::new(0),
            lazy: None,
            successor: OnceLock::new(),
            card: false,
        })
    }

    /// mac (`VICTORY_METAL_UPLOAD_QUEUE=1`, from macbox-gdk 960466e): a texture
    /// its slots ask a first upload for is queued once until the queue is
    /// taken, and one viewed for the first time waits for the next look
    /// instead of taking the viewed list's lock.
    #[test]
    fn with_the_upload_queue_a_texture_is_queued_once_and_listed_at_the_look() {
        use crate::metal::streaming::{Switch, test_set};
        let _on = test_set(Switch::UploadQueue, true);
        let t = bare_texture();
        let of_mine = |list: &[Arc<MetalTexture>]| list.iter().filter(|x| Arc::ptr_eq(x, &t)).count();
        add_slot(&t);
        add_slot(&t);
        add_slot(&t);
        assert_eq!(t.live_slots.load(Ordering::Relaxed), 3);
        assert!(t.queued_untried.load(Ordering::Acquire) && t.listed.load(Ordering::Acquire));
        // Tests beside this one may take the queue: never more than one of it there.
        assert!(of_mine(&UNTRIED.lock().unwrap_or_else(|e| e.into_inner())) <= 1, "queued once for three slots");
        assert_eq!(of_mine(&NEW_VIEWED.lock().unwrap_or_else(|e| e.into_inner())), 1, "to be listed once");
        let entries_of_mine = |list: &[ViewedEntry]| list.iter().filter(|e| Arc::ptr_eq(&e.tex, &t)).count();
        assert_eq!(entries_of_mine(&VIEWED.read().unwrap_or_else(|e| e.into_inner())), 0, "not listed at the slot");
        // The queue is taken: the next slot queues it again.
        UNTRIED.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| !Arc::ptr_eq(x, &t));
        unqueued(std::slice::from_ref(&t));
        assert!(!t.queued_untried.load(Ordering::Acquire));
        add_slot(&t);
        assert!(t.queued_untried.load(Ordering::Acquire));
        assert_eq!(of_mine(&NEW_VIEWED.lock().unwrap_or_else(|e| e.into_inner())), 1, "listed already: not again");
        // The look lists it (into a list of the test's own).
        let mut viewed = Vec::new();
        list_new_viewed(&mut viewed);
        assert_eq!(entries_of_mine(&viewed), 1);
        assert_eq!(of_mine(&NEW_VIEWED.lock().unwrap_or_else(|e| e.into_inner())), 0);
        UNTRIED.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| !Arc::ptr_eq(x, &t));
    }

    /// mac (`VICTORY_METAL_TAKE_DIRTY_BATCH=1`, from macbox-gdk 25076a8,
    /// 60c3ac4): the textures of a look taken together give the work each
    /// gives taken on its own, look after look: the first look, nothing while
    /// nothing is written, the title's writes (into textures that share a
    /// 64 KiB page with others, and into memory with no write watch), a
    /// texture whose upload still runs (not taken, its pages put back), a
    /// tracker another thread holds (taken after the batch), and every
    /// texture one by one where another switch decides per take.
    #[test]
    fn dirty_pages_taken_together_are_what_each_texture_takes_on_its_own() {
        let name = "dirty_pages_taken_together_are_what_each_texture_takes_on_its_own";
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        use crate::metal::streaming::{C, counted};
        const N: usize = 6;
        const RGBA8_UNORM: u32 = 28;
        let (_, desc) = crate::resource::texture_memory(crate::resource::test_texture(64, 64, RGBA8_UNORM, 1)).expect("desc");
        let size = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.size as usize;
        // A texture every 16 KiB at least: textures of 16 KiB share a 64 KiB page in fours.
        let step = size.next_multiple_of(0x4000);
        let page = crate::watch::PAGE;
        // The group's pool (write-watched, as the title's), its memory with no write watch, and its
        // textures: `N` in the pool, one more in the other memory.
        type Group = (usize, usize, Vec<Arc<MetalTexture>>);
        let group = || -> Group {
            let pool = crate::watch::tests::pool((N * step).div_ceil(page));
            let plain_len = size.next_multiple_of(page);
            // SAFETY: a fresh allocation of ours.
            let plain = unsafe { VirtualAlloc(std::ptr::null(), plain_len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
            assert_ne!(plain, 0);
            for (at, len) in [(pool, N * step), (plain, size)] {
                // SAFETY: inside the allocations above, which nothing guards yet.
                let bytes = unsafe { std::slice::from_raw_parts_mut(at as *mut u8, len) };
                for (i, b) in bytes.iter_mut().enumerate() {
                    *b = ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
                }
            }
            let mut textures: Vec<Arc<MetalTexture>> =
                (0..N).map(|i| Arc::new(make(pool + i * step, &desc, 0, None).expect("a texture in the pool"))).collect();
            textures.push(Arc::new(make(plain, &desc, 0, None).expect("a texture of other memory")));
            (pool, plain, textures)
        };
        // A look's work: which texture, tracked, tried, the runs to copy and of zeros from the
        // start of the texture's allocation, the checksum.
        type Taken = (usize, bool, bool, Vec<(usize, usize)>, Vec<(usize, usize)>, u64);
        let described = |work: &[DirtyWork], g: &Group| -> Vec<Taken> {
            work.iter()
                .map(|dw| {
                    let which = g.2.iter().position(|t| Arc::ptr_eq(t, &dw.tex)).expect("one of the group's textures");
                    let base = if which == N { g.1 } else { g.0 };
                    let from_base = |runs: &[(usize, usize)]| runs.iter().map(|&(a, b)| (a - base, b - base)).collect::<Vec<_>>();
                    (which, dw.tracked, dw.tried, from_base(&dw.copy), from_base(&dw.zero), dw.sum)
                })
                .collect()
        };
        let alone = |g: &Group, frame: u64| -> Vec<DirtyWork> { g.2.iter().filter_map(|t| t.take_dirty(frame)).collect() };
        let together = |g: &Group, frame: u64| -> Vec<DirtyWork> {
            let todo: Vec<&Arc<MetalTexture>> = g.2.iter().collect();
            take_dirty_batch(frame, &todo)
        };
        // The uploads made (not submitted): each texture is tried, and may be taken again.
        let finish = |work: Vec<DirtyWork>| {
            let mut cmds = Vec::new();
            let mut batch = StagingBatch::default();
            for dw in &work {
                dw.tex.detile_dirty(dw, &mut cmds, &mut batch);
            }
            drop(batch.finish());
        };
        let write = |g: &Group, which: usize, at: usize, value: u8| {
            let base = if which == N { g.1 } else { g.0 + which * step };
            // SAFETY: inside the texture's memory; a guarded page faults, and the handler opens it.
            unsafe { ((base + at) as *mut u8).write_volatile(value) };
        };
        let (a, b) = (group(), group());
        // Both ways, and the same work asked of both.
        let both = |frame: u64, what: &str| -> Vec<Taken> {
            let (wa, wb) = (alone(&a, frame), together(&b, frame));
            let (da, db) = (described(&wa, &a), described(&wb, &b));
            assert_eq!(db, da, "{what}: together, and one by one");
            finish(wa);
            finish(wb);
            da
        };

        let before = (counted(C::TakeBatched), counted(C::TakeBatches), counted(C::TakeAloneUntracked));
        let first = both(1, "the first look");
        assert_eq!(first.len(), N + 1, "every texture has its first upload");
        assert!(first[..N].iter().all(|w| w.1 && !w.2 && !w.3.is_empty()), "the pool's textures are tracked: {first:?}");
        assert!(!first[N].1 && first[N].5 != 0, "the other memory has no write watch: its checksum");
        assert!(counted(C::TakeBatched) >= before.0 + N as u64 && counted(C::TakeBatches) > before.1, "taken together");
        assert!(counted(C::TakeAloneUntracked) > before.2, "the untracked one by itself");

        assert!(both(2, "nothing written").is_empty(), "nothing changed");

        for g in [&a, &b] {
            write(g, 1, 8, 0x5a);
            write(g, 4, 100, 0x5b);
            write(g, N, 256, 0x5c);
        }
        let written = both(3, "the title wrote");
        for which in [1, 4, N] {
            assert!(written.iter().any(|w| w.0 == which && w.2), "texture {which} is taken again: {written:?}");
        }

        // An upload of texture 2 still runs: it is not taken, and its pages are put back.
        for g in [&a, &b] {
            g.2[2].uploading.store(true, Ordering::Release);
            write(g, 2, 16, 0x5d);
        }
        let running = both(4, "an upload still runs");
        assert!(running.iter().all(|w| w.0 != 2), "taken while its upload runs: {running:?}");
        for g in [&a, &b] {
            g.2[2].uploading.store(false, Ordering::Release);
        }
        let put_back = both(5, "the pages put back");
        assert!(put_back.iter().any(|w| w.0 == 2 && !w.3.is_empty()), "its pages were not put back: {put_back:?}");

        // Another thread holds texture 3's tracker while the batch is made: taken after it.
        let busy = counted(C::TakeAloneBusy);
        for g in [&a, &b] {
            write(g, 3, 32, 0x5e);
        }
        let wa = alone(&a, 6);
        let wb = std::thread::scope(|s| {
            let (locked, is_locked) = std::sync::mpsc::channel();
            let held = &b.2[3];
            s.spawn(move || {
                let _tracker = held.tracked.lock().unwrap_or_else(|e| e.into_inner());
                let _ = locked.send(());
                std::thread::sleep(std::time::Duration::from_millis(300));
            });
            is_locked.recv().expect("the other thread holds the tracker");
            together(&b, 6)
        });
        let (da, db) = (described(&wa, &a), described(&wb, &b));
        assert_eq!(db, da, "a tracker another thread held");
        assert!(da.iter().any(|w| w.0 == 3), "texture 3 is taken: {da:?}");
        assert!(counted(C::TakeAloneBusy) > busy, "not counted as taken after the batch");
        finish(wa);
        finish(wb);

        // `VICTORY_NMT_PAGES` decides per take: every texture is taken one by one.
        let by_switch = counted(C::TakeAloneSwitch);
        for g in [&a, &b] {
            write(g, 0, 64, 0x5f);
        }
        crate::nmt_pages::tests::set(Some("views"));
        let wa = alone(&a, 7);
        let wb = together(&b, 7);
        crate::nmt_pages::tests::set(None);
        let (da, db) = (described(&wa, &a), described(&wb, &b));
        assert_eq!(db, da, "another switch decides per take");
        assert!(da.iter().any(|w| w.0 == 0), "texture 0 is taken: {da:?}");
        assert!(counted(C::TakeAloneSwitch) > by_switch + N as u64, "every texture of the look, one by one");
        finish(wa);
        finish(wb);

        // A look of one texture has nothing to take together.
        let one = counted(C::TakeAloneOne);
        assert!(take_dirty_batch(8, &[&b.2[0]]).is_empty(), "nothing written since");
        assert!(counted(C::TakeAloneOne) > one);

        for (pool, plain, textures) in [a, b] {
            drop(textures);
            crate::watch::tests::free(pool);
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(plain as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// mac (`VICTORY_METAL_DETILE_FAST=1`, from macbox-gdk 68188b2): a look's
    /// work is weighed by the bytes to read (the pages written of a texture
    /// uploaded before, all of a first upload or of memory with no write
    /// watch), and by the texels without the switch.
    #[test]
    fn a_looks_work_is_weighed_by_the_bytes_to_read_with_detile_fast() {
        let tex = bare_texture();
        let work = |tracked: bool, tried: bool, copy: Vec<(usize, usize)>| DirtyWork { tex: tex.clone(), tracked, tried, copy, zero: Vec::new(), sum: 0 };
        let page = crate::watch::PAGE;
        let again = work(true, true, vec![(0, page), (3 * page, 5 * page)]);
        assert_eq!(detile_weight(&again, false), 16, "4x4 texels");
        assert_eq!(detile_weight(&again, true), 3 * page as u64, "the pages written");
        assert_eq!(detile_weight(&work(true, true, Vec::new()), true), 4096, "never nothing");
        // A first upload and memory with no write watch: the texture's bytes (none known here).
        assert_eq!(detile_weight(&work(true, false, vec![(0, page)]), true), tex.est_bytes.max(4096));
        assert_eq!(detile_weight(&work(false, true, vec![(0, page)]), true), tex.est_bytes.max(4096));
    }

    /// mac (from macbox-gdk 68188b2): a texture is in the map of its memory's
    /// 64 KiB page and no other, is found there again, and is forgotten there
    /// with the textures of other memory left.
    #[test]
    fn a_texture_is_kept_in_the_map_of_its_memory_alone() {
        let name = "a_texture_is_kept_in_the_map_of_its_memory_alone";
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        let (_, desc) = crate::resource::texture_memory(crate::resource::test_texture(64, 64, 28, 0)).expect("desc");
        // SAFETY: a fresh allocation of ours (64 KiB pages next to each other).
        let at = unsafe { VirtualAlloc(std::ptr::null(), 2 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        let (a, b) = (at, at + (1 << 16));
        assert!(!std::ptr::eq(texture_shard(a), texture_shard(b)), "pages next to each other share a map");
        assert!(std::ptr::eq(texture_shard(a), texture_shard(a + 0xfff0)), "one page, two maps");
        assert!(std::ptr::eq(texture_shard(a), texture_shard(a + (TEXTURE_SHARDS << 16))));
        let (ta, tb) = (texture_of(a, &desc).expect("a texture"), texture_of(b, &desc).expect("a texture"));
        assert!(!Arc::ptr_eq(&ta, &tb));
        assert!(Arc::ptr_eq(&texture_of(a, &desc).expect("a texture"), &ta), "made again");
        // The maps that hold `t`.
        let held = |t: &Arc<MetalTexture>| -> Vec<usize> {
            (0..TEXTURE_SHARDS)
                .filter(|&i| {
                    let map = TEXTURES[i].read().unwrap_or_else(|e| e.into_inner());
                    map.as_ref().is_some_and(|m| m.values().any(|x| Arc::ptr_eq(x, t)))
                })
                .collect()
        };
        let index = |memory: usize| (memory >> 16) & (TEXTURE_SHARDS - 1);
        assert_eq!(held(&ta), [index(a)]);
        assert_eq!(held(&tb), [index(b)]);
        forget_at(a as u64);
        assert!(held(&ta).is_empty(), "not forgotten");
        assert_eq!(held(&tb), [index(b)], "the other memory's texture went with it");
        let again = texture_of(a, &desc).expect("a texture");
        assert!(!Arc::ptr_eq(&again, &ta), "the forgotten texture was found");
        assert_eq!(held(&again), [index(a)]);
        // The look for cold textures goes through every map (nothing is cold or over the marks here).
        evict_unused(crate::frame::current());
        assert_eq!((held(&again), held(&tb)), (vec![index(a)], vec![index(b)]));
        forget_at(a as u64);
        forget_at(b as u64);
        assert!(held(&again).is_empty() && held(&tb).is_empty());
        drop((ta, tb, again));
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// mac (`VICTORY_METAL_DETILE_FAST=1`, from macbox-gdk f69e6ff, 5fc4f60):
    /// a texture that leaves out its finest level is write-watched over the
    /// levels it has: the title's write to the level left out is no look,
    /// where without the switch it is one that uploads nothing. A written
    /// page whose bytes did not change plans nothing, a page of zeros among
    /// them found so without a hash, and a changed page is uploaded as
    /// without the switch.
    #[test]
    fn with_detile_fast_only_the_levels_a_texture_has_are_watched_and_a_clean_look_plans_nothing() {
        let name = "with_detile_fast_only_the_levels_a_texture_has_are_watched_and_a_clean_look_plans_nothing";
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        use crate::metal::streaming::{C, Switch, counted, test_set};
        const RGBA8_UNORM: u32 = 28;
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(1024, 1024, RGBA8_UNORM, 1)).expect("desc");
        desc.mip_levels = 6;
        let size = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.size as usize;
        let page = crate::watch::PAGE;
        // A texture in a pool of its own (write-watched, as the title's), one level left out.
        let made = |fast: bool| -> (usize, Arc<MetalTexture>) {
            let pool = crate::watch::tests::pool(size.div_ceil(page));
            // SAFETY: the pool, which nothing guards yet.
            let bytes = unsafe { std::slice::from_raw_parts_mut(pool as *mut u8, size) };
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
            }
            let _switch = test_set(Switch::DetileFast, fast);
            TEST_DROP.with(|c| c.set(1));
            let t = make(pool, &desc, 0, None).expect("a texture in the pool");
            TEST_DROP.with(|c| c.set(0));
            assert_eq!(t.drop, 1, "no level left out");
            (pool, Arc::new(t))
        };
        // The uploads recorded for `work` (not submitted).
        let detiled = |work: DirtyWork| -> usize {
            let mut cmds = Vec::new();
            let mut batch = StagingBatch::default();
            work.tex.detile_dirty(&work, &mut cmds, &mut batch);
            drop(batch.finish());
            cmds.len()
        };
        let write = |at: usize, value: u8| {
            // SAFETY: inside a pool; a guarded page faults, and the handler opens it.
            unsafe { (at as *mut u8).write_volatile(value) }
        };

        let on = test_set(Switch::DetileFast, true);
        let (pool, t) = made(true);
        let (start, len) = t.watched;
        let levels: Vec<(usize, usize)> = (1..t.mips as usize).map(|mip| t.spans[mip]).collect();
        let (lo, hi) = (levels.iter().map(|s| s.0).min().expect("levels"), levels.iter().map(|s| s.1).max().expect("levels"));
        assert_eq!((start, len), (pool + lo, hi - lo), "watched: the levels it has");
        assert!(len < size, "all of it is watched");
        // A page of level 0 that holds nothing of the levels it has, and a page wholly in level 1.
        let (zero_lo, zero_hi) = t.spans[0];
        let left_out = (pool + zero_lo).div_ceil(page) * page;
        assert!(left_out + page <= pool + zero_hi && (left_out + page <= start || left_out >= start + len), "no such page");
        let (one_lo, one_hi) = t.spans[1];
        let kept = (pool + one_lo).div_ceil(page) * page;
        assert!(kept + 2 * page <= pool + one_hi, "level 1 holds no two whole pages");
        // The second of them all zeros from the start.
        // SAFETY: inside the pool, which nothing guards yet.
        unsafe { std::slice::from_raw_parts_mut((kept + page) as *mut u8, page) }.fill(0);

        let first = t.take_dirty(1).expect("the first look");
        assert!(first.tracked && !first.tried);
        assert!(first.copy.iter().all(|&(a, b)| a >= start && b <= start + len), "pages that are not watched were taken: {:?}", first.copy);
        assert!(detiled(first) > 0, "nothing uploaded at the first look");
        assert!(t.take_dirty(2).is_none(), "nothing was written");
        // The title writes the level left out: not seen.
        write(left_out + 8, 0x5a);
        assert!(t.take_dirty(3).is_none(), "a write to the level left out was taken");
        // It writes what is there already, into a page of data and into the page of zeros.
        // SAFETY: inside the pool.
        let there = unsafe { ((kept + 16) as *const u8).read_volatile() };
        write(kept + 16, there);
        write(kept + page + 16, 0);
        let (zeros, clean) = (counted(C::ZeroPages), counted(C::CleanLooks));
        let same = t.take_dirty(4).expect("the pages written are taken");
        assert!(same.tried && !same.copy.is_empty());
        assert_eq!(detiled(same), 0, "the same bytes were uploaded again");
        assert!(counted(C::CleanLooks) > clean, "the look planned its uploads");
        assert!(counted(C::ZeroPages) > zeros, "the page of zeros was hashed");
        // It writes other bytes into both: uploaded.
        write(kept + 16, there ^ 0x80);
        write(kept + page + 16, 0x5b);
        let clean = counted(C::CleanLooks);
        let changed = t.take_dirty(5).expect("the pages written are taken");
        assert!(detiled(changed) > 0, "changed pages were not uploaded");
        assert_eq!(counted(C::CleanLooks), clean, "a look with changed pages counted as clean");
        assert!(t.take_dirty(6).is_none(), "nothing was written since");
        drop(on);

        // Without the switch: all of the memory is watched, and the write to the level left
        // out is a look, which uploads nothing; the same bytes written again upload nothing,
        // and nothing is counted.
        let _off = test_set(Switch::DetileFast, false);
        let (pool_off, u) = made(false);
        assert_eq!(u.watched, (pool_off, size));
        let first = u.take_dirty(1).expect("the first look");
        assert!(detiled(first) > 0);
        write(pool_off + (left_out - pool) + 8, 0x5a);
        let seen = u.take_dirty(2).expect("without the switch a write to the level left out is taken");
        let (zeros, clean) = (counted(C::ZeroPages), counted(C::CleanLooks));
        assert_eq!(detiled(seen), 0, "a level left out was uploaded");
        let kept_off = pool_off + (kept - pool);
        // SAFETY: inside the pool.
        let there = unsafe { ((kept_off + 16) as *const u8).read_volatile() };
        write(kept_off + 16, there);
        let same = u.take_dirty(3).expect("the page written is taken");
        assert_eq!(detiled(same), 0, "the same bytes were uploaded again");
        assert_eq!((counted(C::ZeroPages), counted(C::CleanLooks)), (zeros, clean), "counted without the switch");

        drop((t, u));
        crate::watch::tests::free(pool);
        crate::watch::tests::free(pool_off);
    }

    /// `VICTORY_METAL_PARTIAL_UNMAP=1`: memory that goes from under part of a
    /// texture uploads nothing, and mapped again uploads its level again; a
    /// level nothing viewed at a first look at memory that was not there is
    /// uploaded once it is viewed. Without the switch the first uploads
    /// zeros and the second never comes.
    #[test]
    fn a_texture_keeps_texels_whose_memory_went_and_finds_levels_first_viewed_later() {
        let name = "a_texture_keeps_texels_whose_memory_went_and_finds_levels_first_viewed_later";
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        use crate::metal::streaming::{Switch, test_set};
        const RGBA8_UNORM: u32 = 28;
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(1024, 1024, RGBA8_UNORM, 1)).expect("desc");
        desc.mip_levels = 3;
        let size = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.size as usize;
        let page = crate::watch::PAGE;
        let pool = crate::watch::tests::pool(size.div_ceil(page));
        // SAFETY: the pool, which nothing guards yet.
        let bytes = unsafe { std::slice::from_raw_parts_mut(pool as *mut u8, size) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
        }
        // The levels uploaded for a look at `copy` and `zero` (runs of addresses).
        let look = |t: &MetalTexture, tried: bool, copy: &[(usize, usize)], zero: &[(usize, usize)]| -> Vec<u32> {
            let (mut cmds, mut batch) = (Vec::new(), StagingBatch::default());
            t.detile_dirty_inner(true, tried, copy, zero, 0, &mut cmds, &mut batch, None);
            drop(batch.finish());
            let mut levels: Vec<u32> = cmds.iter().map(|c| c.mip).collect();
            levels.dedup();
            levels
        };
        let all = [(pool, pool + size)];
        for fast in [false, true] {
            let _fast = test_set(Switch::DetileFast, fast);
            for keeps in [false, true] {
                TEST_PARTIAL_UNMAP.with(|c| c.set(Some(keeps)));
                let what = format!("keeps {keeps}, fast {fast}");
                // A page wholly inside level 0 goes, then comes back with what it held.
                let t = make(pool, &desc, 0, None).expect("a texture in the pool");
                assert_eq!(look(&t, false, &all, &[]), [0, 1, 2], "{what}");
                let (lo, hi) = t.spans[0];
                let gone = (pool + lo).div_ceil(page) * page;
                assert!(gone + page <= pool + hi);
                let gone = [(gone, gone + page)];
                assert_eq!(look(&t, true, &[], &gone), if keeps { vec![] } else { vec![0] }, "{what}: a page went");
                assert_eq!(look(&t, true, &[], &gone), Vec::<u32>::new(), "{what}: again");
                assert_eq!(look(&t, true, &gone, &[]), [0], "{what}: it came back");
                assert_eq!(look(&t, true, &gone, &[]), Vec::<u32>::new(), "{what}: as it was");
                // Nothing mapped at the first look, level 1 and coarser viewed; then it all streams in.
                let t = make(pool, &desc, 0, None).expect("a texture in the pool");
                t.min_viewed_mip.store(1, Ordering::Release);
                assert_eq!(look(&t, false, &[], &all), Vec::<u32>::new(), "{what}");
                assert_eq!(look(&t, true, &all, &[]), [1, 2], "{what}: the levels viewed");
                // Level 0 is viewed from now on.
                t.min_viewed_mip.store(0, Ordering::Release);
                assert_eq!(look(&t, true, &[], &[]), if keeps { vec![0] } else { vec![] }, "{what}: the finer level");
                assert_eq!(look(&t, true, &[], &[]), Vec::<u32>::new(), "{what}: once");
                // Written while only coarser levels are viewed, a level uploaded before is uploaded again when viewed.
                if keeps {
                    t.min_viewed_mip.store(1, Ordering::Release);
                    assert_eq!(look(&t, true, &gone, &[]), Vec::<u32>::new(), "{what}");
                    t.min_viewed_mip.store(0, Ordering::Release);
                    assert_eq!(look(&t, true, &[], &[]), [0], "{what}: written unseen");
                }
            }
        }
        TEST_PARTIAL_UNMAP.with(|c| c.set(None));
        crate::watch::tests::free(pool);
    }

    /// mac (`VICTORY_METAL_CPU_PICTURES=1`, `crate::metal::cpu_pictures`): of a
    /// picture in memory with no write watch, a list that reads it uploads the
    /// levels that changed, by whatever byte, before it runs, and the looks,
    /// which sample the bytes, leave it alone. In the first frames every level
    /// is sent again: a look begun before may upload after the list.
    #[test]
    fn a_list_uploads_what_changed_in_a_picture_and_the_looks_leave_it_alone() {
        let name = "a_list_uploads_what_changed_in_a_picture_and_the_looks_leave_it_alone";
        let Some(m) = super::super::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        use crate::metal::cpu_pictures::TEST_ON;
        const R32_FLOAT: u32 = 41;
        // The picture of what hides the rest, as the title draws it: rows 256 bytes apart at least.
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(128, 72, R32_FLOAT, 1)).expect("desc");
        desc.mip_levels = 7;
        let layout = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.clone();
        assert_eq!(layout.size, 0xd900);
        let alloc = |len: usize| {
            // SAFETY: a fresh allocation of ours.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!at.is_null());
            at as usize
        };
        let (mem, out) = (alloc(1 << 16), alloc(1 << 16));
        let put = |mip: u32, x: u32, y: u32, texel: f32| {
            let at = mem + layout.offset(mip, x, y, 0).expect("inside") as usize;
            // SAFETY: inside `mem`.
            unsafe { (at as *mut f32).write(texel) };
        };
        for mip in 0..7u32 {
            for y in 0..(72 >> mip).max(1) {
                for x in 0..128 >> mip {
                    put(mip, x, y, 1.0 + (mip * 10_000 + y * 128 + x) as f32);
                }
            }
        }
        TEST_ON.set(Some(false));
        assert!(!make(mem, &desc, 0, None).expect("a texture").picture, "without the switch");
        TEST_ON.set(Some(true));
        let t = Arc::new(make(mem, &desc, 0, None).expect("a texture"));
        assert!(t.picture);
        let mut s = Stream::default();
        let _first = t.refresh(1, &mut s).expect("its first upload");
        assert_eq!(t.tracked_state.load(Ordering::Relaxed), 2, "no write watch over this memory");
        let looked = || {
            let mut out = Vec::new();
            check_untracked(&[ViewedEntry::new(t.clone())], &[0], &mut out);
            out.len()
        };
        assert_eq!(looked(), 1, "no list reads it yet");
        let now = crate::frame::current();
        let list = |frame: u64| -> Vec<u32> {
            let (mut cmds, mut batch) = (Vec::new(), StagingBatch::default());
            t.take_for_list(frame, &mut cmds, &mut batch);
            drop(batch.finish());
            cmds.iter().map(|c| c.mip).collect()
        };
        let all: Vec<u32> = (0..7).collect();
        assert_eq!([list(now), list(now + 1), list(now + 2)], [all.clone(), all.clone(), all]);
        assert_eq!(looked(), 0, "the lists' now");
        assert_eq!(list(now + 3), [], "as it was");
        // A texel the sample of a look does not see (it reads the first of every 64).
        let sampled = sampled_sum(mem, layout.size as usize);
        put(0, 5, 3, 0.25);
        assert_eq!(sampled_sum(mem, layout.size as usize), sampled);
        assert_eq!(list(now + 3), [0], "again in the same frame");
        put(0, 5, 3, 0.75);
        put(4, 1, 2, 0.5);
        // And as the submission does it: the uploads in front of what reads them.
        let mut s2 = Stream::default();
        let staging = refresh_for_list(std::slice::from_ref(&t), &mut s2);
        assert!(staging.is_some());
        let w = m.wrap(out as *const u8, 1 << 16).expect("wrap");
        s2.download(t.handle, 0, 0, [0; 3], [128, 72, 1], w.handle, 0, 512, 512 * 72);
        s2.download(t.handle, 4, 0, [0; 3], [8, 4, 1], w.handle, 0xc000, 256, 256 * 4);
        let errors = m.errors();
        m.submit(&mut s).expect("submit");
        let serial = m.submit(&mut s2).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "timed out");
        assert_eq!(m.errors(), errors);
        // SAFETY: the GPU is done with it.
        let texel = |at: usize| unsafe { ((out + at) as *const f32).read() };
        assert_eq!([texel(3 * 512 + 5 * 4), texel(3 * 512 + 6 * 4), texel(0xc000 + 2 * 256 + 4)], [0.75, 1.0 + (3 * 128 + 6) as f32, 0.5]);
        // Memory that goes: what is on the card stays.
        drop((w, staging));
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(mem as *mut _, 0, MEM_RELEASE) };
        assert_eq!(list(now + 4), []);
        // SAFETY: as above.
        unsafe { VirtualFree(out as *mut _, 0, MEM_RELEASE) };
        TEST_ON.set(None);
    }

    /// mac (`VICTORY_METAL_SMALL_LOOKS`, `crate::metal::small_looks`): of a strip
    /// of 13 colours in memory with no write watch a look sees any that
    /// changed, not the first two alone, and one that a slot takes again after
    /// a pause is brought up to date before the next submission.
    #[test]
    fn a_small_picture_is_compared_in_full_and_when_it_comes_back_into_use() {
        let name = "a_small_picture_is_compared_in_full_and_when_it_comes_back_into_use";
        let _alone = PENDING_DETACH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(m) = super::super::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        use crate::metal::small_looks::TEST_MODE;
        const RGBA8_SRGB: u32 = 29;
        let (_, desc) = crate::resource::texture_memory(crate::resource::test_texture(13, 1, RGBA8_SRGB, 1)).expect("desc");
        let layout = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.clone();
        assert_eq!(layout.size, 256);
        let alloc = |len: usize| {
            // SAFETY: a fresh allocation of ours.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!at.is_null());
            at as usize
        };
        let (mem, out) = (alloc(1 << 16), alloc(1 << 16));
        // SAFETY: inside `mem`.
        let put = |x: usize, colour: u32| unsafe { ((mem + 4 * x) as *mut u32).write_volatile(colour) };
        (0..13).for_each(|x| put(x, 0xff00_0000 | x as u32));
        let looks = |t: &MetalTexture, frame: u64| {
            let mut s = Stream::default();
            t.refresh(frame, &mut s).is_some()
        };

        TEST_MODE.set(Some(SmallMode::Separate(0)));
        let t = make(mem, &desc, 0, None).expect("a texture");
        assert!(!t.small && looks(&t, 1) && t.tracked_state.load(Ordering::Relaxed) == 2, "no write watch over this memory");
        put(5, 0xff11_2233);
        assert!(!looks(&t, 2), "without the switch the sixth colour is not looked at");
        put(1, 0xff11_2233);
        assert!(looks(&t, 3), "the second is");

        TEST_MODE.set(Some(SmallMode::Separate(8)));
        let t = Arc::new(make(mem, &desc, 0, None).expect("a texture"));
        assert!(t.small && looks(&t, 1));
        assert!(!looks(&t, 2), "nothing changed");
        put(5, 0xff44_5566);
        assert!(looks(&t, 3) && !looks(&t, 4), "once");
        // Viewed: the small ones' turns, not the others'.
        let entry = [ViewedEntry::new(t.clone())];
        t.live_slots.store(1, Ordering::Relaxed);
        let mut todo = Vec::new();
        scan_kept(&entry, &mut todo);
        assert!(todo.len() == 1 && Arc::ptr_eq(&todo[0], &t));
        TEST_MODE.set(Some(SmallMode::Separate(0)));
        scan_kept(&entry, &mut todo);
        assert_eq!(todo.len(), 1, "no turns without the switch");
        TEST_MODE.set(Some(SmallMode::Shared));
        t.live_slots.store(0, Ordering::Relaxed);
        drop(entry);

        // A slot takes it in frame after frame: not compared again for that.
        let now = crate::frame::current();
        t.slot_took.store(now, Ordering::Relaxed);
        add_slot(&t);
        assert!(!t.again.load(Ordering::Relaxed));
        remove_slot(&t);
        // After a pause it is, before the next submission, though this frame's look had it.
        put(12, 0xff77_8899);
        t.checked.store(now, Ordering::Relaxed);
        t.slot_took.store(u64::MAX, Ordering::Relaxed);
        add_slot(&t);
        assert!(t.again.load(Ordering::Relaxed) && has_untried());
        let mut s = Stream::default();
        let staging = refresh_untried(now, &mut s);
        assert!(!staging.is_empty() && !t.again.load(Ordering::Relaxed));
        // And by a whole look, which gives the queue up.
        put(7, 0xffaa_bbcc);
        t.slot_took.store(u64::MAX, Ordering::Relaxed);
        add_slot(&t);
        TEST_MODE.set(Some(SmallMode::Separate(1)));
        let whole = refresh_viewed_as(now, &mut s, false);
        assert!(!whole.is_empty() && !t.again.load(Ordering::Relaxed));
        let w = m.wrap(out as *const u8, 1 << 16).expect("wrap");
        s.download(t.handle, 0, 0, [0; 3], [13, 1, 1], w.handle, 0, 256, 256);
        let errors = m.errors();
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "timed out");
        assert_eq!(m.errors(), errors);
        // SAFETY: the GPU is done with it.
        let colour = |x: usize| unsafe { ((out + 4 * x) as *const u32).read() };
        assert_eq!([5, 6, 7, 12].map(colour), [0xff44_5566, 0xff00_0006, 0xffaa_bbcc, 0xff77_8899]);

        remove_slot(&t);
        remove_slot(&t);
        drop((w, staging, whole));
        TEST_MODE.set(None);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(mem as *mut _, 0, MEM_RELEASE) };
        // SAFETY: as above.
        unsafe { VirtualFree(out as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn bc_compressed_textures_detile_and_upload_all_mips_including_sub_block_tails() {
        let name = "bc_compressed_textures_detile_and_upload_all_mips_including_sub_block_tails";
        let Some(m) = super::super::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        // BC7_UNORM (98), BC1_UNORM (71), BC3_UNORM (77) including non-power-of-two and 1x1/2x2 mips.
        for &(dxgi, width, height, mips) in &[(98u32, 32u64, 32u32, 6u16), (71, 20, 12, 5), (77, 16, 16, 5)] {
            let res = crate::resource::test_texture(width, height, dxgi, 0);
            let (_, mut desc) = crate::resource::texture_memory(res).expect("test texture desc");
            desc.mip_levels = mips;
            let layout = crate::resource::texture_layout(&desc).expect("BC layout").planes[0].layout.clone();
            let len = (layout.size as usize).next_multiple_of(1 << 16);
            // SAFETY: a fresh allocation of ours.
            let mem = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
            assert!(!mem.is_null());
            // Fill with non-zero pattern so every mip uploads.
            // SAFETY: inside `mem`.
            unsafe {
                let s = std::slice::from_raw_parts_mut(mem, layout.size as usize);
                for (i, b) in s.iter_mut().enumerate() {
                    *b = ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
                }
            }
            let tex = make(mem as usize, &desc, 0, None).expect("Metal BC texture");
            let mut stream = Stream::default();
            let before_fail = TEST_DETILE_FAILS.load(Ordering::Relaxed);
            let before_ok = TEST_UPLOADS.load(Ordering::Relaxed);
            let staging = tex.refresh(1, &mut stream);
            assert!(staging.is_some(), "dxgi={dxgi} {width}x{height} mips={mips} should produce staging");
            assert_eq!(TEST_DETILE_FAILS.load(Ordering::Relaxed), before_fail, "dxgi={dxgi} had detile failures");
            assert!(TEST_UPLOADS.load(Ordering::Relaxed) > before_ok, "dxgi={dxgi} should record upload");
            let errors_before = m.errors();
            let serial = m.submit(&mut stream).expect("submit BC upload");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "BC upload timed out");
            assert_eq!(m.errors(), errors_before, "Metal rejected BC upload for dxgi={dxgi}");
            drop(staging);
            drop(tex);
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(mem.cast(), 0, MEM_RELEASE) };
        }
    }

    /// `VICTORY_METAL_RT_LAZY_USAGE`: a colour render target is made without
    /// shader write and pixel format views; a view in its own format does
    /// not promote it, an unordered use does, once, keeping its texels and
    /// handing its views and its place in `TEXTURES` to the promoted
    /// texture; a view in another layout promotes another; the next
    /// submission rewrites the slots first.
    #[test]
    fn a_lazy_render_target_is_promoted_once_with_its_texels_and_views() {
        let name = "a_lazy_render_target_is_promoted_once_with_its_texels_and_views";
        let Some(m) = super::super::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        let alloc = || {
            // SAFETY: a fresh allocation of ours (left to the process: the textures keep its address).
            let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!at.is_null());
            at as usize
        };
        // R8G8B8A8_UNORM, 64x64, a render target.
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(64, 64, 28, 0)).expect("desc");
        desc.flags = RENDER_TARGET;
        let (mem, mem2) = (alloc(), alloc());
        TEST_LAZY.with(|c| c.set(true));
        let t = texture_of(mem, &desc).expect("target");
        let t2 = texture_of(mem2, &desc).expect("target");
        TEST_LAZY.with(|c| c.set(false));
        assert!(t.lazy.is_some(), "not made lazily");
        assert_eq!(t.usage & (2 | 0x10), 0, "made with shader write or pixel format views");
        let same: ViewKey = (t.format, kind::TWO_ARRAY, 0, 1, 0, 1, 0);
        let old_view = t.view(same).expect("a view in its own format");
        assert!(t.promoted().is_none(), "a view in its own format promoted it");
        let mut s = Stream::default();
        let clear = super::super::stream::Attachment { texture: t.handle, load: 1, ..Default::default() };
        s.pass(&[(clear, [0.25, 0.5, 0.75, 1.0])], None, None, (64, 64), 1, 1);
        s.end_pass();
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the clear timed out");
        note_unordered(&t);
        let n = t.promoted().expect("an unordered use did not promote it");
        assert_eq!(n.usage & (2 | 0x10), 2 | 0x10, "promoted without both flags");
        assert!(n.lazy.is_none());
        assert!(Arc::ptr_eq(&texture_of(mem, &desc).expect("target"), &n), "TEXTURES still has the old texture");
        note_unordered(&n);
        assert!(n.promoted().is_none(), "promoted twice");
        let new_view = t.view(same).expect("view");
        assert_ne!(new_view.handle, old_view.handle, "the old texture's view");
        assert_eq!(new_view.handle, n.view(same).expect("view").handle, "not the promoted texture's view");
        // (The slots to rewrite are the process's, and any submission rewrites
        // them: another test's, come between the promotion and this look, had
        // this read false in one run of five of the tests under "metal::",
        // 14 Dec 2026. So it must hold only when no submission but this
        // test's own came between its two.)
        let waiting = repoints_waiting();
        let cleared = serial;
        let out = alloc();
        let w = m.wrap(out as *const u8, 1 << 16).expect("wrap");
        let mut s = Stream::default();
        s.download(n.handle, 0, 0, [0; 3], [64, 64, 1], w.handle, 0, 256, 256 * 64);
        let serial = m.submit(&mut s).expect("submit");
        assert!(waiting || serial > cleared + 1, "the promotion left no slots to rewrite");
        assert!(!repoints_waiting(), "the submission did not rewrite the slots first");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the download timed out");
        // SAFETY: the GPU is done with it.
        let texels = unsafe { std::slice::from_raw_parts(out as *const u8, 64 * 64 * 4) };
        for px in texels.chunks(4) {
            assert!(px[0].abs_diff(64) <= 1 && px[1].abs_diff(128) <= 1 && px[2].abs_diff(191) <= 1 && px[3] == 255, "texels lost: {px:?}");
        }
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        // A view in another layout promotes the other one.
        assert!(t2.view((mtl::R32_UINT, kind::TWO, 0, 1, 0, 1, 0)).is_some());
        assert!(t2.promoted().is_some(), "a view in another layout did not promote it");
        m.release(w.handle);
    }

    #[test]
    fn only_written_textures_with_layers_depth_or_levels_take_the_atomic_flag() {
        let write = 1 | 2 | 0x10;
        for (kind, levels) in [(kind::THREE, 1), (kind::TWO_ARRAY, 1), (kind::TWO, 5), (kind::THREE, 4)] {
            assert!(takes_atomics(kind, mtl::R32_UINT, levels, write), "{kind} {levels}");
            assert!(takes_atomics(kind, mtl::R32_SINT, levels, write), "{kind} {levels}");
            assert!(!takes_atomics(kind, mtl::R32_UINT, levels, 1 | 0x10), "not written");
            // Metal ends the process on the flag with any other format.
            for format in [mtl::R32_FLOAT, mtl::RG32_UINT, mtl::R16_UINT, mtl::RGBA8_UINT, mtl::RGBA32_UINT] {
                assert!(!takes_atomics(kind, format, levels, write), "{kind} {levels} {format}");
            }
        }
        assert!(!takes_atomics(kind::TWO, mtl::R32_UINT, 1, write));
    }

    /// Runs `host`, whose user data is the table of one unordered view, over
    /// `t`: the texels of `t` afterwards, of `bytes` each, and how many bytes of
    /// the pictures in `near` changed. All are filled with zeros first. `mark` is
    /// dword 0 of the view's address (`emit`, "View addresses").
    fn after_a_dispatch(t: &MetalTexture, bytes: usize, near: &[Arc<MetalTexture>], host: &victory_shader::emit::HostShader, groups: [u32; 3], mark: u32) -> (Vec<u8>, usize) {
        dispatch_picture(t, bytes, near, host, groups, mark, None)
    }

    /// Optionally bind an existing shader-readable picture before the UAV.
    /// Only the output and adjacent guard pictures are cleared.
    fn dispatch_picture(t: &MetalTexture, bytes: usize, near: &[Arc<MetalTexture>], host: &victory_shader::emit::HostShader, groups: [u32; 3], mark: u32, input: Option<(&MetalTexture, bool)>) -> (Vec<u8>, usize) {
        use victory_shader::emit::root::{ParamKind, Visibility, with_root_signature};
        const ROOM: usize = 1 << 20;
        let m = super::super::metal().expect("the bridge");
        let alloc = || {
            // SAFETY: a fresh allocation of ours (left to the process).
            let at = unsafe { VirtualAlloc(std::ptr::null(), ROOM, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!at.is_null());
            at as usize
        };
        let layout = crate::pipeline::layout::layout(&[(host, Visibility::All)], true, true);
        let container = with_root_signature(&host.dxil, &layout.root.for_stage(Visibility::All).serialize()).expect("root signature");
        let pipeline = match input {
            Some((_, true)) => m.compute_pipeline_unchecked(&container),
            _ => m.compute_pipeline(&container),
        }.expect("pipeline");
        let [heap, ours, zeros] = [alloc(), alloc(), alloc()];
        // SAFETY: entries 1 and 2, and their corresponding marks, fit in ROOM.
        unsafe {
            use crate::descriptor::metal::Entry;
            let heap = heap as *mut Entry;
            let slot = if let Some((src, _)) = input {
                heap.add(1).write(Entry { gpu: 0, view: src.resource_id, metadata: 0 });
                2
            } else { 1 };
            heap.add(slot).write(Entry { gpu: 0, view: t.resource_id, metadata: 0 });
            (ours as *mut [u32; 4]).add(slot).write([mark, 0, 0, 0]);
        }
        let wrap = |at: usize| m.wrap(at as *const u8, ROOM).expect("wrap");
        let [heap, ours, zeros] = [heap, ours, zeros].map(wrap);
        let mut arguments: Vec<u8> = Vec::new();
        for param in &layout.root.params {
            match param.kind {
                ParamKind::Constants { dwords } => {
                    let mut user = vec![0u32; dwords as usize];
                    // The table: the heap's second slot, of 32 bytes in the title's.
                    host.user_data.iter().for_each(|u| user[u.index as usize] = 32);
                    arguments.extend(user.iter().flat_map(|v| v.to_le_bytes()));
                }
                _ => {
                    arguments.resize(arguments.len().next_multiple_of(8), 0);
                    arguments.extend(ours.gpu.to_le_bytes());
                }
            }
        }
        if !layout.root.samplers.is_empty() {
            // Same final root argument as the live pipeline. Metal can
            // materialize a comparison sampler from this table at run time.
            let address = crate::descriptor::metal::static_sampler_table(&layout.root.samplers).expect("static samplers");
            arguments.resize(arguments.len().next_multiple_of(8), 0);
            arguments.extend(address.to_le_bytes());
        }
        let size = |t: &MetalTexture| [t.width, t.height, t.depth_or_layers];
        let row = |t: &MetalTexture, bytes: usize| (t.width as usize * bytes).next_multiple_of(256) as u64;
        let backs: Vec<_> = near.iter().map(|_| alloc()).chain([alloc()]).collect();
        let mut s = Stream::default();
        // (The pictures nearby hold 4 bytes a texel.)
        let all: Vec<(&MetalTexture, usize)> = near.iter().map(|n| (&**n, 4)).chain([(t, bytes)]).collect();
        for &(t, bytes) in &all {
            s.upload(zeros.handle, 0, row(t, bytes), row(t, bytes) * u64::from(t.height), t.handle, 0, 0, [0; 3], size(t));
        }
        s.barrier();
        s.dispatch(pipeline.handle, pipeline.threads, (heap.handle, 0), &arguments, groups);
        s.barrier();
        for (&(t, bytes), &back) in all.iter().zip(&backs) {
            s.download(t.handle, 0, 0, [0; 3], size(t), wrap(back).handle, 0, row(t, bytes), row(t, bytes) * u64::from(t.height));
        }
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let texels = |t: &MetalTexture, bytes: usize, back: usize| -> Vec<u8> {
            let (row, line) = (row(t, bytes) as usize, t.width as usize * bytes);
            // SAFETY: the GPU is done with it; `ROOM` bytes.
            let data = unsafe { std::slice::from_raw_parts(back as *const u8, ROOM) };
            (0..(t.height * t.depth_or_layers) as usize).flat_map(|y| data[y * row..][..line].iter().copied()).collect()
        };
        let changed = near.iter().zip(&backs).map(|(n, &back)| texels(n, 4, back).iter().filter(|&&b| b != 0).count()).sum();
        (texels(t, bytes, backs[near.len()]), changed)
    }

    /// Whether the tests that run a program through the converter can run.
    fn converter(name: &str) -> bool {
        let there = super::super::metal().is_some() && std::env::var_os("VICTORY_MSC_LIB").is_some();
        if !there {
            println!("SKIPPED {name}: no Metal bridge or converter");
        }
        there
    }

    /// An unordered texture of the title's, `depth` deep or (0) a 2D picture.
    fn unordered(width: u32, height: u32, depth: u16, format: u32) -> Arc<MetalTexture> {
        // SAFETY: a fresh allocation of ours (left to the process).
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!at.is_null());
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(u64::from(width), height, format, 0)).expect("desc");
        desc.flags = UNORDERED;
        if depth > 0 {
            (desc.dimension, desc.depth_or_array_size) = (TEXTURE_3D, depth);
        }
        texture_of(at as usize, &desc).expect("texture")
    }

    /// Bits a shader sets in a volume land in the slices it names
    /// ([`takes_atomics`]): a program of the title's kind, through the
    /// converter, sets one bit in every texel of an 8x8x8 volume made for an
    /// unordered resource. Without the flag none of the 512 came out right.
    #[test]
    fn bits_set_in_a_volume_land_in_their_slices() {
        use victory_shader::emit::{Options, test_programs};
        if !converter("bits_set_in_a_volume_land_in_their_slices") {
            return;
        }
        const N: usize = test_programs::VOLUME_THREADS as usize;
        let t = unordered(N as u32, N as u32, N as u16, 42);
        assert_eq!((t.kind, t.format, t.usage & (2 | ATOMIC)), (kind::THREE, mtl::R32_UINT, 2 | ATOMIC));
        let host = test_programs::set_volume_bits(Options::default()).expect("translated");
        let (texels, _) = after_a_dispatch(&t, 4, &[], &host, [1; 3], 0);
        let at = |i: usize| u32::from_le_bytes(texels[i * 4..][..4].try_into().expect("a texel"));
        let wrong = (0..N * N * N).filter(|&i| at(i) != 1 << ((i % N + i / N % N + i / N / N) & 31)).count();
        assert_eq!(wrong, 0, "of {} texels", N * N * N);
    }

    /// Load an SRV and UAV, run the probe (result in v2), and write
    /// one result word per thread. Use the normal translation path.
    fn translated_reader(probe: &[u32]) -> victory_shader::emit::HostShader {
        use victory_shader::emit::{Options, emit_with};
        use victory_shader::native::{ComputeIo, HwStage, NativeProgram, RootParam, StageIo};
        use victory_shader::{Container, ResourceType, RootType, UsedResource, io, ir, resource, structure};
        let mut code: Vec<u32> = vec![
            0xBE86_0300, 0xBE87_0380, // table in s[6:7]
            0xF40C_0203, 0xFA00_0000, // SRV s[8:15]
            0xF40C_0403, 0xFA00_0020, // UAV s[16:23]
            0x8F01_8301, 0x8F02_8202, // group origin, 8 by 4
            0x4A00_0001, 0x4A02_0202, // global x and y
            0xBF8C_C07F, // wait for descriptors
        ];
        code.extend_from_slice(probe);
        code.extend_from_slice(&[
            0xF064_1108, 0x0004_0200, // image_atomic_or v2
            0xBF81_0000,
        ]);
        let entry = |kind, table_offset_dwords| UsedResource {
            kind, root: RootType::Table, table_offset_dwords, lower_bound: 0, stride: 0, dwords: 8, user_data: 0, slot: 0,
        };
        let native = NativeProgram {
            stage: HwStage::Cs, wave64: false, vgprs: 8,
            layout: vec![RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 }],
            used: vec![entry(ResourceType::Srv, 0), entry(ResourceType::Uav, 8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 1 << 1 | 1 << 7 | 1 << 8 | 1 << 11, threads: [8, 4, 1] }),
            code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        emit_with(&Container { parts: Vec::new() }, &native, &p, &st, &io, &res, Options::default()).unwrap()
    }

    /// A translated image_load on the UINT view, followed by a bit test as
    /// in shadow tile classification. A CPU readback alone misses conversion
    /// to float or an incorrect resource type in the consuming shader.
    fn mask_bit_reader() -> victory_shader::emit::HostShader {
        translated_reader(&[
            0xF000_1108, 0x0002_0200, // image_load v2
            0xBF8C_3F70, // wait for v2
            0x3604_0482, // v_and_b32 v2, 2, v2
        ])
    }

    /// Match the glass shadow receiver, including the static linear
    /// comparison sampler. Test the sampled depth texture separately
    /// from the packed integer plane that compute actually writes.
    #[test]
    fn glass_shadow_comparison_reads_synced_depth_on_metal() {
        if !converter("glass_shadow_comparison_reads_synced_depth_on_metal") {
            return;
        }
        let m = super::super::metal().expect("Metal");
        let map = texture(crate::resource::test_texture_flags(16, 16, 55, 1, 6)).expect("D16");
        let twin = map.depth_twin().expect("writable plane");
        let plane = &twin.planes[0];
        let input = m.new_buffer(4096).expect("rows");
        let dest = unordered(8, 4, 0, 42);
        let read = |reference: f32| {
            let shader = translated_reader(&[
                0xBE98_03FF, 0x0000_3092, // s24..27, clamp, linear, less-equal
                0xBE99_03FF, 0x00C0_0000,
                0xBE9A_03FF, 0x1850_0000,
                0xBE9B_0380,
                0x7E06_02FF, reference.to_bits(), // v3, reference
                0x7E08_02F0, 0x7E0A_02F0, // v4..5, UV at center
                0xF0BC_0108, 0x00C2_0203, // image_sample_c_lz v2
                0xBF8C_3F70, // vmcnt(0)
            ]);
            assert_eq!(shader.static_samplers.len(), 1);
            assert_eq!(shader.static_samplers[0].filter, 0x95);
            assert_eq!(shader.static_samplers[0].comparison, 4);
            shader
        };
        let low = read(0.25);
        let high = read(0.75);
        let upload = |left: u16, right: u16| {
            for y in 0..16 {
                // SAFETY: the 4096-byte buffer is live through the wait.
                // The sixteen 32-byte rows start at 256-byte intervals.
                let row = unsafe { std::slice::from_raw_parts_mut((input.cpu + 256 * y) as *mut u16, 16) };
                row[..8].fill(left);
                row[8..].fill(right);
            }
            let mut stream = Stream::default();
            stream.upload(input.handle, 0, 256, 4096, plane.handle, 0, 0, [0; 3], [16, 16, 1]);
            stream.barrier();
            assert!(map.record_twin_sync(true, &mut stream));
            let serial = m.submit(&mut stream).expect("sync");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        };
        let check = |shader: &victory_shader::emit::HostShader, expected: f32| {
            for unchecked in [false, true] {
                let (out, _) = dispatch_picture(&dest, 4, &[], shader, [1; 3], 0, Some((&map, unchecked)));
                assert_eq!(out.len(), 8 * 4 * 4);
                let mut bad = 0;
                for word in out.chunks_exact(4) {
                    let value = f32::from_le_bytes(word.try_into().unwrap());
                    if !value.is_finite() || (value - expected).abs() > 0.001 {
                        bad += 1;
                    }
                }
                println!("glass depth comparison {expected}, unchecked={unchecked}: {bad} wrong of 32");
                assert_eq!(bad, 0);
            }
        };
        upload(0x1234, 0x1234);
        check(&low, 0.0);
        upload(0x7fff, 0x7fff);
        check(&low, 1.0);
        check(&high, 0.0);
        upload(0x1234, 0x7fff);
        check(&low, 0.5);
        assert_eq!(m.errors(), 0);
        m.release(input.handle);
    }

    /// R7 enables both NARROW_OR and R8_ATOMICS. The view still says R8
    /// after widening, but each mask bit must then land in its own dword.
    #[test]
    fn transparency_mask_uses_the_backing_texel_size() {
        use super::super::wide_r8::FORCED;
        use victory_shader::emit::{Options, test_programs};
        if !converter("transparency_mask_uses_the_backing_texel_size") {
            return;
        }
        let host = test_programs::set_mask_bits(Options { narrow_or: true, ..Options::default() }).expect("translated");
        let (w, h) = (320u32, 180u32);
        let groups = [w.div_ceil(test_programs::MASK_THREADS), h.div_ceil(test_programs::MASK_THREADS), 1];
        let reader = mask_bit_reader();
        for wide in [false, true] {
            let previous = FORCED.replace(Some(wide));
            let t = unordered(w, h, 0, 62);
            FORCED.set(previous);
            assert_eq!(t.wide_r8(), wide);
            let physical = if wide { mtl::R32_UINT } else { mtl::R8_UINT };
            assert_eq!(super::shadow_view(&t, t.resource_id), Some((physical, 0, 0)));
            let mark = crate::descriptor::metal::mask_mark_for_test(t.clone(), w, h);
            let bytes = if wide { 4 } else { 1 };
            let (data, _) = after_a_dispatch(&t, bytes, &[], &host, groups, mark);
            assert_eq!(data.len(), w as usize * h as usize * bytes);
            let wrong = data.chunks_exact(bytes).enumerate().filter(|(i, pixel)| {
                let value = pixel.iter().rev().fold(0u32, |n, &b| n << 8 | u32::from(b));
                value != 1 << ((i % w as usize + i / w as usize) & 7)
            }).count();
            println!("transparency mask: {wrong} of {} wrong, wide={wide}, mark={mark:#x}", w * h);
            assert_eq!(wrong, 0);
            assert_eq!(mark == 0, wide);
            for unchecked in [false, true] {
                let dest = unordered(w, h, 0, 42);
                let (out, _) = dispatch_picture(&dest, 4, &[], &reader, [w / 8, h / 4, 1], 0, Some((&t, unchecked)));
                let wrong = out.chunks_exact(4).enumerate().filter(|(i, pixel)| {
                    let expected = if (i % w as usize + i / w as usize) & 7 == 1 { 2u32 } else { 0 };
                    **pixel != expected.to_le_bytes()
                }).count();
                println!("transparent shadow bit: {wrong} wrong, wide={wide}, unchecked={unchecked}");
                assert_eq!(wrong, 0);
            }
        }
    }

    /// Bits a shader sets in a picture of 8 bits a texel land in their texels
    /// and nowhere else (`Options::narrow_or`): a program of the title's kind,
    /// through the converter, sets one bit in every texel of the picture and in
    /// some past its edge, with other pictures before and after it in memory.
    /// Without it three quarters of the bits of a 320x180 one went astray.
    #[test]
    fn bits_set_in_a_picture_of_bytes_land_in_their_texels() {
        use victory_shader::emit::{NARROW_PICTURE, Options, test_programs};
        if !converter("bits_set_in_a_picture_of_bytes_land_in_their_texels") {
            return;
        }
        let near = |n: usize| (0..n).map(|_| unordered(256, 256, 0, 42)).collect::<Vec<_>>();
        let on = test_programs::set_mask_bits(Options { narrow_or: true, ..Options::default() }).expect("translated");
        let off = test_programs::set_mask_bits(Options::default()).expect("translated");
        assert!(on.view_addresses && !off.view_addresses, "the size comes from the view's address");
        // The title's mask, larger ones, and one whose bytes are not all reached (no bit is set in it).
        for (w, h, format, bytes) in [(320, 180, 62, 1), (640, 360, 62, 1), (200, 100, 62, 1), (129, 129, 62, 1), (100, 200, 57, 2), (320, 180, 42, 4)] {
            let mut others = near(3);
            // Exercise narrow_or on actual byte pictures even if the launcher
            // enables wider backing by default. The other test exercises both.
            let previous = super::super::wide_r8::FORCED.replace(Some(false));
            let t = unordered(w, h, 0, format);
            super::super::wide_r8::FORCED.set(previous);
            others.extend(near(6));
            let mark = crate::descriptor::host::narrow_words(&[3, 0, 0, 0, w, 0, h, 1 | 1 << 16, format, 1, 0, 1, 4, 0], None);
            let groups = [w.div_ceil(test_programs::MASK_THREADS) + 1, h.div_ceil(test_programs::MASK_THREADS) + 1, 1];
            let count = |target: &MetalTexture, bytes: usize, host: &victory_shader::emit::HostShader, mark: u32| {
                let (w, h) = (target.width, target.height);
                let (texels, changed) = after_a_dispatch(target, bytes, &others, host, groups, mark);
                let at = |i: usize| texels[i * bytes..][..bytes].iter().rev().fold(0u32, |v, &b| v << 8 | u32::from(b));
                let set = |i: usize| if mark == NARROW_PICTURE { 0 } else { 1 << ((i % w as usize + i / w as usize) & 7) };
                ((0..(w * h) as usize).filter(|&i| at(i) != set(i)).count(), changed)
            };
            // An unmodified InterlockedOr on R8 or R16 can overwrite
            // unrelated allocations on Apple7. Exercise its entire dispatch
            // in an R32_UINT control large enough for the extra groups.
            let control = unordered(groups[0] * test_programs::MASK_THREADS, groups[1] * test_programs::MASK_THREADS, 0, 42);
            assert_eq!(count(&control, 4, &off, 0), (0, 0), "{w}x{h} format {format}: dword control");
            assert_eq!(count(&t, bytes, &on, mark), (0, 0), "{w}x{h} format {format}: texels wrong, bytes changed nearby");
        }
    }

    /// mac (`VICTORY_METAL_DIRECT_READ=1`, from macbox-gdk 60c3ac4): title
    /// memory is read in place only where one wrap holds all of the bytes
    /// asked for. A run that leaves its wrap, memory no wrap holds, and a
    /// look with no wraps go through the kernel, which gives zeros for memory
    /// that is not there, where a read of our own would fault.
    #[test]
    fn title_memory_is_read_in_place_only_where_a_wrap_holds_all_of_it() {
        let wraps = [(0x1_0000, 0x3_0000), (0x5_0000, 0x6_0000)];
        for (lo, hi) in [(0x1_0000, 0x3_0000), (0x1_fff0, 0x2_0010), (0x5_0000, 0x5_0001), (0x5_ffff, 0x6_0000)] {
            assert!(covered(&wraps, lo, hi), "{lo:#x}..{hi:#x} lies in a wrap");
        }
        // Begins before a wrap, runs past one, lies in the gap, crosses the gap, lies after the
        // last and before the first, and nothing at all.
        for (lo, hi) in [(0xffff, 0x1_0010), (0x2_fff0, 0x3_0001), (0x3_0000, 0x4_0000), (0x2_ffff, 0x5_0001), (0x6_0000, 0x6_0001), (0, 1), (0x2_0000, 0x2_0000)] {
            assert!(!covered(&wraps, lo, hi), "{lo:#x}..{hi:#x} is not in one wrap");
        }
        assert!(!covered(&[], 0, 1));

        let page = crate::watch::PAGE;
        // Two pages reserved, the first there (and held by a wrap); the second is not.
        // SAFETY: a fresh reservation of ours, and its first page committed.
        let at = unsafe {
            let at = VirtualAlloc(std::ptr::null(), 2 * page, MEM_RESERVE, PAGE_READWRITE);
            assert!(!at.is_null() && !VirtualAlloc(at, page, MEM_COMMIT, PAGE_READWRITE).is_null());
            at as usize
        };
        let noise = |i: usize| ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
        // SAFETY: the committed page.
        let first = unsafe { std::slice::from_raw_parts_mut(at as *mut u8, page) };
        for (i, b) in first.iter_mut().enumerate() {
            *b = noise(i);
        }
        let wraps = [(at, at + page)];
        let mut reads = Reads::default();
        let mut dst = vec![0xeeu8; 2 * page];
        // Inside the wrap: in place.
        copy_title_bytes(dst.as_mut_ptr(), at + 16, 4096, Some(&wraps), &mut reads);
        assert_eq!((reads.direct, reads.kernel), ((1, 4096), (0, 0)));
        assert!(dst[..4096].iter().enumerate().all(|(i, &b)| b == noise(i + 16)));
        // Past the wrap's end: through the kernel, which copies what is there and gives zeros
        // for the rest.
        dst.fill(0xee);
        copy_title_bytes(dst.as_mut_ptr(), at + page - 32, 64, Some(&wraps), &mut reads);
        assert_eq!((reads.direct.0, reads.kernel), (1, (1, 64)), "read in place past its wrap's end");
        assert!(dst[..32].iter().enumerate().all(|(i, &b)| b == noise(page - 32 + i)), "what is there");
        assert!(dst[32..64].iter().all(|&b| b == 0), "zeros for what is not");
        // No wrap over it (a texture outside every reservation), and a look with no wraps.
        copy_title_bytes(dst.as_mut_ptr(), at, 256, Some(&[]), &mut reads);
        copy_title_bytes(dst.as_mut_ptr(), at, 256, None, &mut reads);
        assert_eq!((reads.direct.0, reads.kernel.0), (1, 3));
        assert!(dst[..256].iter().enumerate().all(|(i, &b)| b == noise(i)));

        // A page hashed where it is and from its copy: the same hash; a page that is not
        // there hashes as zeros.
        let own = hash_bytes(first);
        let mut hits = 0;
        assert_eq!(hash_title_page(at, page, &wraps, 0, false, &mut hits, &mut reads), own);
        assert_eq!((reads.direct.0, reads.kernel.0), (2, 3), "not hashed in place");
        assert_eq!(hash_title_page(at, page, &[], 0, false, &mut hits, &mut reads), own);
        assert_eq!(hash_title_page(at + page, page, &wraps, 0, false, &mut hits, &mut reads), 1, "a page that is not there");
        assert_eq!((reads.direct.0, reads.kernel.0), (2, 5), "a page outside the wrap hashed in place");

        // A span's read: inside the wrap in place; across its end through the kernel.
        let mut tiled = vec![0xeeu8; 2 * page];
        read_span(&mut tiled, at, 256, 512, &BTreeSet::new(), Some(&wraps), &mut reads);
        assert_eq!((reads.direct.0, reads.kernel.0), (3, 5));
        assert!(tiled[256..512].iter().enumerate().all(|(i, &b)| b == noise(256 + i)));
        read_span(&mut tiled, at, 0, 2 * page, &BTreeSet::new(), Some(&wraps), &mut reads);
        assert_eq!((reads.direct.0, reads.kernel.0), (3, 6), "a span past its wrap's end read in place");
        assert!(tiled[..page].iter().enumerate().all(|(i, &b)| b == noise(i)) && tiled[page..].iter().all(|&b| b == 0));

        // Counted for the frame's line when the look's reads go.
        use crate::metal::streaming::{C, counted};
        let before = (counted(C::DirectReads), counted(C::KernelReads));
        drop(reads);
        assert!(counted(C::DirectReads) >= before.0 + 3 && counted(C::KernelReads) >= before.1 + 6);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// mac (`VICTORY_METAL_DIRECT_READ=1`, from macbox-gdk 60c3ac4, 68188b2,
    /// 9344fd0, 960466e): a texture inside a direct-mapped reservation whose
    /// memory a wrap holds is read in place by the second phase, first upload
    /// and written page alike, and its uploads and hashes are those of the
    /// same texture read through the kernel. Once the wrap is gone (the view
    /// unmapped) it is read through the kernel again, the switch still on.
    #[test]
    fn with_direct_read_a_wrapped_texture_in_a_reservation_uploads_what_the_kernels_copy_uploads() {
        let name = "with_direct_read_a_wrapped_texture_in_a_reservation_uploads_what_the_kernels_copy_uploads";
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        use crate::metal::streaming::{C, Switch, counted, test_set};
        const RGBA8_UNORM: u32 = 28;
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(256, 256, RGBA8_UNORM, 1)).expect("desc");
        desc.mip_levels = 3;
        let size = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.size as usize;
        let page = crate::watch::PAGE;
        let pool_len = size.next_multiple_of(page);
        // The same bytes in two pools (write-watched, as the title's), a texture in each.
        let made = || -> (usize, Arc<MetalTexture>) {
            let pool = crate::watch::tests::pool(pool_len / page);
            // SAFETY: the pool, which nothing guards yet.
            let bytes = unsafe { std::slice::from_raw_parts_mut(pool as *mut u8, size) };
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
            }
            (pool, Arc::new(make(pool, &desc, 0, None).expect("a texture in the pool")))
        };
        let (pool_a, a) = made();
        let (pool_b, b) = made();
        // The first pool is a reservation, and one wrap holds it (a mapped view's).
        crate::watch::metal_physical_reserved(pool_a, pool_len);
        super::super::memory::wrap(pool_a, pool_len);
        assert_eq!(super::super::memory::wrapped_spans_batch(&[(pool_a, pool_a + size)]), [vec![(pool_a, pool_a + size)]], "not wrapped");
        // A look at both in frame `frame`: the first through `detile_bucket` with the switch
        // on, the second with it off; their uploads (level, slice, origin, size, row, bytes).
        type Uploads = Vec<(u32, u32, [u32; 3], [u32; 3], u64, u64)>;
        let look = |frame: u64| -> Option<(Uploads, Uploads)> {
            let (wa, wb) = (a.take_dirty(frame), b.take_dirty(frame));
            assert_eq!(wa.is_some(), wb.is_some(), "one of the two has nothing to look at");
            let (wa, wb) = (wa?, wb?);
            let uploads = |work: &DirtyWork, direct: bool| -> Uploads {
                let _switch = test_set(Switch::DirectRead, direct);
                let mut cmds = Vec::new();
                let mut batch = StagingBatch::default();
                detile_bucket(&[work], &mut cmds, &mut batch);
                drop(batch.finish());
                cmds.iter().map(|c| (c.mip, c.slice, c.origin, c.size, c.row, c.image)).collect()
            };
            Some((uploads(&wa, true), uploads(&wb, false)))
        };
        let hashes = |t: &MetalTexture| {
            let st = t.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.hashes.clone(), st.page_hashes.clone())
        };
        let write = |offset: usize, value: u8| {
            for pool in [pool_a, pool_b] {
                // SAFETY: inside a pool; a guarded page faults, and the handler opens it.
                unsafe { ((pool + offset) as *mut u8).write_volatile(value) };
            }
        };
        let counts = || (counted(C::DirectReads), counted(C::KernelReads));

        let before = counts();
        let (ua, ub) = look(1).expect("the first look");
        assert!(!ua.is_empty(), "nothing uploaded at the first look");
        assert_eq!(ua, ub, "the first upload read in place, and through the kernel");
        assert_eq!(hashes(&a), hashes(&b));
        let first = counts();
        assert!(first.0 > before.0, "nothing was read in place");
        assert!(first.1 > before.1, "the other texture is read through the kernel");
        assert!(look(2).is_none(), "nothing was written");

        // The title writes a page of each: hashed in place, and uploaded the same.
        write(4 * 64 + 5, 0x5a);
        let (ua, ub) = look(3).expect("the written page is taken");
        assert!(!ua.is_empty(), "the written page was not uploaded");
        assert_eq!(ua, ub, "a written page read in place, and through the kernel");
        assert_eq!(hashes(&a), hashes(&b));
        let second = counts();
        assert!(second.0 > first.0, "the written page was not read in place");

        // The wrap goes: through the kernel, with the switch on still.
        super::super::memory::unwrap(pool_a, pool_len);
        write(4 * 64 + 6, 0x5b);
        let (ua, ub) = look(4).expect("the written page is taken");
        assert_eq!(ua, ub, "read through the kernel both ways");
        assert_eq!(hashes(&a), hashes(&b));
        let third = counts();
        assert_eq!(third.0, second.0, "memory no wrap holds was read in place");
        assert!(third.1 > second.1);

        crate::watch::metal_physical_released(pool_a);
        drop((a, b));
        crate::watch::tests::free(pool_a);
        crate::watch::tests::free(pool_b);
    }

    /// mac (`VICTORY_METAL_VIEWED_FAST=1`, from macbox-gdk 9344fd0): an
    /// entry's kept bit is asked alone, and is forgotten when its texture is
    /// found no longer passable: never uploaded or waiting for a finer mip,
    /// with a tracker that has no bit, or with another tracker.
    #[test]
    fn a_viewed_entrys_kept_bit_is_asked_alone_and_forgotten_when_its_texture_is_not_passable() {
        let e = ViewedEntry::new(bare_texture());
        assert_eq!(e.kept_clean(|_| true), None, "a bit kept from the start");
        e.keep(true, 7);
        let asked = std::cell::Cell::new(u32::MAX);
        assert_eq!(e.kept_clean(|bit| { asked.set(bit); true }), Some(true));
        assert_eq!(asked.get(), 7, "another bit asked");
        assert_eq!(e.kept_clean(|_| false), Some(false), "written: not passed over");
        assert_eq!(e.kept_clean(|_| true), Some(true), "kept until its texture is read");
        // Its texture read and found waiting for a finer mip (or never uploaded): forgotten.
        e.keep(false, 7);
        assert_eq!(e.kept_clean(|_| true), None, "the kept bit of a texture that is not passable");
        // A tracker with no bit (memory it tracks in part): none kept.
        e.keep(true, 7);
        e.keep(true, u32::MAX);
        assert_eq!(e.kept_clean(|_| true), None);
        // Another tracker's bit takes the kept one's place.
        e.keep(true, 7);
        e.keep(true, 9);
        assert_eq!(e.kept_clean(|bit| bit == 9), Some(true));
    }

    /// Held by the two tests of the trackers waiting to be dropped
    /// (`PENDING_DETACH`, the process's): one counts those it left waiting,
    /// the other drops all that wait before its pool goes, and the count was
    /// 0 for 8 when they ran together (one run of five of the tests under
    /// "metal::", 14 Dec 2026).
    static PENDING_DETACH_TESTS: Mutex<()> = Mutex::new(());

    /// mac (`VICTORY_METAL_VIEWED_FAST=1`, from macbox-gdk 9344fd0, c6b97b8):
    /// between two walks that take entries out, the entries with a clean kept
    /// bit are passed over, a write to a texture's memory brings it back, and
    /// a texture waiting for a finer mip loses its kept bit at the next walk
    /// that reads it. A texture no slot views keeps its place and its tracker
    /// for `DETACH_AGE` frames (taken out at once without the switch, and
    /// when only the list still holds it), and the trackers of those taken
    /// out are dropped `DETACHES_A_FRAME` a frame.
    #[test]
    fn with_viewed_fast_clean_entries_are_passed_over_and_detaches_are_paced() {
        use crate::metal::streaming::{C, counted};
        let _alone = PENDING_DETACH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let page = crate::watch::PAGE;
        let pool = crate::watch::tests::pool(3);
        // A texture (no Metal object behind it) with a tracker of `[at, at + page)`, its pages
        // taken, uploaded before, a slot viewing it.
        let tracked = |at: usize| -> Arc<MetalTexture> {
            let t = bare_texture();
            let tracker = crate::watch::track(at, page, true).expect("pool memory is tracked");
            assert!(!tracker.take(at, at + page).is_empty() && tracker.clean());
            t.tracked_bit.store(tracker.bit().expect("a tracker of whole pages has a bit"), Ordering::Relaxed);
            *t.tracked.lock().unwrap_or_else(|e| e.into_inner()) = Some(tracker);
            t.tracked_state.store(1, Ordering::Release);
            t.tried.store(true, Ordering::Relaxed);
            t.live_slots.store(1, Ordering::Relaxed);
            t
        };
        let take = |t: &MetalTexture, at: usize| {
            let g = t.tracked.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!g.as_ref().expect("a tracker").take(at, at + page).is_empty(), "nothing was written");
        };
        // SAFETY: inside the pool; a guarded page faults, and the handler opens it.
        let write = |at: usize| unsafe { (at as *mut u8).write_volatile(0x5a) };
        let textures = [tracked(pool), tracked(pool + page), tracked(pool + 2 * page)];
        let mut viewed: Vec<ViewedEntry> = textures.iter().cloned().map(ViewedEntry::new).collect();
        let (mut out, mut detach) = (Vec::new(), Vec::new());
        let frame = 1000;

        // The walk that takes entries out reads every texture, and keeps the bits.
        scan_all(&mut viewed, frame, true, &mut out, &mut detach);
        assert!(out.is_empty() && detach.is_empty() && viewed.len() == 3, "clean textures looked at or taken out");
        assert!(viewed.iter().all(|e| e.kept_clean(|_| true) == Some(true)), "bits not kept");
        // Between two of them every entry is passed over.
        let passed = counted(C::ViewedPassed);
        scan_kept(&viewed, &mut out);
        assert!(out.is_empty());
        assert!(counted(C::ViewedPassed) >= passed + 3, "not counted as passed over");
        // The title writes the second texture's memory: looked at, until its pages are taken.
        write(pool + page + 8);
        scan_kept(&viewed, &mut out);
        assert!(out.len() == 1 && Arc::ptr_eq(&out[0], &textures[1]), "the written texture is not the one looked at");
        take(&textures[1], pool + page);
        out.clear();
        scan_kept(&viewed, &mut out);
        assert!(out.is_empty(), "looked at again with its pages taken");

        // A finer mip waits for the first texture: its kept bit still passes it over (the
        // look takes it from the queue of first uploads instead), and the walk that reads
        // every texture looks at it and forgets the bit.
        textures[0].needs_mip_upload.store(true, Ordering::Release);
        scan_kept(&viewed, &mut out);
        assert!(out.is_empty());
        scan_all(&mut viewed, frame + 1, true, &mut out, &mut detach);
        assert!(out.len() == 1 && Arc::ptr_eq(&out[0], &textures[0]));
        let entry = |t: &Arc<MetalTexture>, viewed: &[ViewedEntry]| viewed.iter().position(|e| Arc::ptr_eq(&e.tex, t)).expect("listed");
        assert_eq!(viewed[entry(&textures[0], &viewed)].kept_clean(|_| true), None, "the kept bit of a texture waiting for a mip");
        out.clear();
        scan_kept(&viewed, &mut out);
        assert!(out.len() == 1 && Arc::ptr_eq(&out[0], &textures[0]), "passed over while a finer mip waits");
        // The mip uploaded: read once more, its bit kept again, then passed over.
        textures[0].needs_mip_upload.store(false, Ordering::Release);
        out.clear();
        scan_kept(&viewed, &mut out);
        scan_kept(&viewed, &mut out);
        assert!(out.is_empty());
        assert_eq!(viewed[entry(&textures[0], &viewed)].kept_clean(|_| true), Some(true));

        // No slot views the third texture: it keeps its place and its tracker, and is not
        // looked at though the title writes it.
        textures[2].live_slots.store(0, Ordering::Relaxed);
        textures[2].last_used.store(frame, Ordering::Relaxed);
        write(pool + 2 * page + 8);
        scan_kept(&viewed, &mut out);
        scan_all(&mut viewed, frame + DETACH_AGE - 1, true, &mut out, &mut detach);
        assert!(out.is_empty() && detach.is_empty() && viewed.len() == 3, "taken out or looked at within its hold");
        // A slot views it again within the hold: what the title wrote meanwhile is seen.
        textures[2].live_slots.store(1, Ordering::Relaxed);
        scan_kept(&viewed, &mut out);
        assert!(out.len() == 1 && Arc::ptr_eq(&out[0], &textures[2]), "a write while no slot viewed it was lost");
        take(&textures[2], pool + 2 * page);
        out.clear();
        // No slot again, and the hold passes: taken out, its tracker to be dropped.
        textures[2].live_slots.store(0, Ordering::Relaxed);
        textures[2].last_used.store(frame, Ordering::Relaxed);
        scan_all(&mut viewed, frame + DETACH_AGE, true, &mut out, &mut detach);
        assert!(viewed.len() == 2 && detach.len() == 1 && Arc::ptr_eq(&detach[0], &textures[2]));
        assert_eq!(detach_paced(std::mem::take(&mut detach)), (1, 1));
        assert_eq!(textures[2].tracked_state.load(Ordering::Relaxed), 0, "still tracked");
        assert!(textures[2].tracked.lock().unwrap_or_else(|e| e.into_inner()).is_none());

        // A texture only the list still holds goes at the next such walk, though it was
        // used a moment ago.
        let lone = bare_texture();
        lone.last_used.store(frame + DETACH_AGE, Ordering::Relaxed);
        viewed.push(ViewedEntry::new(lone));
        scan_all(&mut viewed, frame + DETACH_AGE + 1, true, &mut out, &mut detach);
        assert!(viewed.len() == 2 && detach.is_empty(), "kept with nothing else holding it");
        // Without the switch a texture no slot views goes at once.
        textures[1].live_slots.store(0, Ordering::Relaxed);
        textures[1].last_used.store(frame + DETACH_AGE + 2, Ordering::Relaxed);
        scan_all(&mut viewed, frame + DETACH_AGE + 2, false, &mut out, &mut detach);
        assert!(viewed.len() == 1 && detach.len() == 1 && Arc::ptr_eq(&detach[0], &textures[1]) && out.is_empty());
        detach.pop().expect("one").detach_tracked();

        // Forty trackers to drop: the frame's share now, the rest at the next look.
        let many: Vec<Arc<MetalTexture>> = (0..DETACHES_A_FRAME + 8).map(|_| tracked(pool + page)).collect();
        assert_eq!(detach_paced(many), (DETACHES_A_FRAME + 8, DETACHES_A_FRAME));
        assert_eq!(PENDING_DETACH.lock().unwrap_or_else(|e| e.into_inner()).len(), 8);
        assert_eq!(detach_paced(Vec::new()), (0, 8));
        assert!(PENDING_DETACH.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        drop(viewed);
        textures[0].detach_tracked();
        drop(textures);
        crate::watch::tests::free(pool);
    }

    /// mac (`VICTORY_METAL_VIEWED_FAST=1`): a texture uploaded before whose
    /// entry keeps a clean bit, and for which a finer mip then waits, is
    /// looked at by the frame's look all the same: taken from the queue of
    /// first uploads, which the look gives up otherwise.
    #[test]
    fn with_viewed_fast_a_finer_mip_is_uploaded_though_the_kept_bit_is_clean() {
        let name = "with_viewed_fast_a_finer_mip_is_uploaded_though_the_kept_bit_is_clean";
        let _alone = PENDING_DETACH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        use crate::metal::streaming::{Switch, test_set};
        let _on = test_set(Switch::ViewedFast, true);
        let (_, mut desc) = crate::resource::texture_memory(crate::resource::test_texture(64, 64, 28, 1)).expect("desc");
        desc.mip_levels = 3;
        let size = crate::resource::texture_layout(&desc).expect("layout").planes[0].layout.size as usize;
        let page = crate::watch::PAGE;
        let pool = crate::watch::tests::pool(size.div_ceil(page));
        // SAFETY: the pool, which nothing guards yet.
        let bytes = unsafe { std::slice::from_raw_parts_mut(pool as *mut u8, size) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(37) ^ (i >> 5)) | 1) as u8;
        }
        let t = Arc::new(make(pool, &desc, 0, None).expect("a texture in the pool"));
        let kept = || {
            let viewed = VIEWED.read().unwrap_or_else(|e| e.into_inner());
            viewed.iter().find(|e| Arc::ptr_eq(&e.tex, &t)).map(|e| e.kept_clean(|_| true))
        };
        let hash_of = |sub: usize| t.state.lock().unwrap_or_else(|e| e.into_inner()).hashes.get(sub).copied().unwrap_or(0);
        // Frames far past the last walk that took entries out, whichever test made it.
        let frame = VIEWED_SWEPT.load(Ordering::Relaxed) + 1000;
        let mut stream = Stream::default();
        // A view of level 1 and coarser, a slot: uploaded at the frame's look without level 0.
        note_viewed_mip(&t, 1);
        add_slot(&t);
        let first = refresh_viewed_as(frame, &mut stream, false);
        assert!(t.tried.load(Ordering::Relaxed) && hash_of(1) != 0 && hash_of(0) == 0, "levels 1 and 2 alone uploaded");
        // The next look reads it once more and keeps its bit.
        let second = refresh_viewed_as(frame + 1, &mut stream, false);
        assert_eq!(kept(), Some(Some(true)), "no clean bit kept");
        // A view of level 0: the bit is clean still, and the look uploads the level.
        note_viewed_mip(&t, 0);
        assert!(t.needs_mip_upload.load(Ordering::Acquire) && has_untried());
        let third = refresh_viewed_as(frame + 2, &mut stream, false);
        assert!(!third.is_empty() && hash_of(0) != 0, "the finer mip was passed over with its kept bit");
        assert!(!t.needs_mip_upload.load(Ordering::Acquire));

        // No slot views it: taken out at the next walk that takes entries out, its tracker
        // dropped in its turn.
        remove_slot(&t);
        t.last_used.store(0, Ordering::Relaxed);
        drop(refresh_viewed_as(frame + 2 + SWEEP_FRAMES, &mut stream, false));
        assert_eq!(kept(), None, "still listed");
        assert_eq!(t.tracked_state.load(Ordering::Relaxed), 0, "its tracker was not taken from it");
        assert!(t.tracked.lock().unwrap_or_else(|e| e.into_inner()).is_none());
        // (Other tests' textures may wait too: all dropped before the pool goes.)
        while !PENDING_DETACH.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            detach_paced(Vec::new());
        }
        drop((first, second, third));
        drop(t);
        crate::watch::tests::free(pool);
    }
}
