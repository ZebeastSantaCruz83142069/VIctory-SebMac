// Indirect counts adapted 2026-12-29 from HybridMac by bobaknabe (17f0c32)
// via ZverDVD 0.6.5, GPL-3.0-or-later. See the HybridMac notice.
//! mac: the title's command lists recorded for Metal (`VICTORY_GPU=metal`).
//!
//! A list gets its own method table here ([`table`]): the same slots as
//! [`super::list_table`], the commands recorded into plain command streams
//! (`crate::metal::Stream`) instead of a host D3D12 list. A list is cut
//! into segments where it waits for a memory value after commands, as on
//! the D3D12 path; the queues run segments in order once their waits hold
//! (`crate::queue`, `crate::hold`).
//!
//! What each draw or dispatch binds is worked out when it is recorded, from
//! the pipeline's layout (`crate::pipeline::layout`): each stage's root
//! arguments (user data by the D3D12 path's rules, root views as GPU
//! addresses of title memory) and the view and sampler heaps' Metal twins
//! (`crate::descriptor::metal`), whose view heap twin holds the page table
//! and view addresses of shaders reading title memory at addresses they
//! compute (`crate::metal::pages`). Render passes follow the render targets.
//!
//! Not recorded yet, and counted ([`dropped`]): indirect calls of other
//! signatures, texture copies of depth, resolves, unordered-access clears,
//! draws in topologies Metal has not, and what needs a page table where a
//! view heap's twin has none (root views read through the heap, title
//! memory).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

use super::{List, list_table};
use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use crate::hold::ValueWait;
use crate::metal::stream::{Attachment, RenderStage};
use crate::metal::texture::MetalTexture;
use crate::metal::{Handle, Stream, format};
use crate::object::This;
use crate::queue::Written;
use victory_shader::emit::root::{ParamKind, Visibility};
use victory_shader::native::RootType;

pub(crate) mod plan;
pub(crate) mod small_passes;

/// Expanded vertex buffer for a rectangle-list draw with an input layout:
/// filled at submission time via `crate::primitive::expand_rects` so updates
/// written by the title between recording and submission are seen.
pub(crate) struct RectExpand {
    src_va: u64,
    dst_ptr: *mut u8,
    rects: usize,
    stride: usize,
    elements: Vec<(u32, u32)>,
    handle: Handle,
}

// SAFETY: `dst_ptr` points into the Metal shared buffer `handle`, owned here.
unsafe impl Send for RectExpand {}
unsafe impl Sync for RectExpand {}

impl Drop for RectExpand {
    fn drop(&mut self) {
        if self.handle != 0
            && let Some(m) = crate::metal::metal()
        {
            m.release(self.handle);
        }
    }
}

/// A temporary Metal buffer kept alive until its owning segment finishes on the GPU.
struct TempBuffer(Handle);

impl Drop for TempBuffer {
    fn drop(&mut self) {
        if self.0 != 0
            && let Some(m) = crate::metal::metal()
        {
            m.release(self.0);
        }
    }
}

/// CPU-to-GPU staging copy for a `CopyTextureRegion` whose source title buffer
/// lives outside wrapped memory: filled from title memory at submission time.
pub(crate) struct BufferUpload {
    src_va: u64,
    dst_ptr: *mut u8,
    len: usize,
    handle: Handle,
}

// SAFETY: `dst_ptr` points into the Metal shared buffer `handle`, owned here.
unsafe impl Send for BufferUpload {}
unsafe impl Sync for BufferUpload {}

impl Drop for BufferUpload {
    fn drop(&mut self) {
        if self.handle != 0
            && let Some(m) = crate::metal::metal()
        {
            m.release(self.handle);
        }
    }
}

/// GPU-to-CPU staging copy for a `CopyTextureRegion` whose destination title
/// buffer lives outside wrapped memory: copied into title memory on completion.
pub(crate) struct BufferDownload {
    dst_va: u64,
    src_ptr: *const u8,
    len: usize,
    handle: Handle,
}

// SAFETY: `src_ptr` points into the Metal shared buffer `handle`, owned here.
unsafe impl Send for BufferDownload {}
unsafe impl Sync for BufferDownload {}

impl Drop for BufferDownload {
    fn drop(&mut self) {
        if self.handle != 0
            && let Some(m) = crate::metal::metal()
        {
            m.release(self.handle);
        }
    }
}

/// A depth texture's use in a segment: which side its first use needs,
/// an optional second side needed before any write in the segment, and
/// which side the segment left newer (`None`: unchanged).
pub(crate) struct TwinUse {
    pub(crate) depth: Arc<MetalTexture>,
    pub(crate) first: u8,
    pub(crate) late: Option<u8>,
    pub(crate) last: Option<u8>,
}

/// Submission-order depth-twin transition (matches `crate::twin::submitted`):
/// returns `(Some(to_depth), after_newer)` when a prelude sync is needed.
pub(crate) fn twin_submitted(first: u8, late: Option<u8>, last: Option<u8>, newer: u8) -> (Option<bool>, u8) {
    use crate::metal::texture::{BOTH, DEPTH, TWIN};
    let copy = if newer == DEPTH && (first == TWIN || late == Some(TWIN)) {
        Some(false)
    } else if newer == TWIN && (first == DEPTH || late == Some(DEPTH)) {
        Some(true)
    } else {
        None
    };
    let start = if copy.is_some() { BOTH } else { newer };
    (copy, last.unwrap_or(start))
}

pub(crate) fn glass_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GLASS_LOG"))
}

// Keep weak identities for the two observed grids. Registration is on
// descriptor creation only. A missed lock is missing data, never a reason
// to force a mirror or prolong a resource's lifetime across submissions.
struct MaskView {
    id: u64,
    token: u64,
    owner: std::sync::Weak<MetalTexture>,
}
static MASK_VIEWS: std::sync::Mutex<Vec<MaskView>> = std::sync::Mutex::new(Vec::new());
static MASK_TOKEN: AtomicU64 = AtomicU64::new(1);
fn mask_extent(width: u32, height: u32) -> bool {
    matches!((width, height), (320, 180) | (80, 45))
}

// Register the actual view once it exists. A lazy SRV can create its
// backing's successor during view creation. Only accept an exact live ID.
pub(crate) fn glass_register(t: &Arc<MetalTexture>, id: u64) {
    if id == 0 || t.samples != 1 || !(0..t.mips.min(32)).any(|n| mask_extent(t.width >> n, t.height >> n)) {
        return;
    }
    let promoted = t.promoted();
    let lookup = |owner: &Arc<MetalTexture>| crate::metal::texture::shadow_view(owner, id);
    let (t, (format, level, _)) = if let Some(pair) = promoted.as_ref().and_then(|n| lookup(n).map(|v| (n, v))) {
        pair
    } else if let Some(v) = lookup(t) {
        // The original view can have been selected before promotion.
        (t, v)
    } else {
        return;
    };
    if !matches!(format, format::mtl::R8_UINT | format::mtl::R32_UINT)
        || !mask_extent(t.width >> level, t.height >> level)
    {
        return;
    }
    let Ok(mut seen) = MASK_VIEWS.try_lock() else { return };
    let owner = Arc::downgrade(t);
    seen.retain(|v| v.owner.strong_count() != 0);
    if seen.len() >= 256 || seen.iter().any(|v| v.id == id && v.owner.ptr_eq(&owner)) {
        return;
    }
    let token = seen.iter().find(|v| v.owner.ptr_eq(&owner))
        .map_or_else(|| MASK_TOKEN.fetch_add(1, Ordering::Relaxed), |v| v.token);
    seen.push(MaskView { id, token, owner });
}

struct MaskBinding {
    texture: Arc<MetalTexture>,
    token: u64,
    width: u32,
    height: u32,
    level: u32,
    slice: u32,
    bytes: usize,
}

fn mask_binding(id: u64) -> Option<MaskBinding> {
    let (token, owner) = {
        let seen = MASK_VIEWS.try_lock().ok()?;
        let mut matches = seen.iter().filter(|v| v.id == id && v.owner.strong_count() != 0);
        let v = matches.next()?;
        if matches.next().is_some() { return None; }
        (v.token, v.owner.clone())
    };
    // No registry or descriptor lock is held while resolving the view.
    let texture = owner.upgrade()?;
    let (format, level, slice) = crate::metal::texture::shadow_view(&texture, id)?;
    let width = (texture.width >> level).max(1);
    let height = (texture.height >> level).max(1);
    if !mask_extent(width, height) { return None; }
    let bytes = match format {
        format::mtl::R8_UINT => 1,
        format::mtl::R32_UINT => 4,
        _ => return None,
    };
    Some(MaskBinding { texture, token, width, height, level, slice, bytes })
}

#[cfg(test)]
pub(crate) fn glass_binding_for_test(id: u64) -> Option<(u64, u32, u32, usize)> {
    mask_binding(id).map(|m| (m.token, m.width, m.height, m.bytes))
}

// Diagnostic for the directional shadow classifier. No pixels or
// descriptors leave the process. Count the two independent flags and
// combinations, without counting padding as unmarked tiles.
struct MaskRead {
    base: usize,
    width: usize,
    height: usize,
    token: u64,
    pitch: usize,
    bytes: usize,
    ordinal: u64,
    frame: u64,
    format: u32,
    finished: std::sync::atomic::AtomicBool,
    _storage: TempBuffer,
}

impl Drop for MaskRead {
    fn drop(&mut self) {
        // A recorded segment can be replayed. Count once at final
        // retirement while this read's storage is still exclusively owned.
        if self.finished.load(Ordering::Acquire) {
            // SAFETY: the allocation covers all padded rows and lives
            // through this destructor. Each GPU submission has retired.
            let data = unsafe { std::slice::from_raw_parts(self.base as *const u8, self.pitch * self.height) };
            let (counts, flagged) = tile_histogram(data, self.pitch, self.width, self.bytes);
            tracing::info!(frame = self.frame, call = self.ordinal, bytes = self.bytes, format = self.format, width = self.width, height = self.height, token = self.token, ?counts, flagged, "glass mask: 0, 1, 2, 3, other");
        }
    }
}

fn tile_histogram(data: &[u8], pitch: usize, width: usize, bytes: usize) -> ([u32; 5], u32) {
    let mut flagged = 0;
    let mut histogram = [0; 5];
    for row in data.chunks_exact(pitch) {
        for texel in row[..width * bytes].chunks_exact(bytes) {
            let value = texel.iter().rev().fold(0u32, |a, b| a << 8 | u32::from(*b));
            histogram[value.min(4) as usize] += 1;
            flagged += u32::from(value & 2 != 0);
        }
    }
    (histogram, flagged)
}

/// What a list has recorded and keeps until the queue has run it.
#[derive(Default)]
pub(crate) struct Segment {
    pub(crate) stream: Stream,
    /// The waits at its start.
    pub(crate) waits: Vec<ValueWait>,
    /// Bottom-of-pipe writes and query values, stored once the GPU has run it.
    pub(crate) after: Vec<(u64, Written, usize)>,
    /// Depth/stencil textures used in this segment, synced at submission in order.
    pub(crate) twin_uses: Vec<TwinUse>,
    /// mac (`VICTORY_METAL_CPU_PICTURES=1`, `crate::metal::cpu_pictures`): the
    /// pictures the title's processor draws that its compute programs read,
    /// brought up to date at submission.
    pub(crate) pictures: Vec<Arc<MetalTexture>>,
    /// What its commands name, kept alive until then.
    keep: Vec<Arc<MetalTexture>>,
    /// Staging memory of the uploads it records (copy sources brought up
    /// to date), kept until then.
    staging: Vec<crate::metal::texture::Staging>,
    /// Rectangle-list vertex expansions to run before submission.
    rect_expands: Vec<RectExpand>,
    /// Unwrapped buffer-to-texture staging uploads populated before submission.
    buffer_uploads: Vec<BufferUpload>,
    /// Unwrapped texture-to-buffer staging downloads copied back on completion.
    buffer_downloads: Vec<BufferDownload>,
    mask_read: Option<Box<MaskRead>>,
    /// `VICTORY_TEXTURE_BACK` GPU->CPU texture copy-backs tiled into title memory on completion.
    pub(crate) texbacks: Vec<Arc<crate::texback::MetalBack>>,
    /// Title memory ranges written directly on the GPU (`copy_memory`, `t2b`),
    /// notified to `crate::watch` once the segment finishes.
    gpu_writes: Vec<(usize, usize)>,
    /// Temporary GPU buffers (e.g. uncompressed <-> BC texture copies).
    temp_buffers: Vec<TempBuffer>,
    /// List upload allocations (0x4a0) kept alive until this segment finishes on the GPU.
    uploads: Vec<Arc<super::Upload>>,
    /// The wraps and spans its commands name, kept alive while it lives.
    pub(crate) pins: crate::metal::memory::Pins,
    /// `memory::move_epoch()` captured before the first command in this segment
    /// was recorded (0: no commands yet). When unchanged at submission and
    /// `!pins.had_miss`, no title address in `stream` could have moved.
    pub(crate) move_epoch: u64,
}

impl Segment {
    /// Expands any recorded rectangle-list input-layout vertex buffers and fills
    /// any unwrapped buffer-to-texture staging uploads from live title memory
    /// before submission.
    pub(crate) fn expand_rects(&self) {
        for r in &self.rect_expands {
            let in_bytes = r.rects.saturating_mul(3).saturating_mul(r.stride);
            let out_bytes = r.rects.saturating_mul(6).saturating_mul(r.stride);
            if in_bytes == 0 || out_bytes == 0 {
                continue;
            }
            let mut src = vec![0u8; in_bytes];
            if crate::host::read_into(r.src_va as *const u8, &mut src) {
                // SAFETY: `dst_ptr` points to a shared Metal buffer of at least `out_bytes`.
                let dst = unsafe { std::slice::from_raw_parts_mut(r.dst_ptr, out_bytes) };
                crate::primitive::expand_rects(&src, dst, r.stride, &r.elements);
            }
        }
        for u in &self.buffer_uploads {
            if u.len == 0 {
                continue;
            }
            // SAFETY: `dst_ptr` points to a shared Metal buffer of at least `u.len` bytes.
            let dst = unsafe { std::slice::from_raw_parts_mut(u.dst_ptr, u.len) };
            let _ = crate::host::read_into(u.src_va as *const u8, dst);
        }
    }

    /// The title memory [`Segment::finish_downloads`] is to write, `(from,
    /// to)` each.
    pub(crate) fn copies_to(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.buffer_downloads.iter().filter(|d| d.len > 0).map(|d| (d.dst_va as usize, d.dst_va as usize + d.len))
    }

    /// A segment that only copies `bytes` to title address `to`.
    #[cfg(test)]
    pub(crate) fn copying(to: usize, bytes: &'static [u8]) -> Segment {
        Segment {
            buffer_downloads: vec![BufferDownload { dst_va: to as u64, src_ptr: bytes.as_ptr(), len: bytes.len(), handle: 0 }],
            ..Segment::default()
        }
    }

    /// Copies any unwrapped texture-to-buffer staging downloads back into title
    /// memory once the GPU has finished running this segment, and notifies
    /// `crate::watch` of any GPU writes into title memory.
    pub(crate) fn finish_downloads(&self) {
        if let Some(read) = &self.mask_read {
            read.finished.store(true, Ordering::Release);
        }
        for d in &self.buffer_downloads {
            if d.len > 0 {
                crate::crash_trail::note(crate::crash_trail::Kind::BackBuffer, d.dst_va, d.len as u64, 0, 0);
                let _writing = crate::watch::writing(d.dst_va as usize, d.len);
                crate::host::copy_mapped(d.dst_va as *mut u8, d.src_ptr, d.len, true);
            }
        }
        for &(at, len) in &self.gpu_writes {
            crate::crash_trail::note(crate::crash_trail::Kind::GpuWritten, at as u64, len as u64, 0, 0);
            crate::watch::notify_written(at, len);
        }
    }

    /// mac: the title memory its copies and fills write, for the crash trail,
    /// as submission `token` takes it.
    pub(crate) fn trail_writes(&self, token: u64) {
        for &(at, len) in &self.gpu_writes {
            crate::crash_trail::note(crate::crash_trail::Kind::GpuWrite, at as u64, len as u64, 0, token);
        }
    }
}

/// Root views a stage's argument bytes hold ([`Recording::arguments`]):
/// resolved again at submission (`metal::stream::Stream::fix_bytes`).
type ArgFixes = Vec<crate::metal::stream::ArgFix>;

// SAFETY: the stream's words and bytes are plain memory; textures are shared.
unsafe impl Send for Segment {}
// SAFETY: as above.
unsafe impl Sync for Segment {}

/// A root argument the title set.
#[derive(Clone, Debug, Default)]
enum Root {
    #[default]
    None,
    Table(u64),
    Constants(Vec<u32>),
    View(u64),
}

/// The open render pass: its colour and depth records, and size for targetless passes.
#[derive(Clone, Copy, PartialEq)]
struct PassKey {
    colors: [Option<(usize, [u32; 7])>; 8],
    depth: Option<(usize, [u32; 7])>,
    no_target_size: (u32, u32),
}

use crate::metal::clear_stats::Why as ClearWhy;

/// A full-target `ClearRenderTargetView` / `ClearDepthStencilView` deferred so
/// the next `pass()` targeting the same subresource can merge it into
/// `MTLLoadActionClear` instead of opening an empty store+reload render pass.
struct PendingClear {
    resource: This,
    a: Attachment,
    tex: Arc<MetalTexture>,
    size: (u32, u32),
    slice_count: u32,
    view_format: u64,
    depth: bool,
    flags: u32,
    color: [f32; 4],
    dval: f32,
    sval: u8,
    /// A barrier of the title's was recorded since.
    barrier: bool,
    /// Kept past a pass that does not draw to its target ([`clear_past_pass`]).
    past_pass: bool,
    /// Where the target starts and ends in title memory (only with
    /// [`clear_past_pass`]; else nowhere).
    memory: (usize, usize),
}

/// What a pass draws to of a texture: the level, the first slice, the
/// slices, and where the texture starts and ends in title memory.
type Drawn = (Arc<MetalTexture>, u16, u16, u32, (usize, usize));

/// Whether two stretches of memory, from a start to an end, share a byte.
fn share(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

impl PendingClear {
    /// Whether it clears any of these `slices` slices of `t` from `slice`.
    fn meets(&self, t: &Arc<MetalTexture>, level: u16, slice: u16, slices: u32) -> bool {
        let (from, own) = (u32::from(slice), u32::from(self.a.slice));
        level == self.a.level && from < own + self.slice_count && own < from + slices && t.same_target(&self.tex)
    }

    /// Whether the clear may wait past a pass that draws to `drawn`
    /// ([`clear_past_pass`]): no barrier since, and nothing of what it clears
    /// among what the pass draws to, nor in its memory.
    fn may_wait_past(&self, drawn: &[Drawn]) -> bool {
        !self.barrier
            && drawn.iter().all(|(t, level, slice, slices, memory)| {
                if Arc::ptr_eq(t, &self.tex) { !self.meets(t, *level, *slice, *slices) } else { !share(*memory, self.memory) }
            })
    }
}

// SAFETY: `resource` is only used for pointer identity comparison, never dereferenced.
unsafe impl Send for PendingClear {}

/// One list's recording.
#[derive(Default)]
pub(crate) struct Recording {
    /// Segments closed before the current one (cut at waits), in order.
    done: Vec<Arc<Segment>>,
    current: Segment,
    /// The root views the last [`Recording::arguments`] put in its bytes.
    arg_fixes: ArgFixes,
    pipeline: usize,
    // Inverted so a fresh list (all zeroes) draws every pixel.
    lod_excluded: u32,
    /// Graphics (0) and compute (1) root arguments.
    roots: [Vec<Root>; 2],
    /// The view and sampler heaps.
    heaps: [usize; 2],
    /// Cached `(start, end, step, twin)` for bound `[view, sampler]` heaps.
    heap_spans: [Option<(u64, u64, u64, &'static crate::descriptor::metal::MetalHeap)>; 2],
    /// Reusable scratch buffers for `arguments_into` (avoiding per-draw/dispatch Vec allocs).
    arg_buf: Vec<u8>,
    stage_args: Vec<(RenderStage, Vec<u8>, ArgFixes)>,
    colors: Vec<Option<RtvRecord>>,
    depth: Option<RtvRecord>,
    viewports: Vec<[f32; 6]>,
    pass_layers: u32,
    /// mac (`VICTORY_WIRE_OVERLAY`, `crate::metal::wire_overlay`): its draws of overhead wires, drawn again when it ends.
    pass_wires: Vec<crate::metal::wire_overlay::Capture>,
    scissors: Vec<[u32; 4]>,
    topology: u32,
    blend: [f32; 4],
    stencil: u32,
    index: Option<(u64, u32, u32)>,
    pass: Option<PassKey>,
    /// Thread counts of the dispatch being bound (`DispatchX` counted in threads).
    thread_counts: [u32; 3],
    /// The title's vertex buffers by slot (pipelines with input layouts).
    vertex: [Option<VertexView>; 16],
    /// Depth/stencil textures used in the current segment (keyed by `Arc::as_ptr`).
    twin_uses: std::collections::HashMap<usize, TwinUse>,
    /// Depth/stencil table descriptors discovered in `arguments()` for the current call.
    pending_twin_uses: Vec<(Arc<MetalTexture>, bool)>,
    /// mac (`VICTORY_MIRROR_PUT_OFF=1`): slots were put off since the last
    /// Close, which then tries to make them ([`close`]).
    put_off_any: bool,
    /// `VICTORY_TEXTURE_BACK` textures written in the current segment, downloaded on segment close.
    texback_targets: Vec<crate::texback::MetalTarget>,
    /// Deferred full-target RTV/DSV clears merged into the next matching render pass.
    pending_clears: Vec<PendingClear>,
    /// Render state already emitted in the open pass (reset when a pass opens/ends).
    pass_rpipe: Option<(Handle, Handle)>,
    pass_raster: Option<(u64, u64, u64, [u32; 3], u64)>,
    pass_vp_dirty: bool,
    pass_sc_dirty: bool,
    pass_blend_dirty: bool,
    pass_sref_dirty: bool,
    /// Bitmask of vertex buffer slots already emitted in the open render pass.
    pass_vb_valid: u32,
    /// Epoch-validated per-segment wrap & root-view translation caches (cleared
    /// on segment close or `move_epoch` change so every hit is already pinned
    /// in `self.current.pins`).
    cache_epoch: u64,
    wrap_cache: [Option<(u64, u64, crate::metal::memory::Place)>; 8],
    wrap_cache_next: usize,
    root_cache: [Option<(u64, crate::metal::memory::Place)>; 16],
    root_cache_next: usize,
    /// `VICTORY_METAL_WAVE_DRY_RUN=1` (log only): the compute waves a planner
    /// would form ([`Recording::wave_dry_dispatch`]).
    wave_dry: crate::metal::barrier_stats::DryRun,
    /// mac (`VICTORY_ARGS_PLAN`, [`plan`]): how this list makes its arguments, taken at its start; the
    /// calls it made by the plan; and, kept between calls, the slots of the view heap and of the sampler
    /// heap a call found changed and the places of a call's root views.
    plan_now: plan::Now,
    planned: u32,
    plan_changed: [Vec<(u32, u64)>; 2],
    plan_places: Vec<(u64, Option<crate::metal::memory::Place>)>,
    /// mac (`VICTORY_METAL_CLEAR_PAST_BARRIER=1`): a barrier with no
    /// resource is owed. The clears pending were recorded before it and are
    /// not emitted yet; nothing was recorded since. The next pass takes
    /// those of its targets as its load action and the barrier goes before
    /// it; any other work emits them, then the barrier, as without the
    /// switch ([`Recording::settle_owed`]).
    clears_owed: bool,
    /// mac (`VICTORY_METAL_CLEAR_PAST_PASS=1`): whether this list's clears
    /// wait past other passes, the same from its first command to its last
    /// ([`Recording::clears_past_passes`]).
    past_pass: Option<bool>,
    /// mac (`VICTORY_METAL_RECT_VERTEX=1`): whether this list's rectangle lists
    /// are drawn by their vertex programs ([`Recording::rects_by_vertices`]),
    /// and whether the draw being bound is.
    rect_vertex: Option<bool>,
    lean_pulls: Option<bool>,
    rect_draw: bool,
    /// Tests: the switch for this recording alone.
    #[cfg(test)]
    past_barrier_test: Option<bool>,
}

/// mac: `VICTORY_METAL_CLEAR_PAST_BARRIER=1` (off by default; R2 of the
/// 16 December GPU plan): a barrier with no resource no longer flushes the
/// deferred full-target clears into passes of their own. They wait for the
/// next render pass, which takes those of its targets as its load action
/// (the barrier is recorded before it); any other work first.
///
/// Why the order holds: nothing is recorded between the clears and the
/// barrier they cross (the barrier is owed, [`Recording::clears_owed`]).
/// A pass that draws to a cleared target clears it at its load, after the
/// barrier, as a clear recorded after the barrier would. The clears it
/// does not take are emitted before the barrier, then the barrier, then
/// the pass. A dispatch, copy, unordered clear, sync, wait or the close
/// (all end the open pass first: [`Recording::end_pass`]) emit them all and
/// then the barrier: what the call without the switch records, one step
/// later. A barrier with resources does the same first; another barrier
/// with none keeps them. A barrier that syncs a depth twin flushes them as
/// before, and so does a barrier that names a cleared resource (for it).
fn clear_past_barrier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_CLEAR_PAST_BARRIER");
        if on {
            tracing::info!(
                "VICTORY_METAL_CLEAR_PAST_BARRIER=1: a barrier with no resource keeps deferred clears for their pass \
                 (\"metal clear flushes\" with VICTORY_METAL_GPU_TIMES: kept past a barrier, past_barrier)"
            );
        }
        on
    })
}

/// How `VICTORY_METAL_CLEAR_PAST_PASS` is set ([`clear_past_pass`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PastPass {
    Off,
    On,
    /// On in every other [`HALF_FRAMES`] frames (`VICTORY_METAL_AB=clearpass`).
    Halves,
}

/// Frames a half of a run with `VICTORY_METAL_AB=clearpass` lasts at a time,
/// and whether a frame is of half B, the one with the switch.
use crate::frame::{HALF_FRAMES, half_b};

/// Whether the halves of this run differ by `VICTORY_METAL_RECT_VERTEX`
/// (`VICTORY_METAL_AB=rects`).
fn rect_halves() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("VICTORY_METAL_AB").is_ok_and(|ab| ab.trim() == "rects");
        if asked && !crate::mac_switches::rect_vertex() {
            tracing::warn!("VICTORY_METAL_AB=rects does nothing: its switch (VICTORY_METAL_RECT_VERTEX=1) is off");
        }
        asked && crate::mac_switches::rect_vertex()
    })
}

/// Whether the halves of this run differ by [`clear_past_pass`].
pub(crate) fn clear_halves() -> bool {
    clear_past_pass() == PastPass::Halves
}

/// Of the frames from `from` up to `to`, those of halves A and B.
pub(crate) fn frames_by_half(from: u64, to: u64) -> [u64; 2] {
    let b = |frame: u64| frame / (2 * HALF_FRAMES) * HALF_FRAMES + (frame % (2 * HALF_FRAMES)).saturating_sub(HALF_FRAMES);
    let in_b = b(to).saturating_sub(b(from));
    [to.saturating_sub(from) - in_b, in_b]
}

/// The setting for the switch and `VICTORY_METAL_AB`.
fn past_pass_rule(on: bool, ab: Option<&str>) -> PastPass {
    match (on, ab.map(str::trim)) {
        (false, _) => PastPass::Off,
        (true, Some("clearpass")) => PastPass::Halves,
        (true, _) => PastPass::On,
    }
}

/// mac: `VICTORY_METAL_CLEAR_PAST_PASS=1` (off by default; T2 of the
/// 16 December tile review): a pass that does not draw to a cleared target
/// no longer flushes its deferred clear into a pass of its own, if no
/// barrier was recorded since the clear. It waits on for its own pass.
///
/// Why the order holds: without a barrier the target is still in the state
/// of one, so that nothing but a pass drawing to it may touch it, and that
/// pass takes the clear as its load action; the pass between and the clear
/// do not depend on each other. A pass that draws to any of what it clears,
/// or to another texture in its memory, flushes it as before, and so does
/// all other work. Two clears of some of the same slices do not wait either:
/// their order would be lost to the pass that takes one of them. A title that reads a target with no barrier (no D3D12
/// program may) would read what it held before the clear.
///
/// With `VICTORY_METAL_AB=clearpass` a list has it or not by the frame its
/// recording began in ([`HALF_FRAMES`]), and its passes say which half they
/// are of for the bridge's "ab clearpass" line
/// (`crate::metal::stream::Stream::PASS_HALF_B_BIT`).
fn clear_past_pass() -> PastPass {
    static HOW: std::sync::OnceLock<PastPass> = std::sync::OnceLock::new();
    *HOW.get_or_init(|| {
        let ab = std::env::var("VICTORY_METAL_AB").ok();
        let how = past_pass_rule(crate::switch::on("VICTORY_METAL_CLEAR_PAST_PASS"), ab.as_deref());
        if how != PastPass::Off {
            tracing::info!(
                ?how,
                "VICTORY_METAL_CLEAR_PAST_PASS=1: a deferred clear with no barrier since waits past passes to other targets \
                 (\"metal clear flushes\" with VICTORY_METAL_GPU_TIMES: other_pass, kept past another pass)"
            );
        } else if ab.is_some_and(|ab| ab.trim() == "clearpass") {
            tracing::warn!("VICTORY_METAL_AB=clearpass does nothing: its switch (VICTORY_METAL_CLEAR_PAST_PASS=1) is off");
        }
        how
    })
}

/// mac (`VICTORY_METAL_BLEND_ONES=1`, off by default): a new or reset list's
/// blend factor is ones, as D3D12's, until the title sets one; without it,
/// zeros (`derive(Default)`). From the WinMac port's #234 (GPL-3.0).
fn blend_ones() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_METAL_BLEND_ONES");
        if on {
            tracing::info!("VICTORY_METAL_BLEND_ONES=1: a list's blend factor is ones until the title sets one");
        }
        on
    })
}

/// The blend factor a new or reset list starts with ([`blend_ones`]).
fn first_blend(ones: bool) -> [f32; 4] {
    if ones { [1.0; 4] } else { [0.0; 4] }
}

impl Recording {
    /// A new or reset list's recording: `Default`, but for the blend factor
    /// with `VICTORY_METAL_BLEND_ONES=1`.
    fn new_list() -> Recording {
        Recording { blend: first_blend(blend_ones()), plan_now: plan::now(), ..Recording::default() }
    }

    pub(super) fn with_pipeline(pipeline: This) -> Recording {
        Recording { pipeline: pipeline as usize, ..Self::new_list() }
    }
}

#[cfg(test)]
pub(super) fn recorded_pipeline(this: This) -> usize {
    let mut pipeline = 0;
    with_state(this, |r| pipeline = r.pipeline);
    pipeline
}

/// Root views by what went wrong (no wrap holds the address, its wrap ends
/// before the view's range does, a null view), and the shaders of the
/// first few: what the GPU would fault on (a root view has no bounds).
static ROOT_VIEW_MISSES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn root_view_note(hash: &str, why: usize, address: u64, len: u64, left: u64) {
    if ROOT_VIEW_MISSES[why].fetch_add(1, Ordering::Relaxed) < 8 {
        let what = ["no wrap holds it", "its wrap ends first", "null"][why];
        tracing::warn!(hash, address = format_args!("{address:#x}"), len, left, "metal: a root view {what}");
    }
}

/// Runs `f` with list `this`'s recording for state-only methods (never calls
/// `memory::translate`, so skips `collecting_into` and timing overhead).
#[inline]
fn with_state(this: This, f: impl FnOnce(&mut Recording)) {
    // SAFETY: called from the list's own methods.
    let list = unsafe { &*this.cast::<List>() };
    let mut r = list.metal.lock().unwrap_or_else(|e| e.into_inner());
    let r = r.get_or_insert_with(Recording::new_list);
    r.mark_half();
    f(&mut *r);
}

/// Runs `f` with list `this`'s recording for command methods that may resolve
/// title memory, pinning wraps directly into the current segment's `Pins`.
fn with(this: This, f: impl FnOnce(&mut Recording)) {
    // SAFETY: called from the list's own methods.
    let list = unsafe { &*this.cast::<List>() };
    let mut r = list.metal.lock().unwrap_or_else(|e| e.into_inner());
    let r = r.get_or_insert_with(Recording::new_list);
    r.mark_half();
    let epoch = crate::metal::memory::move_epoch();
    if r.current.move_epoch == 0 {
        r.current.move_epoch = epoch;
        r.cache_epoch = epoch;
    } else if r.cache_epoch != epoch {
        r.wrap_cache = [None; 8];
        r.root_cache = [None; 16];
        r.cache_epoch = epoch;
    }
    // Pin directly into `r.current.pins` so wraps already pinned by this
    // segment never touch `PIN_STATE` again.
    let mut pins = std::mem::take(&mut r.current.pins);
    crate::metal::memory::collecting_into(&mut pins, || f(&mut *r));
    r.current.pins = pins;
}

/// The list's segments to submit: those it closed, in order.
pub(crate) fn segments(this: This) -> Vec<Arc<Segment>> {
    // SAFETY: the queue passes lists the title submits.
    let list = unsafe { &*this.cast::<List>() };
    let r = list.metal.lock().unwrap_or_else(|e| e.into_inner());
    r.as_ref().map(|r| r.done.clone()).unwrap_or_default()
}

/// mac (`VICTORY_METAL_UPSCALER=metalfx`): an upscaling the title asks of
/// its upscaler, to be run by the library's own in its place: the title's
/// textures (`exposure` null: none) and the constants the library reads
/// (20 dwords: render width and height, output width and height, jitter x
/// and y, motion-vector scale x and y as float bits, flags (1 HDR, 2 depth
/// inverted, 4 exposure found by the upscaler, 8 reset, 16 motion vectors of
/// the output's size), pre-exposure and sharpening as float bits, the
/// context's number, the largest render and output sizes; then, for what
/// follows the upscaler, the camera's near and far planes, its vertical
/// field of view and the frame's time in milliseconds as float bits, as the
/// title gives them).
pub(crate) struct Upscale {
    pub(crate) color: This,
    pub(crate) depth: This,
    pub(crate) motion: This,
    pub(crate) exposure: This,
    pub(crate) output: This,
    pub(crate) constants: [u32; 20],
}

/// Records `asked` in list `this` where it stands. Gives each texture's
/// Metal format, width and height (colour, depth, motion vectors, exposure,
/// output; zeros for none), or why the picture could not be written.
pub(crate) fn upscale(this: This, asked: &Upscale) -> Result<[[u64; 3]; 5], &'static str> {
    if this.is_null() {
        return Err("the upscaling names no list");
    }
    if crate::metal::metal().is_none() {
        return Err("there is no Metal backend");
    }
    let mut done = Err("the list has no recording");
    with(this, |r| done = r.upscale(asked));
    done
}

// The overlay shader reads a depth2d<float>. A colour texture holding
// linear depth is usable for a copy, but cannot be bound as depth2d.
fn wire_depth_readable(kind: u64, pixel: u64, usage: u64) -> bool {
    kind == crate::metal::texture::kind::TWO && usage & 1 != 0 && format::has_depth(pixel)
}

impl Recording {
    fn upscale(&mut self, asked: &Upscale) -> Result<[[u64; 3]; 5], &'static str> {
        let result = self.record_upscale(asked);
        if result.is_err() {
            // An earlier upscale may already have supplied inputs for this
            // present. Invalidate them without touching the open encoder,
            // emitting an overlay or attaching the rejected resources.
            self.pass_wires.clear();
            crate::metal::wire_overlay::missing_upscale();
            self.current.stream.missing_upscale(crate::metal::wire_overlay::on());
        }
        result
    }

    fn record_upscale(&mut self, asked: &Upscale) -> Result<[[u64; 3]; 5], &'static str> {
        use crate::metal::texture::{DEPTH, kind, texture};
        let given = [asked.color, asked.depth, asked.motion, asked.exposure, asked.output];
        let missing = [
            "its colour is no Metal texture",
            "its depth is no Metal texture",
            "its motion vectors are no Metal texture",
            "its exposure is no Metal texture",
            "its output is no Metal texture",
        ];
        let mut textures: [Option<Arc<MetalTexture>>; 5] = Default::default();
        let mut handles = [0; 5];
        let mut wire_depth = 0;
        let mut said = [[0u64; 3]; 5];
        for (i, &resource) in given.iter().enumerate() {
            if resource.is_null() {
                if i == 3 {
                    continue;
                }
                return Err(missing[i]);
            }
            let t = texture(resource).ok_or(missing[i])?;
            if t.kind != kind::TWO && t.kind != kind::TWO_ARRAY {
                return Err("one of its textures is not a 2D texture");
            }
            let view = t
                .view((t.format, kind::TWO, 0, 1, 0, 1, 0))
                .filter(|v| v.handle != 0)
                .ok_or("one of its textures has no 2D view of its first level")?;
            if i == 1 && wire_depth_readable(t.kind, t.format, t.usage) {
                // Use the same view the upscaler sees, including after promotion.
                wire_depth = view.resource_id;
            }
            handles[i] = view.handle;
            said[i] = [t.format, u64::from(t.width), u64::from(t.height)];
            textures[i] = Some(t);
        }
        self.flush_pending_clears(ClearWhy::Dispatch);
        self.end_pass();
        // The depth side of a depth texture is the one read, as a shader
        // view's is; the output is written.
        for (i, t) in textures.iter().enumerate() {
            if let Some(t) = t {
                self.use_depth_twin(t, DEPTH, i == 4);
            }
        }
        let bytes: Vec<u8> = asked.constants.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.current.stream.upscale(handles, &bytes);
        // The depth view and upscale constants of this frame are the wire pass reference.
        if let (Some(d), Some(o)) = (&textures[1], &textures[4]) {
            let c = &asked.constants;
            let wires = crate::metal::wire_overlay::Upscale {
                view: crate::metal::wire_overlay::View::from_upscale(c),
                jitter: [f32::from_bits(c[4]), f32::from_bits(c[5])],
                depth_resource_id: wire_depth,
            };
            let fits = o.usage & 3 == 3 && o.samples == 1 && d.samples == 1
                && o.drop == 0 && d.drop == 0
                && [o.width, o.height] == wires.view.output && d.width >= c[0] && d.height >= c[1];
            crate::metal::wire_overlay::over(&mut self.current.stream, handles[4], o.format, fits, &wires);
        }
        self.current.keep.extend(textures.into_iter().flatten());
        Ok(said)
    }
}

impl Recording {
    fn reset_pass_state(&mut self) {
        self.pass_rpipe = None;
        self.pass_raster = None;
        self.pass_vp_dirty = true;
        self.pass_sc_dirty = true;
        self.pass_blend_dirty = true;
        self.pass_sref_dirty = true;
        self.pass_vb_valid = 0;
    }

    fn translate_cached(&mut self, va: u64, len: u64) -> Option<crate::metal::memory::Place> {
        if va != 0
            && let Some(end_need) = va.checked_add(len.max(1))
        {
            for entry in &self.wrap_cache {
                if let Some((start, end, base)) = *entry
                    && va >= start
                    && end_need <= end
                {
                    let d = va - start;
                    return Some(crate::metal::memory::Place {
                        handle: base.handle,
                        offset: base.offset + d,
                        wrap_offset: d,
                        gpu: base.gpu + d,
                        left: (end - va) as usize,
                        id: base.id,
                        wrap_id: base.wrap_id,
                    });
                }
            }
        }
        let (p, is_single) = crate::metal::memory::translate_checked(va, len)?;
        if is_single && va != 0 && (p.left as u64) >= len && p.offset >= p.wrap_offset && p.gpu >= p.wrap_offset {
            let start = va - p.wrap_offset;
            let end = va + p.left as u64;
            let base = crate::metal::memory::Place {
                handle: p.handle,
                offset: p.offset - p.wrap_offset,
                wrap_offset: 0,
                gpu: p.gpu - p.wrap_offset,
                left: (end - start) as usize,
                id: p.id,
                wrap_id: p.wrap_id,
            };
            let slot = self.wrap_cache_next & 7;
            self.wrap_cache[slot] = Some((start, end, base));
            self.wrap_cache_next = self.wrap_cache_next.wrapping_add(1);
        }
        Some(p)
    }

    fn translate_root_view_cached(&mut self, va: u64) -> Option<crate::metal::memory::Place> {
        if va == 0 {
            return None;
        }
        for entry in &self.root_cache {
            if let Some((cached_va, place)) = *entry
                && cached_va == va
            {
                return Some(place);
            }
        }
        let p = crate::metal::memory::translate_root_view(va)?;
        let slot = self.root_cache_next & 15;
        self.root_cache[slot] = Some((va, p));
        self.root_cache_next = self.root_cache_next.wrapping_add(1);
        Some(p)
    }

    /// A barrier the title records: `global` (for no resource, or one that
    /// must be: aliasing, a depth twin sync), `need` (else for the resources
    /// `touched`), `syncs` (depth twins to bring up to date after it).
    fn barrier_recorded(
        &mut self,
        global_barrier: bool,
        need_barrier: bool,
        touched: &[This],
        syncs: Vec<(Arc<MetalTexture>, bool)>,
    ) {
        for c in &mut self.pending_clears {
            c.barrier = true;
        }
        if global_barrier && syncs.is_empty() && !self.pending_clears.is_empty() && self.clears_past_barriers() {
            // VICTORY_METAL_CLEAR_PAST_BARRIER: those of resources it names
            // as before; the others wait for their pass, the barrier owed.
            for &res in touched {
                self.flush_clears_for(res, ClearWhy::ResourceBarrier);
            }
            self.end_pass_only();
            if !self.pending_clears.is_empty() {
                if !self.clears_owed {
                    crate::metal::clear_stats::kept(self.pending_clears.len() as u64);
                }
                self.clears_owed = true;
                return;
            }
        }
        if !global_barrier {
            self.settle_owed();
        }
        if global_barrier {
            self.flush_pending_clears(ClearWhy::GlobalBarrier);
            self.end_pass();
        } else {
            let hits_target = self.pass.is_some()
                && touched.iter().any(|&res| {
                    let direct = self.colors.iter().flatten().any(|c| c.resource == res)
                        || self.depth.is_some_and(|d| d.resource == res);
                    if direct {
                        return true;
                    }
                    let Some(th) = crate::metal::texture::texture(res).map(|t| t.handle) else {
                        return false;
                    };
                    self.colors
                        .iter()
                        .flatten()
                        .any(|c| crate::metal::texture::texture(c.resource).is_some_and(|t| t.handle == th))
                        || self.depth.is_some_and(|d| {
                            crate::metal::texture::texture(d.resource).is_some_and(|t| t.handle == th)
                        })
                });
            for &res in touched {
                self.flush_clears_for(res, ClearWhy::ResourceBarrier);
            }
            if hits_target {
                self.end_pass();
            }
        }
        if need_barrier {
            self.current.stream.barrier();
        }
        for (t, to_depth) in syncs {
            let side = if to_depth { crate::metal::texture::DEPTH } else { crate::metal::texture::TWIN };
            self.use_depth_twin(&t, side, !to_depth);
        }
    }

    /// The title's clear of render target view `record` to `colour`, of
    /// `rects` (none: all of it). A full clear waits for the next render
    /// pass ([`Recording::pending_clears`]).
    fn clear_target(&mut self, record: &RtvRecord, colour: [f32; 4], rects: &[super::Rect]) {
        self.end_pass();
        if let Some((a, t, size, slice_count, view_format)) = attachment(record, false) {
            // mac (`VICTORY_METAL_R8_ATOMICS`): what the title's 8 bits would hold.
            let colour = if t.wide_r8() { crate::metal::wide_r8::clear_colour(colour) } else { colour };
            let full_clear = rects.is_empty()
                || (rects.len() == 1
                    && rects[0].left <= 0
                    && rects[0].top <= 0
                    && rects[0].right >= size.0 as i32
                    && rects[0].bottom >= size.1 as i32);
            let first = a.slice;
            // An integer clear a load action's colour does not carry (R32_UINT cleared to +inf, which D3D
            // saturates to all ones) is written as integers, as a clear of rectangles is.
            let int_kind = if int_clears() { int_kind(view_format) } else { 0 };
            let inexact = int_kind != 0 && colour.iter().any(|c| !(c.abs() < 16_777_216.0));
            if inexact && !said_int_clear() {
                tracing::info!(view_format, ?colour, full_clear, "VICTORY_METAL_INT_CLEARS=1: an integer target is cleared past a float's integers");
            }
            let whole = [super::Rect { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 }];
            let (rects, full_clear) = if full_clear && inexact { (&whole[..], false) } else { (rects, full_clear) };
            // mac: a target made without shader write is promoted for it
            // (`VICTORY_METAL_RT_LAZY_USAGE`).
            let t = if !full_clear && format::shader_writable(view_format) {
                crate::metal::texture::with_shader_write(t)
            } else {
                t
            };
            if !full_clear && format::shader_writable(view_format) && t.usage & 2 != 0 {
                self.flush_clears_for(record.resource, ClearWhy::PartialClear);
                let kind = if slice_count > 1 && t.kind != crate::metal::texture::kind::THREE {
                    crate::metal::texture::kind::TWO_ARRAY
                } else if t.kind == crate::metal::texture::kind::THREE {
                    crate::metal::texture::kind::THREE
                } else {
                    crate::metal::texture::kind::TWO
                };
                let (v_slice, v_slices) = if kind == crate::metal::texture::kind::THREE { (0, 1) } else { (u32::from(first), slice_count) };
                if let Some(v) = t.view((view_format, kind, u32::from(a.level), 1, v_slice, v_slices, 0)) {
                    let vals = clear_words(colour, int_kind);
                    let base = clear_texture_mode(kind, u32::from(first), int_kind);
                    for rc in rects {
                        let x0 = rc.left.max(0) as u32;
                        let y0 = rc.top.max(0) as u32;
                        let x1 = (rc.right.max(0) as u32).min(size.0);
                        let y1 = (rc.bottom.max(0) as u32).min(size.1);
                        if x1 > x0 && y1 > y0 {
                            self.current.stream.clear_uav(
                                base,
                                v.handle,
                                u64::from(x0) | (u64::from(y0) << 32),
                                u64::from(x1 - x0) | (u64::from(y1 - y0) << 32),
                                u64::from(slice_count),
                                vals,
                            );
                        }
                    }
                    self.current.keep.push(t);
                    return;
                }
            }
            self.flush_kept_beside(record.resource, &a, &t, slice_count);
            let memory = self.clear_memory(record.resource);
            // Defer full-target clear so the next render pass can merge it into MTLLoadActionClear.
            self.pending_clears.retain(|c| {
                !(!c.depth && c.a.texture == a.texture && c.a.level == a.level && c.a.slice == a.slice && c.slice_count == slice_count)
            });
            self.pending_clears.push(PendingClear {
                resource: record.resource,
                a,
                tex: t,
                size,
                slice_count,
                view_format,
                depth: false,
                flags: 0,
                color: colour,
                dval: 1.0,
                sval: 0,
                barrier: false,
                past_pass: false,
                memory,
            });
        }
    }

    /// Ends the open pass, if any; first the barrier owed and the clears
    /// before it ([`Recording::settle_owed`]).
    fn end_pass(&mut self) {
        self.settle_owed();
        self.end_pass_only();
    }

    /// `VICTORY_METAL_CLEAR_PAST_BARRIER=1`: whether a barrier with no
    /// resource keeps the clears pending.
    fn clears_past_barriers(&self) -> bool {
        #[cfg(test)]
        if let Some(on) = self.past_barrier_test {
            return on;
        }
        clear_past_barrier()
    }

    /// `VICTORY_METAL_CLEAR_PAST_PASS=1`: whether this list's clears wait
    /// past passes to other targets. Decided once a list: by the frame now,
    /// where the halves of a run differ by it.
    fn clears_past_passes(&mut self) -> bool {
        *self.past_pass.get_or_insert_with(|| match clear_past_pass() {
            PastPass::Off => false,
            PastPass::On => true,
            PastPass::Halves => half_b(crate::frame::current()),
        })
    }

    /// Where title texture `resource` is in title memory, for what its clears
    /// wait past; nowhere without [`clear_past_pass`].
    fn clear_memory(&mut self, resource: This) -> (usize, usize) {
        if self.clears_past_passes() { crate::resource::texture_span(resource).unwrap_or((0, 0)) } else { (0, 0) }
    }

    /// The half of the run this list is of, for what is counted by halves
    /// (without `VICTORY_METAL_AB=clearpass`: A without the switch, B with).
    fn half(&mut self) -> usize {
        usize::from(self.clears_past_passes())
    }

    /// `VICTORY_METAL_RECT_VERTEX=1`: whether this list's rectangle lists are
    /// drawn by their vertex programs. Decided once a list, with
    /// `VICTORY_METAL_AB=rects` by the frame now.
    fn rects_by_vertices(&mut self) -> bool {
        *self
            .rect_vertex
            .get_or_insert_with(|| crate::mac_switches::rect_vertex() && (!rect_halves() || half_b(crate::frame::current())))
    }

    /// `VICTORY_METAL_PULL_LEAN` with `VICTORY_METAL_AB=lean`: whether this
    /// list's pulled draws take the lean variants. Decided once a list, by
    /// the frame now, as [`Recording::rects_by_vertices`]: a draw's compute
    /// form, vertex and render pipeline are of one variant either way.
    fn lean_pulls(&mut self) -> bool {
        *self.lean_pulls.get_or_insert_with(|| half_b(crate::frame::current()))
    }

    /// With `VICTORY_METAL_AB=clearpass`, `=rects` or `=lean`, has the passes
    /// recorded from here on say their half.
    #[inline]
    fn mark_half(&mut self) {
        if clear_past_pass() == PastPass::Halves {
            let b = self.clears_past_passes();
            self.current.stream.set_half_b(b);
        } else if rect_halves() {
            let b = self.rects_by_vertices();
            self.current.stream.set_half_b(b);
        } else if crate::pipeline::pull_lean_halves() {
            let b = self.lean_pulls();
            self.current.stream.set_half_b(b);
        }
    }

    /// The barrier owed ([`Recording::clears_owed`]): the clears pending,
    /// which were recorded before it, then the barrier.
    fn settle_owed(&mut self) {
        if !std::mem::take(&mut self.clears_owed) {
            return;
        }
        self.end_pass_only();
        let pending = std::mem::take(&mut self.pending_clears);
        if !pending.is_empty() {
            self.emit_clears(pending, ClearWhy::PastBarrier);
        }
        self.current.stream.barrier();
    }

    /// Ends the open pass, if any, and nothing else.
    fn end_pass_only(&mut self) {
        if self.pass.take().is_some() {
            self.current.stream.end_pass();
            if !self.pass_wires.is_empty() {
                let wires = std::mem::take(&mut self.pass_wires);
                crate::metal::wire_overlay::cover(&mut self.current.stream, &wires);
            }
            self.reset_pass_state();
        }
    }

    /// `VICTORY_METAL_WAVE_DRY_RUN=1` (log only, `crate::metal::barrier_stats`;
    /// nothing recorded changes): the buffers and textures a compute dispatch
    /// of `p` reads and writes, given to the dry run of compute waves before
    /// the dispatch is recorded (its arguments are made: the table slots it
    /// reads are current). As the other fork's planner reads them
    /// (`collect_compute_access` there), without its barriers held back for
    /// the resources they name:
    /// - `indirect` (title address, bytes: an indirect dispatch's records
    ///   and count) and root views: read or written at their GPU addresses;
    /// - table ranges of one descriptor: what the slot names now, a buffer
    ///   view by GPU address and bytes, a texture view by its title resource
    ///   (any view of a texture is that texture), a null view nothing;
    /// - table ranges the program indexes, the heap indexed at will, title
    ///   memory through the page table, view marks, and anything not found:
    ///   any buffer or any texture, as it reads or writes them.
    ///
    /// Guessed, for the cautious count alone: a program that binds the page
    /// bitmap writes any buffer (this translator binds it whenever a program
    /// reads title memory, and does not say whether it writes), one with
    /// root views of the host's and none of the title's reads or writes any
    /// buffer, and a null root view is any buffer.
    fn wave_dry_dispatch(&mut self, p: &crate::pipeline::metal::MetalPipeline, indirect: &[(u64, u64)]) {
        use crate::descriptor::metal::SlotResource;
        use crate::metal::barrier_stats::{BUF_R, BUF_W, TEX_R, TEX_W, cause};
        use victory_shader::ResourceType;
        if !crate::metal::barrier_stats::wave_dry() {
            return;
        }
        let gap = self.current.stream.dry_gap();
        let mut acc = std::mem::take(&mut self.wave_dry.scratch);
        acc.clear();
        for &(va, len) in indirect {
            match self.translate_cached(va, len) {
                Some(place) => acc.buf_reads.push((place.gpu, place.gpu.saturating_add(len))),
                None => {
                    acc.unknown[BUF_R] = true;
                    acc.causes |= cause::ADDRESS;
                }
            }
        }
        match p.stages.first().and_then(|(shader, _)| shader.translated()) {
            None => {
                acc.unknown = [true; 4];
                acc.causes |= cause::UNTRANSLATED;
            }
            Some(translated) => {
                let host = &translated.host;
                let host_access = host.heap
                    || host.heap_writes
                    || host.memory
                    || host.memory_writes
                    || host.view_marks
                    || !host.root_uavs.is_empty()
                    || !host.root_srvs.is_empty();
                if translated.used.is_empty() && !host_access {
                    acc.unknown = [true; 4];
                    acc.causes |= cause::NOTHING_NAMED;
                }
                if host.heap {
                    acc.unknown[BUF_R] = true;
                    acc.unknown[TEX_R] = true;
                    acc.causes |= cause::HEAP;
                }
                if host.heap_writes {
                    acc.unknown = [true; 4];
                    acc.causes |= cause::HEAP_WRITES;
                }
                if host.memory {
                    acc.unknown[BUF_R] = true;
                    acc.causes |= cause::MEMORY;
                }
                if host.view_marks {
                    acc.unknown[BUF_R] = true;
                    acc.unknown[BUF_W] = true;
                    acc.causes |= cause::VIEW_MARKS;
                }
                if host.memory_writes {
                    acc.guessed[BUF_R] = true;
                    acc.guessed[BUF_W] = true;
                }
                let (mut root_uav, mut root_srv) = (false, false);
                let mut last_slot: Option<(u8, u64, u64, u64, u64, &'static crate::descriptor::metal::MetalHeap)> = None;
                for u in &translated.used {
                    if matches!(u.kind, ResourceType::Sampler)
                        || matches!(u.root, RootType::ImmediateSampler | RootType::SamplerHeap | RootType::Constants | RootType::ResourceHeap)
                    {
                        continue;
                    }
                    let unordered = matches!(u.kind, ResourceType::Uav);
                    // Of the domain (a texture's descriptor is 8 dwords), read or written.
                    let which = |texture: bool| match (unordered, texture) {
                        (false, false) => BUF_R,
                        (true, false) => BUF_W,
                        (false, true) => TEX_R,
                        (true, true) => TEX_W,
                    };
                    let texture = u.dwords == 8;
                    match u.root {
                        RootType::Descriptor => {
                            root_uav |= unordered;
                            root_srv |= matches!(u.kind, ResourceType::Srv);
                            let address = match self.roots[1].get(usize::from(u.slot)) {
                                Some(Root::View(a)) => *a,
                                _ => 0,
                            };
                            if address == 0 {
                                acc.guessed[which(false)] = true;
                                continue;
                            }
                            // The bytes `arguments_into` gives a root view.
                            let constants = matches!(u.kind, ResourceType::Cbv);
                            let (fallback, cap): (u64, u64) = if constants { (1 << 16, 1 << 16) } else { (1 << 20, 256 << 20) };
                            let len = crate::shadow::buffer_holding(address, 1).map_or(fallback, |(start, len)| (start + len - address).clamp(4, cap));
                            match self.translate_cached(address, len) {
                                Some(place) => {
                                    let range = (place.gpu, place.gpu.saturating_add(len.min(place.left as u64).max(1)));
                                    if unordered { acc.buf_writes.push(range) } else { acc.buf_reads.push(range) }
                                }
                                None => {
                                    acc.unknown[which(false)] = true;
                                    acc.causes |= cause::ADDRESS;
                                }
                            }
                        }
                        RootType::Table if u.stride == 0 => {
                            let resolved = match last_slot {
                                Some((s, handle, start, end, step, twin)) if s == u.slot => Some((handle, start, end, step, twin)),
                                _ => {
                                    let found = self.roots[1].get(usize::from(u.slot)).and_then(|r| {
                                        let Root::Table(handle) = *r else { return None };
                                        self.heap_spans.into_iter().flatten().find(|span| handle >= span.0 && handle < span.1).map(|span| (handle, span.0, span.1, span.2, span.3))
                                    });
                                    if let Some((h, st, en, sp, tw)) = found {
                                        last_slot = Some((u.slot, h, st, en, sp, tw));
                                    }
                                    found
                                }
                            };
                            let slot = resolved.and_then(|(handle, start, end, step, twin)| {
                                let at = handle + u64::from(u.table_offset_dwords) * 4;
                                (at >= start && at < end && step != 0).then(|| twin.slot_resource(((at - start) / step) as u32))
                            });
                            match slot {
                                Some(SlotResource::Null) => {}
                                Some(SlotResource::Buffer(gpu, bytes)) => {
                                    let range = (gpu, gpu.saturating_add(bytes));
                                    if unordered { acc.buf_writes.push(range) } else { acc.buf_reads.push(range) }
                                }
                                Some(SlotResource::Texture(root)) => {
                                    if unordered { acc.tex_writes.push(root) } else { acc.tex_reads.push(root) }
                                }
                                Some(SlotResource::Unknown) | None => {
                                    acc.unknown[which(texture)] = true;
                                    acc.causes |= cause::SLOT;
                                }
                            }
                        }
                        // A range the program indexes: any of its domain
                        // (a descriptor of neither size: of both).
                        RootType::Table => {
                            let buffer = u.dwords == 4 || matches!(u.kind, ResourceType::Cbv);
                            acc.causes |= cause::INDEXED_RANGE;
                            if buffer || !texture {
                                acc.unknown[which(false)] = true;
                            }
                            if texture || !buffer {
                                acc.unknown[which(true)] = true;
                            }
                        }
                        _ => {}
                    }
                }
                if !host.root_uavs.is_empty() && !root_uav {
                    acc.guessed[BUF_R] = true;
                    acc.guessed[BUF_W] = true;
                }
                if !host.root_srvs.is_empty() && !root_srv {
                    acc.guessed[BUF_R] = true;
                }
            }
        }
        self.wave_dry.dispatch(gap, &acc);
        self.wave_dry.scratch = acc;
    }

    /// Closes the current segment (its pass ended, its stream sealed) into
    /// `done`.
    #[cfg_attr(not(test), allow(dead_code))]
    fn close(&mut self) {
        self.close_with(Vec::new());
    }

    fn note_texback(&mut self, resource: This) {
        if !crate::texback::wanted(resource)
            || self.texback_targets.iter().any(|t| t.owner() == resource as usize && t.valid())
        {
            return;
        }
        if let Some(target) = crate::texback::MetalTarget::new(resource) {
            self.texback_targets.push(target);
        }
    }

    /// Flushes `clears` (taken off the pending ones) for `why`. Clears of
    /// one subresource each (not layered, not a 3D texture's planes), of one
    /// size and sample count, go into one render pass: up to eight colour
    /// targets and one depth-stencil target, each cleared by its load
    /// action, in place of a pass per clear. A clear of a subresource its
    /// pass already holds ends that pass and starts the next, so clears of
    /// one target keep their order (those of different targets have none).
    /// The others take passes of their own ([`Self::emit_clear`]), as
    /// before.
    fn emit_clears(&mut self, clears: Vec<PendingClear>, why: ClearWhy) {
        #[derive(Default)]
        struct Group {
            colors: Vec<(Attachment, [f32; 4])>,
            depth: Option<(Attachment, f32)>,
            stencil: Option<(Attachment, u8)>,
            size: (u32, u32),
            samples: u32,
            // Indices into the segment's keep list remain stable as it
            // grows and let us compare both ends of a promotion.
            held: Vec<(usize, u16, u16)>,
        }
        fn close(stream: &mut crate::metal::Stream, g: &mut Group) -> u64 {
            if g.colors.is_empty() && g.depth.is_none() {
                return 0;
            }
            stream.pass(&g.colors, g.depth, g.stencil, g.size, 1, 1);
            stream.end_pass();
            *g = Group::default();
            1
        }
        let (n, mut passes) = (clears.len() as u64, 0u64);
        let (half, past) = (self.half(), clears.iter().filter(|c| c.past_pass).count() as u64);
        // One open pass per size and sample count: clears of different
        // subresources do not depend on each other's order.
        let mut groups: Vec<Group> = Vec::new();
        for c in clears {
            let conflict = |g: &Group| {
                g.held.iter().any(|&(at, level, slice)| c.meets(&self.current.keep[at], level, slice, 1))
            };
            if c.slice_count != 1 {
                // A layered clear must follow older single-slice clears
                // still held by a batch, even through another format view.
                for g in &mut groups {
                    if g.size == c.size && g.samples == c.tex.samples && conflict(g) {
                        passes += close(&mut self.current.stream, g);
                        g.size = c.size;
                        g.samples = c.tex.samples;
                    }
                }
                passes += self.emit_clear(c);
                continue;
            }
            let at = match groups.iter().position(|g| g.size == c.size && g.samples == c.tex.samples) {
                Some(at) => at,
                None => {
                    groups.push(Group { size: c.size, samples: c.tex.samples, ..Group::default() });
                    groups.len() - 1
                }
            };
            let g = &mut groups[at];
            let full = if c.depth { g.depth.is_some() } else { g.colors.len() == 8 };
            if full || conflict(g) {
                passes += close(&mut self.current.stream, g);
                g.size = c.size;
                g.samples = c.tex.samples;
            }
            g.held.push((self.current.keep.len(), c.a.level, c.a.slice));
            if c.depth {
                let d = Attachment { load: if c.flags & 1 != 0 { 1 } else { 0 }, ..c.a };
                let st = Attachment { load: if c.flags & 2 != 0 { 1 } else { 0 }, ..c.a };
                g.depth = Some((d, c.dval));
                g.stencil = format::has_stencil(c.tex.format).then_some((st, c.sval));
            } else {
                g.colors.push((Attachment { load: 1, ..c.a }, c.color));
            }
            self.current.keep.push(c.tex);
        }
        for g in &mut groups {
            passes += close(&mut self.current.stream, g);
        }
        crate::metal::clear_stats::flushed(why, n, passes, half, past);
    }

    /// One clear in passes of its own (a layered target's, or a 3D
    /// texture's planes): how many.
    fn emit_clear(&mut self, c: PendingClear) -> u64 {
        let mut passes = 0;
        let mut a = c.a;
        let first = a.slice;
        let layered = c.slice_count > 1 && c.tex.kind != crate::metal::texture::kind::THREE;
        if c.depth {
            let has_stencil = format::has_stencil(c.tex.format);
            let emit = |stream: &mut crate::metal::Stream, base: Attachment, layers: u32| {
                let d = Attachment { load: if c.flags & 1 != 0 { 1 } else { 0 }, ..base };
                let s = Attachment { load: if c.flags & 2 != 0 { 1 } else { 0 }, ..base };
                stream.pass(&[], Some((d, c.dval)), has_stencil.then_some((s, c.sval)), c.size, 1, layers);
                stream.end_pass();
            };
            if layered && first == 0 {
                emit(&mut self.current.stream, a, c.slice_count);
                passes += 1;
            } else if layered
                && let Some(v) = c.tex.view((c.view_format, c.tex.kind, 0, c.tex.mips, u32::from(first), c.slice_count, 0))
            {
                a.texture = v.handle;
                a.slice = 0;
                emit(&mut self.current.stream, a, c.slice_count);
                passes += 1;
            } else {
                for s in 0..c.slice_count {
                    a.slice = first + s as u16;
                    emit(&mut self.current.stream, a, 1);
                    passes += 1;
                }
            }
        } else {
            a.load = 1;
            if layered && first == 0 {
                self.current.stream.pass(&[(a, c.color)], None, None, c.size, 1, c.slice_count);
                self.current.stream.end_pass();
                passes += 1;
            } else if layered
                && let Some(v) = c.tex.view((c.view_format, c.tex.kind, 0, c.tex.mips, u32::from(first), c.slice_count, 0))
            {
                a.texture = v.handle;
                a.slice = 0;
                self.current.stream.pass(&[(a, c.color)], None, None, c.size, 1, c.slice_count);
                self.current.stream.end_pass();
                passes += 1;
            } else {
                for s in 0..c.slice_count {
                    a.slice = first + s as u16;
                    self.current.stream.pass(&[(a, c.color)], None, None, c.size, 1, 1);
                    self.current.stream.end_pass();
                    passes += 1;
                }
            }
        }
        self.current.keep.push(c.tex);
        passes
    }

    fn flush_pending_clears(&mut self, why: ClearWhy) {
        self.settle_owed();
        if self.pending_clears.is_empty() {
            return;
        }
        self.end_pass();
        let pending = std::mem::take(&mut self.pending_clears);
        self.emit_clears(pending, why);
    }

    /// A different resource of the title can name the very same texture.
    /// Flush clears at that base even on the path that keeps no spans.
    /// With clear_past_pass, include all overlapping memory as before.
    fn flush_clears_for(&mut self, resource: This, why: ClearWhy) {
        if self.pending_clears.is_empty() {
            return;
        }
        if self.clears_past_passes() {
            let memory = self.clear_memory(resource);
            self.flush_clears_where(|c| c.resource == resource || share(c.memory, memory), why);
        } else {
            // Use only the current call's live resource. Pending resource
            // pointers are identities, and their retained Metal texels
            // already tell us their original address. No view lookup.
            let base = crate::resource::texture_memory(resource).map(|(p, _)| p as usize);
            self.flush_clears_where(|c| c.resource == resource || Some(c.tex.memory) == base, why);
        }
    }

    fn flush_clears_where(&mut self, own: impl Fn(&PendingClear) -> bool, why: ClearWhy) {
        if !self.pending_clears.iter().any(&own) {
            return;
        }
        if self.pass.is_some() {
            // (Only a clear kept past the open pass: it would have gone before that.)
            crate::metal::clear_stats::split(self.half());
        }
        self.end_pass();
        if self.pending_clears.is_empty() {
            // The barrier owed took them ([`Recording::settle_owed`]).
            return;
        }
        let pending = std::mem::take(&mut self.pending_clears);
        let (flush, keep): (Vec<_>, Vec<_>) = pending.into_iter().partition(&own);
        self.pending_clears = keep;
        self.emit_clears(flush, why);
    }

    /// Only the newest overlapping clear may be folded into a load
    /// action or merged with another clear. An older exact match could
    /// otherwise cross a later write to some of its slices.
    fn latest_clear(&self, t: &Arc<MetalTexture>, a: &Attachment, slices: u32, depth: bool) -> Option<usize> {
        let i = self.pending_clears.iter().rposition(|c| c.meets(t, a.level, a.slice, slices))?;
        let c = &self.pending_clears[i];
        (c.depth == depth && c.a.texture == a.texture && c.a.slice == a.slice && c.slice_count == slices).then_some(i)
    }

    /// Before a new clear of `slices` slices of `t` at `a`: the clears of
    /// `resource` are flushed if one kept past a pass ([`clear_past_pass`])
    /// clears some of the same slices, but not through the same view of the
    /// same ones (which the new clear replaces), or another texture in some
    /// of its memory (as the target is after a promotion: its clears by its
    /// old handle and its new would go into one pass).
    fn flush_kept_beside(&mut self, resource: This, a: &Attachment, t: &Arc<MetalTexture>, slices: u32) {
        let same = |c: &PendingClear| c.a.texture == a.texture && c.a.slice == a.slice && c.slice_count == slices;
        if !self.pending_clears.iter().any(|c| c.past_pass) {
            return;
        }
        let memory = self.clear_memory(resource);
        let beside = |c: &PendingClear| {
            if Arc::ptr_eq(&c.tex, t) { c.meets(t, a.level, a.slice, slices) && !same(c) } else { share(c.memory, memory) }
        };
        if self.pending_clears.iter().any(|c| c.past_pass && beside(c)) {
            self.flush_clears_for(resource, ClearWhy::PartialClear);
        }
    }

    fn close_with(&mut self, uploads: Vec<Arc<super::Upload>>) {
        self.flush_pending_clears(ClearWhy::Close);
        self.end_pass();
        if !self.texback_targets.is_empty() {
            crate::metal::barrier_stats::other(crate::metal::barrier_stats::Other::Texback, 2);
            self.current.stream.barrier();
            for target in self.texback_targets.drain(..) {
                if let Some((back, tex)) = crate::texback::record_metal(&mut self.current.stream, target) {
                    self.current.texbacks.push(back);
                    self.current.keep.push(tex);
                }
            }
            self.current.stream.barrier();
        }
        self.wrap_cache = [None; 8];
        self.root_cache = [None; 16];
        self.cache_epoch = 0;
        let mut segment = std::mem::take(&mut self.current);
        segment.twin_uses = self.twin_uses.drain().map(|(_, u)| u).collect();
        segment.uploads = uploads;
        segment.stream.sealed();
        self.done.push(Arc::new(segment));
    }

    /// Tracks a use of depth/stencil texture `t` on `side` (`DEPTH` or `TWIN`),
    /// recording an intra-segment sync when an earlier write in this segment
    /// left the other side newer.
    fn use_depth_twin(&mut self, t: &Arc<MetalTexture>, side: u8, writes: bool) {
        use crate::metal::texture::{BOTH, DEPTH};
        if !format::has_depth(t.format) {
            return;
        }
        let key = Arc::as_ptr(t) as usize;
        let copy = match self.twin_uses.entry(key) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(TwinUse { depth: t.clone(), first: side, late: None, last: writes.then_some(side) });
                None
            }
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let u = e.get_mut();
                let current = match u.last {
                    None => u.first == side,
                    Some(newer) => newer == BOTH || newer == side,
                };
                let mut copy = (!current).then_some(side == DEPTH);
                if copy.is_some() && u.last.is_none() {
                    u.late = u.late.or(Some(side));
                    copy = None;
                }
                if copy.is_some() {
                    u.last = Some(BOTH);
                }
                if writes {
                    u.last = Some(side);
                }
                copy
            }
        };
        if let Some(to_depth) = copy {
            if self.clears_past_passes() {
                // (A clear of it that waits was recorded before this use.)
                self.flush_clears_where(|c| Arc::ptr_eq(&c.tex, t), ClearWhy::Copy);
            }
            self.end_pass();
            let complete = t.record_twin_sync(to_depth, &mut self.current.stream);
            self.current.keep.push(t.clone()); // Partial copies can also name views.
            if !complete && !writes
                && let Some(u) = self.twin_uses.get_mut(&key)
                && u.last == Some(BOTH)
            {
                // No new writer. Retry the original direction on the next read.
                u.last = Some(if to_depth { crate::metal::texture::TWIN } else { DEPTH });
            }
        }
    }

    /// Applies depth/stencil descriptor uses collected by `arguments()`.
    fn apply_pending_twin_uses(&mut self) {
        use crate::metal::texture::{DEPTH, TWIN};
        let pending = std::mem::take(&mut self.pending_twin_uses);
        for (t, uav) in pending {
            let side = if uav { TWIN } else { DEPTH };
            self.use_depth_twin(&t, side, uav);
        }
    }

    /// The view and sampler heaps' Metal twins; with no view heap bound,
    /// ours (for title memory).
    #[inline]
    fn heap_handles(&self) -> (Handle, Handle) {
        let views = self.view_twin().map_or(0, |t| t.handle());
        let samplers = self.heap_spans[1]
            .map(|(_, _, _, t)| t.handle())
            .or_else(|| (self.heaps[1] != 0).then(|| crate::descriptor::heap(self.heaps[1] as This).metal().map(|t| t.handle())).flatten())
            .unwrap_or(0);
        (views, samplers)
    }

    /// The bound view heap's Metal twin, else ours.
    #[inline]
    fn view_twin(&self) -> Option<&'static crate::descriptor::metal::MetalHeap> {
        if let Some((_, _, _, t)) = self.heap_spans[0] {
            return Some(t);
        }
        match self.heaps[0] {
            0 => crate::descriptor::metal::own(),
            h => crate::descriptor::heap(h as This).metal(),
        }
    }

    /// The bound heap holding `handle`: its start, and which.
    fn heap_of(&self, handle: u64) -> Option<(u64, usize)> {
        for (i, span) in self.heap_spans.iter().enumerate() {
            if let Some((start, end, _, _)) = *span
                && handle >= start
                && handle < end
            {
                return Some((start, i));
            }
        }
        self.heaps.iter().enumerate().filter(|(_, h)| **h != 0).find_map(|(i, &h)| {
            let heap = crate::descriptor::heap(h as This);
            heap.index(handle).map(|_| (heap.start, i))
        })
    }

    /// Stage `stage`'s root arguments into `out` and `arg_fixes` (cleared and
    /// reused by the caller to avoid per-draw/dispatch heap allocations).
    fn arguments_into(
        &mut self,
        p: &crate::pipeline::metal::MetalPipeline,
        stage: usize,
        compute: bool,
        out: &mut Vec<u8>,
        arg_fixes: &mut ArgFixes,
    ) -> bool {
        // mac (`VICTORY_ARGS_PLAN`, [`plan`]): the list's way, taken at its start.
        if self.plan_now == plan::Now::Plan
            && let Some(ok) = self.arguments_by_plan(p, stage, compute, out, arg_fixes, true)
        {
            self.planned += 1;
            // (Tests compare each call with the usual way's.)
            #[cfg(test)]
            {
                let noted = self.pending_twin_uses.len();
                let (mut usual, mut usual_fixes) = (Vec::new(), ArgFixes::new());
                let usual_ok = self.arguments_as_usual(p, stage, compute, &mut usual, &mut usual_fixes);
                self.pending_twin_uses.truncate(noted);
                self.check_plan(p, stage, compute, (usual_ok, &usual, &usual_fixes));
                assert_eq!((ok, &out[..]), (usual_ok, &usual[..]), "VICTORY_ARGS_PLAN: a call's arguments differ");
            }
            return ok;
        }
        let ok = self.arguments_as_usual(p, stage, compute, out, arg_fixes);
        if self.plan_now == plan::Now::Check {
            self.check_plan(p, stage, compute, (ok, out, arg_fixes));
        }
        ok
    }

    /// [`Recording::arguments_into`] without a plan: the root signature and the stage's bindings walked.
    fn arguments_as_usual(
        &mut self,
        p: &crate::pipeline::metal::MetalPipeline,
        stage: usize,
        compute: bool,
        out: &mut Vec<u8>,
        arg_fixes: &mut ArgFixes,
    ) -> bool {
        use crate::metal::stream::ArgFix;
        out.clear();
        arg_fixes.clear();
        let (shader, visibility) = &p.stages[stage];
        let Some(translated) = shader.translated() else { return false };
        let t = &translated.host;
        let binding = &p.layout.stages[stage];
        let roots_i = usize::from(compute);
        if out.capacity() < 192 {
            out.reserve(192 - out.len());
        }
        let seen = |v: Visibility| v == *visibility || v == Visibility::All;
        for (index, param) in p.layout.root.params.iter().enumerate() {
            // Each stage's container carries `layout.root.for_stage(*visibility)`,
            // so its top-level argument buffer holds only parameters visible to
            // this stage (or all stages), in order from offset 0.
            if !seen(param.visibility) {
                continue;
            }
            let index = index as u32;
            match param.kind {
                ParamKind::Constants { dwords } => {
                    let base = out.len();
                    let n = dwords as usize;
                    let mut values_stack = [0u32; 64];
                    let mut values_heap = Vec::new();
                    let values: &mut [u32] = if n <= values_stack.len() {
                        &mut values_stack[..n]
                    } else {
                        values_heap.resize(n, 0);
                        &mut values_heap
                    };
                    if binding.user_data.is_some_and(|(at, _)| at == index) {
                        let mut rp_stack = [(0u64, None); 16];
                        let mut rp_len = 0usize;
                        let mut rp_heap: Vec<(u64, Option<crate::metal::memory::Place>)> = Vec::new();
                        for u in &t.user_data {
                            let root_addr = if u.root == RootType::Descriptor
                                && matches!(
                                    u.dword,
                                    victory_shader::emit::ROOT_SRV_VIEW
                                        | victory_shader::emit::ROOT_UAV_VIEW
                                        | victory_shader::emit::ROOT_VIEW_OFFSET
                                )
                                && let Some(Root::View(address)) = self.roots[roots_i].get(usize::from(u.slot))
                                && *address != 0
                            {
                                Some(*address)
                            } else {
                                None
                            };
                            let cached_place = if let Some(address) = root_addr {
                                if let Some(&(_, p)) = rp_stack[..rp_len]
                                    .iter()
                                    .chain(rp_heap.iter())
                                    .find(|&&(a, _)| a == address)
                                {
                                    Some(p)
                                } else {
                                    crate::metal::pages::name_holding(address, 1);
                                    let p = self.translate_root_view_cached(address);
                                    if rp_len < rp_stack.len() {
                                        rp_stack[rp_len] = (address, p);
                                        rp_len += 1;
                                    } else {
                                        rp_heap.push((address, p));
                                    }
                                    Some(p)
                                }
                            } else {
                                None
                            };
                            let value = match cached_place {
                                Some(place) => self.root_view_value(u.dword, place),
                                None => self.user_value(compute, u.slot, u.root, u.dword),
                            };
                            if let Some(v) = values.get_mut(u.index as usize) {
                                let Some(val) = value else { return false };
                                *v = val;
                                if let Some(address) = root_addr {
                                    let byte = base + u.index as usize * 4;
                                    if u.dword == victory_shader::emit::ROOT_VIEW_OFFSET {
                                        arg_fixes.push(ArgFix::WrapOffset { byte, va: address });
                                    } else if u.dword == victory_shader::emit::ROOT_SRV_VIEW
                                        || u.dword == victory_shader::emit::ROOT_UAV_VIEW
                                    {
                                        if let Some(first) = self.view_twin().and_then(|tw| tw.pair_first()) {
                                            arg_fixes.push(ArgFix::PairIndex {
                                                byte,
                                                va: address,
                                                first,
                                                uav: u.dword == victory_shader::emit::ROOT_UAV_VIEW,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
                }
                _ => {
                    let title_slot = binding
                        .root_cbvs
                        .iter()
                        .chain(&binding.root_srvs)
                        .chain(&binding.root_uavs)
                        .find(|(_, at)| *at == index)
                        .map(|(slot, _)| *slot);
                    // The view-stride table (root SRV t255): the view heap
                    // twin's, as the D3D12 path binds its host heap's.
                    let strides = matches!(param.kind, ParamKind::Srv) && title_slot == Some(victory_shader::emit::VIEW_STRIDES);
                    let mut fix = None;
                    let slot_addr = title_slot.map(|s| match self.roots[roots_i].get(usize::from(s)) {
                        Some(Root::View(a)) => Some(*a),
                        _ => None,
                    });
                    // A merged draw's table (VICTORY_MERGE_DRAWS): the bridge writes its address.
                    // And a pull variant's record and scratch ring (VICTORY_METAL_MESH_PULL).
                    let draw_table = (matches!(param.kind, ParamKind::Srv)
                        && matches!(title_slot, Some(victory_shader::emit::DRAW_TABLE | victory_shader::emit::PULL_RECORD)))
                        || (matches!(param.kind, ParamKind::Uav) && title_slot == Some(victory_shader::emit::PULL_RING));
                    let gpu = match slot_addr {
                        _ if strides => self.view_twin().and_then(|t| t.strides()).unwrap_or(0),
                        _ if draw_table => 0,
                        Some(Some(address)) if address != 0 => {
                            let fallback: u64 = if matches!(param.kind, ParamKind::Cbv) { 1 << 16 } else { 1 << 20 };
                            let cap: u64 = if matches!(param.kind, ParamKind::Cbv) { 1 << 16 } else { 256 << 20 };
                            let len = crate::shadow::buffer_holding(address, 1)
                                .map_or(fallback, |(start, len)| (start + len - address).clamp(4, cap));
                            crate::metal::pages::name_holding(address, len);
                            // Resolved again at submission (below, `fix`).
                            fix = Some((address, len));
                            match self.translate_cached(address, len) {
                                Some(p) => {
                                    if (p.left as u64) < len {
                                        root_view_note(&shader.hash, 1, address, len, p.left as u64);
                                    }
                                    p.gpu
                                }
                                None => {
                                    root_view_note(&shader.hash, 0, address, len, 0);
                                    crate::metal::pages::no_memory(matches!(param.kind, ParamKind::Uav)).unwrap_or(0)
                                }
                            }
                        }
                        // A null root view (address 0, or never set): ours,
                        // as above, rather than GPU address 0.
                        Some(_) => {
                            root_view_note(&shader.hash, 2, 0, 0, 0);
                            crate::metal::pages::no_memory(matches!(param.kind, ParamKind::Uav)).unwrap_or(0)
                        }
                        // Title memory: the page table, the written-pages
                        // bitmap and the view addresses (`crate::metal::pages`).
                        None => {
                            let memory = self.view_twin().and_then(|t| t.memory());
                            let ours = if binding.memory == Some(index) {
                                memory.map(|(table, _)| table)
                            } else if binding.memory_dirty == Some(index) {
                                crate::metal::pages::bitmap()
                            } else if binding.view_addresses == Some(index) {
                                memory.map(|(_, addresses)| addresses)
                            } else if p.layout.marks.is_some_and(|(marks, _)| marks == index) {
                                self.view_twin().and_then(|t| t.marks())
                            } else if p.layout.marks.is_some_and(|(_, writes)| writes == index) {
                                crate::metal::pages::view_writes()
                            } else {
                                None
                            };
                            ours.unwrap_or(0)
                        }
                    };
                    // 8-byte entries at 8-byte offsets, as the converter
                    // lays them out after an odd count of constants.
                    out.resize(out.len().next_multiple_of(8), 0);
                    if let Some((va, len)) = fix {
                        arg_fixes.push(ArgFix::Gpu { byte: out.len(), va, len });
                    }
                    out.extend(gpu.to_le_bytes());
                }
            }
        }
        // The stage's static samplers' table, after its parameters
        // (`descriptor::metal::static_sampler_table`).
        if p.layout.root.samplers.iter().any(|s| seen(s.visibility)) {
            out.resize(out.len().next_multiple_of(8), 0);
            out.extend(p.static_samplers.get(stage).copied().unwrap_or(0).to_le_bytes());
        }
        // Each table the stage reads: batch-mirror any newly written slots
        // (sharing one `BUILDING` read lock, `WrapCacheGuard`, stripe lock,
        // `VIEWS` read lock, and `USES` update) and record depth-twin uses.
        let mut last_slot: Option<(u8, u64, u64, u64, u64, &'static crate::descriptor::metal::MetalHeap)> = None;
        let mut dirty_twin: Option<&'static crate::descriptor::metal::MetalHeap> = None;
        let mut dirty_stack = [(0u32, 0u64); 32];
        let mut dirty_len = 0usize;
        let mut dirty_heap: Vec<(u32, u64)> = Vec::new();
        for u in translated.used.iter().filter(|u| u.root == RootType::Table) {
            let resolved = match last_slot {
                Some((s, handle, start, end, step, twin)) if s == u.slot => Some((handle, start, end, step, twin)),
                _ => {
                    let found = self.roots[roots_i].get(usize::from(u.slot)).and_then(|r| {
                        let Root::Table(handle) = *r else { return None };
                        for span in self.heap_spans.into_iter().flatten() {
                            if handle >= span.0 && handle < span.1 {
                                return Some((handle, span.0, span.1, span.2, span.3));
                            }
                        }
                        None
                    });
                    if let Some((h, st, en, sp, tw)) = found {
                        last_slot = Some((u.slot, h, st, en, sp, tw));
                    }
                    found
                }
            };
            if let Some((handle, start, end, step, twin)) = resolved {
                let at = handle + u64::from(u.table_offset_dwords) * 4;
                if at >= start && at < end {
                    let index = ((at - start) / step) as u32;
                    if twin.needs_mirror(index, at) {
                        if dirty_twin.is_some_and(|dt| !std::ptr::eq(dt, twin)) {
                            let prev = dirty_twin.unwrap();
                            if !dirty_heap.is_empty() {
                                self.mirror_slots(prev, &mut dirty_heap, compute);
                                dirty_heap.clear();
                            } else {
                                self.mirror_slots(prev, &mut dirty_stack[..dirty_len], compute);
                            }
                            dirty_len = 0;
                        }
                        dirty_twin = Some(twin);
                        if !dirty_heap.is_empty() {
                            dirty_heap.push((index, at));
                        } else if dirty_len < dirty_stack.len() {
                            dirty_stack[dirty_len] = (index, at);
                            dirty_len += 1;
                        } else {
                            dirty_heap.extend_from_slice(&dirty_stack);
                            dirty_heap.push((index, at));
                        }
                    } else {
                        if let Some(dt) = twin.depth_at(index) {
                            self.pending_twin_uses.push(dt);
                        }
                        if let Some(res) = twin.texback_at(index) {
                            self.note_texback(res);
                        }
                        if compute && let Some(t) = twin.picture_at(index) {
                            self.note_picture(t);
                        }
                    }
                }
            }
        }
        if let Some(twin) = dirty_twin {
            if !dirty_heap.is_empty() {
                self.mirror_slots(twin, &mut dirty_heap, compute);
            } else if dirty_len > 0 {
                self.mirror_slots(twin, &mut dirty_stack[..dirty_len], compute);
            }
        }
        true
    }

    /// mac ([`Segment::pictures`]): a compute program reads picture `t`.
    fn note_picture(&mut self, t: Arc<MetalTexture>) {
        if !self.current.pictures.iter().any(|x| Arc::ptr_eq(x, &t)) {
            self.current.pictures.push(t);
        }
    }

    /// Mirrors changed `slots` of `twin` and notes what the draw needs of
    /// them at once: the depth twins it reads and the copy-back textures it
    /// writes (mac: from their view records where `crate::put_off` put the
    /// slots off to the heap sync), and a dispatch (`compute`) the pictures.
    fn mirror_slots(&mut self, twin: &crate::descriptor::metal::MetalHeap, slots: &mut [(u32, u64)], compute: bool) {
        match twin.sync_indices(slots) {
            None => {
                for &(idx, _) in slots.iter() {
                    if let Some(dt) = twin.depth_at(idx) {
                        self.pending_twin_uses.push(dt);
                    }
                    if let Some(res) = twin.texback_at(idx) {
                        self.note_texback(res);
                    }
                    if compute && let Some(t) = twin.picture_at(idx) {
                        self.note_picture(t);
                    }
                }
            }
            Some(uses) => {
                self.put_off_any = true;
                for u in uses {
                    if let Some(dt) = u.depth {
                        self.pending_twin_uses.push(dt);
                    }
                    if let Some(res) = u.texback {
                        self.note_texback(res);
                    }
                    if compute && let Some(t) = u.picture {
                        self.note_picture(t);
                    }
                }
            }
        }
    }

    fn root_view_value(&self, dword: u32, place: Option<crate::metal::memory::Place>) -> Option<u32> {
        if dword == victory_shader::emit::ROOT_VIEW_OFFSET {
            return Some(place.map_or(0, |p| p.wrap_offset as u32));
        }
        let uav = u32::from(dword == victory_shader::emit::ROOT_UAV_VIEW);
        Some(self.view_twin().and_then(|t| t.pair_index(place.and_then(|p| p.id))).map_or(0, |index| index + uav))
    }

    /// A user-data dword as the D3D12 path computes it (`draw::State::user_value`).
    fn user_value(&mut self, compute: bool, slot: u8, root: RootType, dword: u32) -> Option<u32> {
        let roots_i = usize::from(compute);
        Some(match (self.roots[roots_i].get(usize::from(slot)), root) {
            (_, RootType::Other(victory_shader::emit::USER_DISPATCH_THREADS)) => {
                self.thread_counts.get(dword as usize).copied().unwrap_or(0)
            }
            // mac: the host's frame time, as f32 bits (`crate::exposure_rate`).
            (_, RootType::Other(victory_shader::emit::USER_FRAME_SECONDS)) => crate::exposure_rate::step_bits(),
            (_, RootType::Other(victory_shader::emit::USER_LOD_MASK)) => 15 ^ self.lod_excluded,
            // A root view the shader reads through the heap
            // (`victory_shader::emit`, "Root SRVs and root UAVs"): the raw
            // view of the wrap (or contiguous multi-wrap span) holding the
            // root address, which the view heap's twin keeps in its pairs,
            // and the address's offset in it. No wrap holds it: the null pair,
            // which reads 0.
            (Some(Root::View(address)), RootType::Descriptor)
                if dword == victory_shader::emit::ROOT_SRV_VIEW
                    || dword == victory_shader::emit::ROOT_UAV_VIEW
                    || dword == victory_shader::emit::ROOT_VIEW_OFFSET =>
            {
                let address = *address;
                if address != 0 {
                    crate::metal::pages::name_holding(address, 1);
                }
                let place = (address != 0).then(|| self.translate_root_view_cached(address)).flatten();
                return self.root_view_value(dword, place);
            }
            (Some(Root::View(address)), RootType::Descriptor) if dword < 2 => {
                // The shader reads title memory there through the page table:
                // named, as the D3D12 path makes sure a copy holds it.
                if dword == 0 && *address != 0 {
                    crate::metal::pages::name_holding(*address, 1);
                }
                (address >> (32 * dword)) as u32
            }
            (Some(Root::Table(handle)), RootType::Table) => {
                self.heap_of(*handle).map_or(0, |(start, _)| (handle - start) as u32)
            }
            (Some(Root::Constants(c)), RootType::Constants) => c.get(dword as usize).copied().unwrap_or(0),
            _ => 0,
        })
    }

    /// Opens the render pass the targets need, unless it is open.
    fn pass(&mut self) -> bool {
        let mut no_target_size = (0, 0);
        if self.colors.iter().all(|c| c.is_none()) && self.depth.is_none() {
            no_target_size = self
                .viewports
                .first()
                .map(|v| ((v[0] + v[2]).ceil().clamp(0.0, 16384.0) as u32, (v[1] + v[3]).ceil().clamp(0.0, 16384.0) as u32))
                .filter(|&(w, h)| w > 0 && h > 0)
                .or_else(|| {
                    self.scissors
                        .first()
                        .map(|s| ((s[0] + s[2]).min(16384), (s[1] + s[3]).min(16384)))
                        .filter(|&(w, h)| w > 0 && h > 0)
                })
                .unwrap_or((0, 0));
        }
        let key = PassKey {
            colors: std::array::from_fn(|i| self.colors.get(i).copied().flatten().map(|r| r.key())),
            depth: self.depth.map(|r| r.key()),
            no_target_size,
        };
        if self.pass == Some(key) {
            return true;
        }
        // (A barrier owed waits for the clears this pass may take.)
        self.end_pass_only();
        let mut color_meta: Vec<Option<(Attachment, Arc<MetalTexture>, u32, u64)>> = Vec::with_capacity(self.colors.len());
        let mut size = (0, 0);
        let mut layers = u32::MAX;
        let mut back_colors = Vec::new();
        for record in &self.colors {
            match record.and_then(|r| attachment(&r, false).map(|x| (r.resource, x))) {
                Some((res, (a, t, dims, slice_count, view_format))) => {
                    // What every target holds, as D3D12 renders only
                    // there (a store past a smaller target faults).
                    size = smallest(size, dims);
                    let eff_layers = if t.kind == crate::metal::texture::kind::THREE && a.slice > 0 { 1 } else { slice_count };
                    layers = layers.min(eff_layers);
                    t.written.store(crate::frame::current(), Ordering::Relaxed);
                    crate::metal::texture::note_target(&t);
                    if t.wide_r8() {
                        crate::metal::wide_r8::note(crate::metal::wide_r8::Left::Drawn, u64::from(t.width), u64::from(t.height));
                    }
                    if crate::texback::wanted(res) {
                        back_colors.push(res);
                    }
                    color_meta.push(Some((a, t, slice_count, view_format)));
                }
                None => color_meta.push(None),
            }
        }
        for res in back_colors {
            self.note_texback(res);
        }
        // DSV read-only flags and clear flags both use bit zero for
        // depth and bit one for stencil. No description means writable.
        let read_only = key.depth.map_or(0, |(_, words)| if words[0] != 0 { words[3] & 3 } else { 0 });
        let depth = self.depth.and_then(|r| {
            let (a, t, dims, slice_count, view_format) = attachment(&r, true)?;
            let has_stencil = format::has_stencil(t.format);
            let writes = read_only & 1 == 0 || (has_stencil && read_only & 2 == 0);
            Some((a, t, dims, slice_count, view_format, has_stencil, writes))
        });
        if let Some((_, ref t, _, _, _, _, writes)) = depth {
            self.use_depth_twin(t, crate::metal::texture::DEPTH, writes);
        }
        // mac (VICTORY_METAL_MESH_PULL with position invariance): every
        // pass's use of its depth target is noted (`Recording::pull_variant`).
        if crate::pipeline::mesh_pull()
            && crate::pipeline::pull_invariant()
            && let Some((_, t, ..)) = depth.as_ref()
        {
            let _ = t.depth_alone(color_meta.iter().any(Option::is_some));
        }
        let mut depth = depth.map(|(a, t, dims, slice_count, view_format, stencil, _)| {
            size = smallest(size, dims);
            let eff_layers = if t.kind == crate::metal::texture::kind::THREE && a.slice > 0 { 1 } else { slice_count };
            layers = layers.min(eff_layers);
            (a, t, view_format, stencil)
        });
        if layers == u32::MAX || layers == 0 {
            layers = 1;
        }
        let past_passes = self.clears_past_passes();
        // What this pass draws to, as the title's views name it (below they
        // may become views of their own).
        let drawn: Vec<Drawn> = if past_passes && !self.pending_clears.is_empty() {
            let records = self.colors.iter().map(|&r| (r, false)).chain([(self.depth, true)]);
            records
                .filter_map(|(r, depth)| {
                    let r = r?;
                    let (a, t, _, slices, _) = attachment(&r, depth)?;
                    Some((t, a.level, a.slice, slices, crate::resource::texture_span(r.resource)?))
                })
                .collect()
        } else {
            Vec::new()
        };
        // A nonzero start of a layered pass needs a view with that slice
        // at zero. If even the last view fails, the pass can cover only one
        // slice. Resolve all of them before taking any pending clears, so a
        // clear of several slices still runs separately in that case.
        let mut rebased = [0; 9]; // up to eight colours, then depth/stencil
        if layers > 1 {
            let colours = color_meta.iter().enumerate().filter_map(|(slot, entry)| {
                let (a, t, _, format) = entry.as_ref()?;
                Some((slot, a, t, *format))
            });
            let d = depth.as_ref().map(|(a, t, format, _)| (8, a, t, *format));
            for (slot, a, t, format) in colours.chain(d) {
                if a.slice > 0 {
                    let Some(v) = t.view((format, t.kind, 0, t.mips, u32::from(a.slice), layers, 0)) else {
                        layers = 1;
                        break;
                    };
                    rebased[slot] = v.handle;
                }
            }
        }
        let mut colors = Vec::with_capacity(color_meta.len());
        for (slot, entry) in color_meta.into_iter().enumerate() {
            let (a, clear_color) = match entry {
                Some((mut a, t, slice_count, _)) => {
                    let mut cval = [0.0; 4];
                    if slice_count == layers && let Some(pos) = self.latest_clear(&t, &a, layers, false) {
                        let c = self.pending_clears.remove(pos);
                        crate::metal::clear_stats::taken(usize::from(past_passes), c.past_pass);
                        a.load = 1;
                        cval = c.color;
                    }
                    if layers > 1 && a.slice > 0 {
                        a.texture = rebased[slot];
                        a.slice = 0;
                    }
                    self.current.keep.push(t);
                    (a, cval)
                }
                None => (Attachment::default(), [0.0; 4]),
            };
            colors.push((a, clear_color));
        }
        let depth = depth.take().map(|(mut a, t, _, stencil)| {
            let mut d_load = 0u8;
            let mut s_load = 0u8;
            let mut dval = 1.0f32;
            let mut sval = 0u8;
            // A read-only aspect may also be sampled as a texture.
            // A load-action clear updates the tile, not the texture the
            // shader reads. Store those clears before this encoder starts.
            if let Some(pos) = self.latest_clear(&t, &a, layers, true)
                && self.pending_clears[pos].flags & read_only == 0
            {
                let c = self.pending_clears.remove(pos);
                crate::metal::clear_stats::taken(usize::from(past_passes), c.past_pass);
                if c.flags & 1 != 0 {
                    d_load = 1;
                    dval = c.dval;
                }
                if c.flags & 2 != 0 {
                    s_load = 1;
                    sval = c.sval;
                }
            }
            if layers > 1 && a.slice > 0 {
                a.texture = rebased[8];
                a.slice = 0;
            }
            self.current.keep.push(t);
            let d = Attachment { load: d_load, ..a };
            let s = Attachment { load: s_load, ..a };
            (d, dval, stencil.then_some((s, sval)))
        });
        // Flush any remaining unmatched pending clears before starting this pass.
        if !self.pending_clears.is_empty() {
            let rest = std::mem::take(&mut self.pending_clears);
            let after_barrier = rest.iter().filter(|c| c.barrier).count() as u64;
            // VICTORY_METAL_CLEAR_PAST_PASS: those this pass has nothing to
            // do with wait on. (None with a barrier owed: it is since them.)
            let waits: Vec<bool> = rest
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let alone = |(k, o): (usize, &PendingClear)| k == i || !o.meets(&c.tex, c.a.level, c.a.slice, c.slice_count);
                    past_passes && c.may_wait_past(&drawn) && rest.iter().enumerate().all(alone)
                })
                .collect();
            let mut waits = waits.into_iter();
            let (mut keep, flush): (Vec<_>, Vec<_>) = rest.into_iter().partition(|_| waits.next() == Some(true));
            debug_assert!(keep.is_empty() || !self.clears_owed);
            let all = (keep.len() + flush.len()) as u64;
            let again = keep.iter().filter(|c| c.past_pass).count() as u64;
            crate::metal::clear_stats::met_other_pass(usize::from(past_passes), after_barrier, all - after_barrier, keep.len() as u64 - again);
            for c in &mut keep {
                c.past_pass = true;
            }
            self.pending_clears = keep;
            if !flush.is_empty() {
                self.emit_clears(flush, ClearWhy::OtherPass);
            }
        }
        // VICTORY_METAL_CLEAR_PAST_BARRIER: the barrier owed, after the
        // clears it follows and before this pass, which took its own.
        if std::mem::take(&mut self.clears_owed) {
            self.current.stream.barrier();
        }
        if colors.iter().all(|(a, _)| a.texture == 0) && depth.is_none() {
            if no_target_size == (0, 0) {
                return false;
            }
            size = no_target_size;
            colors.clear();
            layers = 1;
        }
        self.current.stream.pass(
            &colors,
            depth.as_ref().map(|&(d, dval, _)| (d, dval)),
            depth.as_ref().and_then(|&(_, _, s)| s),
            size,
            1,
            layers,
        );
        // mac (VICTORY_METAL_MERGE_PASSES, read by the bridge): a depth view
        // with D3D12_DSV_FLAG_READ_ONLY_DEPTH, whose pass may sample the
        // depth it is bound to.
        if depth.is_some() && read_only & 1 != 0 {
            self.current.stream.pass_reads_depth();
        }
        if read_only & 2 != 0 && depth.as_ref().is_some_and(|(_, _, stencil)| stencil.is_some()) {
            self.current.stream.pass_reads_stencil();
        }
        self.pass_layers = layers;
        self.pass = Some(key);
        self.reset_pass_state();
        true
    }

    /// mac (`VICTORY_WIRE_OVERLAY`, one look at the pipeline without it; from WinMac 0e60f97, d58509e1 and af8e61b8,
    /// GPL-3.0-or-later): keeps a draw of overhead wires of `p` (its non-fragment arguments as just bound, and the draw
    /// `emit` records) until the open pass ends. Whether the caller is to leave the draw itself out of the scene. Call
    /// right after the draw was bound and only for one that is not pulled. What it names is this segment's: a segment
    /// is closed with no pass open.
    fn keep_wire(&mut self, p: &crate::pipeline::metal::MetalPipeline, indirect: bool, emit: &dyn Fn(&mut crate::metal::Stream)) -> bool {
        let Some(overlay) = &p.wire else { return false };
        let Some(view) = crate::metal::wire_overlay::takes(&self.viewports, &self.scissors, self.pass_layers, &self.pass_wires, indirect) else {
            return false;
        };
        let heaps = self.heap_handles();
        let mut s = crate::metal::Stream::default();
        for (stage, args, fixes) in &self.stage_args[..p.stages.len().min(self.stage_args.len())] {
            if *stage != RenderStage::Fragment {
                s.args(*stage, heaps, args);
                s.fix_bytes(fixes);
            }
        }
        emit(&mut s);
        self.pass_wires.push(crate::metal::wire_overlay::Capture { view, pipeline: overlay.handle, raster: p.raster, viewports: self.viewports.clone(), stream: s });
        crate::metal::wire_overlay::once()
    }

    /// Records the draw's state and arguments; false if it cannot draw.
    fn bind_draw(&mut self) -> Option<&'static crate::pipeline::metal::MetalPipeline> {
        self.bind_draw_rects(None)
    }

    /// [`Recording::bind_draw`] for a mesh draw; `pullable`: the draw has a
    /// shape the pull path takes (direct with groups in x alone, indirect
    /// with one record and no count). Also whether it is recorded as a
    /// pulled draw (`VICTORY_METAL_MESH_PULL`): then the pull variant's
    /// render pipeline is the one set, and the draw has the compute form's
    /// arguments (`Stream::pull_args`) in place of the mesh stage's.
    fn bind_mesh(&mut self, pullable: bool) -> Option<(&'static crate::pipeline::metal::MetalPipeline, bool)> {
        self.bind_draw_with(None, pullable)
    }

    /// `VICTORY_METAL_MESH_PULL`: the bound mesh pipeline's pull variant, if
    /// a draw to the bound targets may be pulled: any targets where mesh
    /// and compute programs give the same positions, else only a depth
    /// target no pass with a colour target draws to
    /// (`crate::pipeline::pull_invariant`, `MetalTexture::depth_alone`).
    fn pull_variant(&mut self, lod: Option<&'static crate::pipeline::metal::PullPipeline>) -> Option<&'static crate::pipeline::metal::PullPipeline> {
        if !crate::pipeline::mesh_pull() {
            return None;
        }
        let pull = lod.or_else(|| crate::pipeline::metal_pull(self.pipeline as This))?;
        let colours = self.colors.iter().any(Option::is_some);
        // VICTORY_METAL_MESH_PULL_SCOPE (a diagnostic): depth-only passes, or passes with a colour target.
        match crate::pipeline::pull_scope() {
            1 if colours => return None,
            2 if !colours => return None,
            _ => {}
        }
        if crate::pipeline::pull_invariant() {
            let (_, t, ..) = attachment(&self.depth?, true)?;
            if !t.depth_alone(colours) {
                return None;
            }
        }
        match pull.lean.as_deref() {
            Some(lean) if self.lean_pulls() => Some(lean),
            _ => Some(pull),
        }
    }

    /// Records the draw's state and arguments; when `expand` is `Some((rects, first))`,
    /// expands per-vertex input-layout rectangle buffers (`p.rect_inputs`) into shared
    /// Metal staging buffers for a triangle-list draw of `rects * 6` vertices from 0.
    fn bind_draw_rects(&mut self, expand: Option<(u32, u32)>) -> Option<&'static crate::pipeline::metal::MetalPipeline> {
        self.bind_draw_with(expand, false).map(|(p, _)| p)
    }

    fn bind_draw_with(
        &mut self,
        expand: Option<(u32, u32)>,
        pullable: bool,
    ) -> Option<(&'static crate::pipeline::metal::MetalPipeline, bool)> {
        let Some(p) = crate::pipeline::metal_pipeline(self.pipeline as This).filter(|p| !p.compute) else {
            // mac: counted for the frame line (`skipped_unmade`, `skipped_refused`).
            crate::pipeline::note_left_out(self.pipeline as This);
            return None;
        };
        let lod = if self.lod_excluded != 0 {
            if self.lod_excluded == 15 && crate::mask_count::all() {
                static CHECK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *CHECK.get_or_init(|| crate::switch::on("VICTORY_LAMP_COVERAGE"))
                    && p.stages.iter().any(|(s, v)| *v == Visibility::Pixel && crate::lamp_log::follows(&s.hash))
                {
                    tracing::info!(frame = crate::frame::current(), "lamp coverage: fully excluded by LOD mask");
                }
                return None; // no pixel of any quad is kept
            }
            let lod = crate::pipeline::lod_pipeline(self.pipeline as This);
            crate::mask_count::drawn(lod.is_some());
            lod
        } else {
            None
        };
        // (A draw goes through a geometry program, or for rectangles a vertex
        // program of their own, or does not, by the title's own pipeline: a
        // variant that differs in that cannot take its place.)
        let lod = lod.filter(|pair| {
            pair.0.geometry.is_some() == p.geometry.is_some() && (!self.rect_draw || pair.0.rect_vertex.is_some())
        });
        let p = lod.map_or(p, |pair| &pair.0);
        self.glow_read(p);
        self.lamp_read(p);
        // VICTORY_METAL_CONSERVATIVE_GRID: a draw that is no triangle list goes
        // without the grid's geometry program, as `geometry_draw` has it.
        let plain = (p.grid_plain != 0 && !matches!(self.geometry_draw(), Ok(Some(_)))).then_some(p.grid_plain);
        let mut pull = if may_pull(pullable, p.mesh, p.wire.is_some()) { self.pull_variant(lod.and_then(|pair| pair.1.as_ref())) } else { None };
        // Isolate vertex attributes on the lamp surface while keeping
        // depth and unrelated mesh draws on the same path.
        let scope = if pull.is_some() { crate::pipeline::pull_scope() } else { 0 };
        if scope == 3
            && p.stages.iter().any(|(s, v)| *v == Visibility::Pixel && crate::lamp_log::follows(&s.hash))
        {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::info!("vehicle lamp draw moved from pull to native mesh"));
            pull = None;
        }
        if scope == 4
            && let [(a, _), (b, _)] = p.stages.as_slice()
            && crate::lamp_log::surface_pair(&a.hash, &b.hash)
        {
            static LOG: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
            if let Ok(mut seen) = LOG.try_lock()
                && !seen.iter().any(|(x, y)| x == &a.hash && y == &b.hash)
            {
                seen.push((a.hash.clone(), b.hash.clone()));
                tracing::info!(moved = seen.len(), "vehicle material moved from pull to native mesh");
            }
            pull = None;
        }
        self.pending_twin_uses.clear();
        let heaps = self.heap_handles();
        let n_stages = p.stages.len();
        let mut stages = std::mem::take(&mut self.stage_args);
        if stages.len() < n_stages {
            stages.resize_with(n_stages, || (RenderStage::Vertex, Vec::new(), Vec::new()));
        }
        let mut ok_stages = true;
        for i in 0..n_stages {
            let stage = match p.stages[i].1 {
                Visibility::Pixel => RenderStage::Fragment,
                Visibility::Mesh => RenderStage::Mesh,
                // The converter's geometry emulation runs the vertex
                // program as an object program.
                _ if p.geometry.is_some() && plain.is_none() && !self.rect_draw => RenderStage::Object,
                _ => RenderStage::Vertex,
            };
            let entry = &mut stages[i];
            entry.0 = stage;
            // A pulled draw: the compute form's arguments for the mesh
            // stage's (the same resources, from the graphics roots).
            let made = match pull {
                Some(q) if stage == RenderStage::Mesh => self.arguments_into(&q.compute, 0, false, &mut entry.1, &mut entry.2),
                _ => self.arguments_into(p, i, false, &mut entry.1, &mut entry.2),
            };
            if !made {
                ok_stages = false;
                break;
            }
        }
        if !ok_stages {
            self.stage_args = stages;
            return None;
        }
        if glass_log() {
            self.glass_writer(p);
        }
        self.apply_pending_twin_uses();
        if !self.pass() {
            self.stage_args = stages;
            return None;
        }
        // Prepare any expanded rectangle vertex buffers before writing into stream.
        let mut expanded_slots: Vec<(u32, Handle, u32)> = Vec::new();
        if let Some((rects, first)) = expand {
            let Some(m) = crate::metal::metal() else {
                self.stage_args = stages;
                return None;
            };
            for slot in 0..16u32 {
                if p.vertex_slots & (1 << slot) == 0 {
                    continue;
                }
                let elems: Vec<(u32, u32)> = p
                    .rect_inputs
                    .iter()
                    .filter(|&&(s, _, _)| s == slot)
                    .map(|&(_, off, fmt)| (off, fmt))
                    .collect();
                if elems.is_empty() {
                    continue;
                }
                let Some(v) = self.vertex[slot as usize].filter(|v| v.address != 0 && v.stride > 0) else {
                    continue;
                };
                let stride = v.stride as usize;
                let out_bytes = (rects as usize).saturating_mul(6).saturating_mul(stride);
                if out_bytes == 0 {
                    continue;
                }
                let Some(buf) = m.new_buffer_from(out_bytes.next_multiple_of(65536), crate::metal::buffer_sources::Source::Expand) else {
                    self.stage_args = stages;
                    return None;
                };
                let src_va = v.address + u64::from(first) * u64::from(v.stride);
                self.current.rect_expands.push(RectExpand {
                    src_va,
                    dst_ptr: buf.cpu as *mut u8,
                    rects: rects as usize,
                    stride,
                    elements: elems,
                    handle: buf.handle,
                });
                expanded_slots.push((slot, buf.handle, v.stride));
            }
        }
        let s = &mut self.current.stream;
        let handle = match p.rect_vertex {
            Some(h) if self.rect_draw => h,
            _ => plain.unwrap_or_else(|| pull.map_or(p.handle, |q| q.render)),
        };
        if self.pass_rpipe != Some((handle, p.depth)) {
            s.render_pipeline(handle, p.depth);
            self.pass_rpipe = Some((handle, p.depth));
        }
        let mut r = p.raster;
        if p.grid_plain != 0 && plain.is_none() {
            r.cull = 0; // the grid's geometry program culls by the triangle's own facing
        }
        let rkey = (r.cull, r.winding, r.fill, r.bias.map(f32::to_bits), r.clip);
        if self.pass_raster != Some(rkey) {
            s.raster(r.cull, r.winding, r.fill, r.bias, r.clip);
            self.pass_raster = Some(rkey);
        }
        if self.pass_vp_dirty && !self.viewports.is_empty() {
            s.viewports(&self.viewports);
            self.pass_vp_dirty = false;
        }
        if self.pass_sc_dirty && !self.scissors.is_empty() {
            s.scissors(&self.scissors);
            self.pass_sc_dirty = false;
        }
        if self.pass_blend_dirty {
            s.blend_color(self.blend);
            self.pass_blend_dirty = false;
        }
        if self.pass_sref_dirty {
            s.stencil_ref(self.stencil, self.stencil);
            self.pass_sref_dirty = false;
        }
        // An input layout's slots: the title's buffers in title memory; a
        // slot left unbound reads zeros, as on D3D12. Skip re-emitting when
        // all needed slots were already emitted in this open pass and did not change.
        let need_vb = p.vertex_slots != 0
            && (expand.is_some() || (self.pass_vb_valid & p.vertex_slots) != p.vertex_slots);
        if need_vb {
            let zeros = crate::metal::pages::zeros().unwrap_or(0);
            let mut fixes = [(0usize, 0u64, 0u64); 16];
            let mut n_fixes = 0usize;
            let mut buffers = [(0u32, 0 as Handle, 0u64, 0u32); 16];
            let mut n_bufs = 0usize;
            for slot in 0..16u32 {
                if p.vertex_slots & (1 << slot) == 0 {
                    continue;
                }
                let k = n_bufs;
                buffers[n_bufs] = if let Some(&(_, handle, stride)) = expanded_slots.iter().find(|&&(es, _, _)| es == slot) {
                    (slot, handle, 0, stride)
                } else {
                    let v = self.vertex[slot as usize].filter(|v| v.address != 0);
                    let place = v
                        .inspect(|v| crate::metal::pages::name_holding(v.address, u64::from(v.size)))
                        .and_then(|v| Some((self.translate_cached(v.address, u64::from(v.size))?, v.stride)));
                    match (place, v) {
                        (Some((p, stride)), Some(v)) => {
                            fixes[n_fixes] = (k, v.address, u64::from(v.size));
                            n_fixes += 1;
                            (slot, p.handle, p.offset, stride)
                        }
                        _ => (slot, zeros, 0, 0),
                    }
                };
                n_bufs += 1;
            }
            let s = &mut self.current.stream;
            s.vertex_buffers(&buffers[..n_bufs]);
            // Per buffer k: its handle and offset, operands 2 + 4k and 3 + 4k.
            for &(k, va, len) in &fixes[..n_fixes] {
                s.fix_place(2 + 4 * k, 3 + 4 * k, va, len);
            }
            if expand.is_some() {
                self.pass_vb_valid &= !p.vertex_slots;
            } else {
                self.pass_vb_valid |= p.vertex_slots;
            }
        }
        let s = &mut self.current.stream;
        for (stage, args, fixes) in &stages[..n_stages] {
            match pull {
                Some(q) if *stage == RenderStage::Mesh => {
                    let merged = q.merged.as_ref().map_or(0, |m| m.handle);
                    s.pull_args(heaps, args, q.record_at, q.ring_at, q.compute.handle, q.stride, q.compute.threads, merged, q.user, q.touched)
                }
                _ => s.args(*stage, heaps, args),
            }
            s.fix_bytes(fixes);
        }
        self.stage_args = stages;
        if crate::ambient_estimate::on()
            && crate::pipeline::ambient_role(self.pipeline as This) & crate::ambient::DRAWS_SKY != 0
            && let Some(Some(sky)) = self.colors.first()
        {
            crate::ambient_estimate::metal_sky_drawn(sky.resource);
        }
        Some((p, pull.is_some()))
    }

    /// Runs `VICTORY_AMBIENT=estimate` passes on Metal right after matching
    /// compute dispatches (matching `draw::State::ambient`).
    fn ambient(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::descriptor::View;
        use victory_shader::native::ResourceType;
        if !crate::ambient_estimate::on() {
            return;
        }
        let role = crate::pipeline::ambient_role(self.pipeline as This);
        let estimate = crate::ambient_estimate::roles();
        if role & (crate::ambient::RESOLVES | crate::ambient::ENDS_REFLECTIONS | estimate) == 0 {
            return;
        }
        let Some((shader, _)) = p.stages.first() else { return };
        let Some(translated) = shader.translated() else { return };
        let image = |kind: ResourceType, (slot, offset): (u8, u32)| -> Option<This> {
            translated.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots[1].get(usize::from(slot)) else {
                return None;
            };
            let pin = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let placed = crate::descriptor::host::placed_texture(&pin);
            let texture = match (placed.as_ref().unwrap_or(&pin), kind) {
                (&View::Unordered(r, ..), ResourceType::Uav) => r,
                (&View::Shader(r, _), ResourceType::Srv) => r,
                _ => 0,
            };
            (texture != 0).then_some(texture as This)
        };
        let s = &mut self.current.stream;
        let k = &mut self.current.keep;
        if role & crate::ambient_estimate::KEEPS != 0 {
            if let Some(radiance) = image(ResourceType::Uav, crate::ambient_estimate::RADIANCE) {
                crate::ambient_estimate::metal_keep(s, k, radiance);
            }
        } else if role & crate::ambient_estimate::LIGHTS_AIR != 0 {
            if let Some(scattered) = image(ResourceType::Uav, crate::ambient_estimate::AIR) {
                crate::ambient_estimate::metal_air(s, k, scattered);
            }
        } else if role & crate::ambient::RESOLVES != 0 {
            if let Some(light) = image(ResourceType::Uav, crate::ambient::LIGHT) {
                let depth = image(ResourceType::Srv, crate::ambient::DEPTH);
                crate::ambient_estimate::metal_raise(s, k, light, depth);
            }
        } else if let Some(reflections) = image(ResourceType::Uav, crate::ambient::REFLECTIONS) {
            crate::ambient_estimate::metal_hold(s, k, reflections);
        }
    }

    fn lighting_slot(&self, table: u64, bytes: u64) -> Option<u64> {
        let span = self.heap_spans[0].map(|(start, end, step, _)| (start, end, step));
        crate::descriptor::lighting_handle(span, self.heaps[0], table, bytes)
    }

    /// mac (`VICTORY_METAL_INIT_PROBE_RAYS=1`, off by default): before the
    /// screen probes' EvaluateRayRequests, on a frame whose ActivateRays is
    /// left out (`VICTORY_RAY_SKIP` with activate) and whose builder does not
    /// run, its direction buffer (table 1, byte 416, a uint a ray) is zeroed,
    /// as ActivateRays would leave it: else it holds what the memory last
    /// held (hits of another pass), which it takes for rays, and reflections
    /// get coloured specks. From the WinMac port's #202 (GPL-3.0).
    fn init_probe_rays(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::descriptor::View;
        let Some((shader, _)) = p.stages.first() else { return };
        // CS_ScreenProbes_EvaluateRayRequests, without and with ray binning.
        if !matches!(shader.hash.as_str(), "aff1236477734c5c" | "cb6adcc6da2613ff") {
            return;
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let on = *ON.get_or_init(|| {
            let on = crate::switch::on("VICTORY_METAL_INIT_PROBE_RAYS");
            if on {
                tracing::info!(
                    "VICTORY_METAL_INIT_PROBE_RAYS=1: with ActivateRays left out, EvaluateRayRequests' directions are zeroed first"
                );
            }
            on
        });
        if !on
            || crate::ray_skip::parts_at(false) & crate::ray_skip::ACTIVATE == 0
            || crate::pipeline::builder_runs()
        {
            return;
        }
        let Some(&Root::Table(table)) = self.roots[1].get(1) else { return };
        let Some(view) = self.lighting_slot(table, 416).and_then(crate::descriptor::view) else { return };
        if !matches!(&*view, View::Unordered(..) | View::Placed(true, ..)) {
            return;
        }
        let Some((va, size)) = crate::descriptor::host::buffer_range(&view) else { return };
        self.clear_probe_directions(va, size);
    }

    /// Zeroes `size` bytes of title memory at `va` on the GPU, between
    /// barriers: 128 directions of 4 bytes a probe, at most 16 MiB, all in
    /// one wrap; else nothing.
    fn clear_probe_directions(&mut self, va: u64, size: u64) {
        if size == 0 || !size.is_multiple_of(128 * 4) || size > 16 << 20 {
            return;
        }
        let Some(place) = self.translate_cached(va, size) else { return };
        if (place.left as u64) < size {
            return;
        }
        let stream = &mut self.current.stream;
        stream.barrier();
        stream.fill(place.handle, place.offset, size, 0);
        stream.fix_place(0, 1, va, size);
        stream.barrier();
        self.current.gpu_writes.push((va as usize, size as usize));
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(size, "metal: probe ray directions zeroed before EvaluateRayRequests"));
    }

    fn glass_writer(&self, p: &crate::pipeline::metal::MetalPipeline) {
        for (shader, stage) in &p.stages {
            if !matches!(stage, Visibility::Pixel) {
                continue;
            }
            let which = match shader.hash.as_str() {
                "9a326171ff144fc9" => 0,
                "bd7357cd42c1dd88" => 1,
                "7e34468f0fdf57bf" => 2,
                _ => continue,
            };
            static CALLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
            let ordinal = CALLS[which].fetch_add(1, Ordering::Relaxed) + 1;
            if ordinal > 3 && !ordinal.is_multiple_of(127) {
                continue;
            }
            let Some(tr) = shader.translated() else { continue };
            let mut candidates = tr.used.iter().filter(|u| u.kind == victory_shader::native::ResourceType::Uav
                && u.root == RootType::Table && (u.lower_bound == 5 || (u.slot, u.table_offset_dwords) == (0, 1928)));
            if let Some(u) = candidates.next() && candidates.next().is_none() {
                self.glass_picture(u, true, ordinal, which);
            } else if ordinal <= 3 {
                tracing::info!(which, "glass mask: producer missing or ambiguous");
            }
        }
    }

    // The table entry at the start of the range is a candidate. A buffer
    // stride is not a descriptor index. Never search adjacent heap slots.
    fn glass_entry(&self, u: &victory_shader::native::UsedResource, compute: bool) -> Option<MaskBinding> {
        use victory_shader::native::ResourceType;
        if !matches!(u.kind, ResourceType::Uav | ResourceType::Srv) || u.root != RootType::Table || u.dwords != 8 {
            return None;
        }
        let Some(&Root::Table(table)) = self.roots[usize::from(compute)].get(usize::from(u.slot)) else { return None };
        let (begin, _, step, heap) = self.heap_spans[0]?;
        let at = self.lighting_slot(table, u64::from(u.table_offset_dwords) * 4)?;
        let Ok(index) = u32::try_from((at - begin) / step) else { return None };
        mask_binding(heap.glass_slot(index)?)
    }

    fn glass_picture(&self, u: &victory_shader::native::UsedResource, writer: bool, ordinal: u64, which: usize) -> Option<MaskBinding> {
        let view = self.glass_entry(u, !writer)?;
        tracing::info!(writer, ordinal, which, frame = crate::frame::current(), token = view.token,
            level = view.level, slice = view.slice, bytes = view.bytes,
            width = view.width, height = view.height, "glass mask: matched view");
        Some(view)
    }

    // Unordered vs sampled and compute vs graphics are independent.
    // Co-binding is evidence of a possible relation only.
    fn glass_grid_edges(&self, shader: &crate::pipeline::Shader, groups: Option<[u32; 3]>) {
        use victory_shader::native::ResourceType;
        let Some(tr) = shader.translated() else { return };
        let mut masks = Vec::new();
        for u in &tr.used {
            let Some(v) = self.glass_entry(u, true) else { continue };
            let write = u.kind == ResourceType::Uav;
            let item = (write, v.width, v.height, v.token, v.level, v.slice, u.slot, u.table_offset_dwords);
            if !masks.contains(&item) { masks.push(item); }
        }
        if masks.is_empty() { return; }
        let fine = masks.iter().any(|m| !m.0 && m.1 == 320);
        let coarse = masks.iter().any(|m| m.0 && m.1 == 80);
        if fine && coarse {
            type Edge = (String, Vec<(bool, u64, u32, u32)>);
            static SEEN: std::sync::Mutex<Vec<Edge>> = std::sync::Mutex::new(Vec::new());
            let mut views: Vec<_> = masks.iter().map(|m| (m.0, m.3, m.4, m.5)).collect();
            views.sort_unstable();
            views.dedup();
            let key = (shader.hash.clone(), views);
            let Ok(mut seen) = SEEN.try_lock() else { return };
            if seen.len() >= 256 || seen.contains(&key) { return; }
            seen.push(key);
            drop(seen);
            tracing::info!(program = shader.hash.as_str(), frame = crate::frame::current(), ?groups,
                fine, coarse, ?masks, "glass mask: grid bindings");
        }
    }

    /// VICTORY_GLASS_LOG=1. Observe the actual input to alpha shadow
    /// classification in a diagnostic session. A blit can change scheduling,
    /// so the run must be kept separate from timing comparisons.
    fn glass_mask(&mut self, p: &crate::pipeline::metal::MetalPipeline, groups: Option<[u32; 3]>) {
        if !glass_log() {
            return;
        }
        let Some((shader, _)) = p.stages.first() else { return };
        let program = shader.hash.as_str();
        let frame = crate::frame::current();
        if frame != 0 && frame.is_multiple_of(89) && !groups.is_some_and(|v| v.contains(&0)) {
            self.glass_grid_edges(shader, groups);
        }
        let which = match program {
            "9991e29feaa26e3e" => 0,
            "1b665832ef2a0ca6" => 1,
            "eae3498e6553afa8" => 2,
            "b8f3f7979d6bbc50" => 3,
            "eb9a057a81d18c42" => 4,
            "e6ac855a4cddb16d" => 5,
            "922e1d0ee1e19a85" => 6,
            "be6ce5d849d51127" => 7,
            "0a5ecfee6b79e13b" => 8,
            _ => return,
        };
        static CALLS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
        let ordinal = CALLS[which].fetch_add(1, Ordering::Relaxed) + 1;
        if ordinal > 3 && !ordinal.is_multiple_of(61) {
            return;
        }
        tracing::info!(program, ordinal, ?groups, "glass mask: recorded a shadow dispatch");
        if which != 0 || groups.is_some_and(|v| v.contains(&0)) || self.current.mask_read.is_some() {
            return;
        }
        let Some(tr) = shader.translated() else { return };
        let mut srvs = tr.used.iter().filter(|u| u.kind == victory_shader::native::ResourceType::Srv
            && u.root == RootType::Table && (u.lower_bound == 247 || (u.slot, u.table_offset_dwords) == (1, 56)));
        let Some(u) = srvs.next() else { return };
        if srvs.next().is_some() {
            if ordinal <= 3 {
                tracing::info!("glass mask: ambiguous register");
            }
            return;
        }
        let Some(MaskBinding { texture: t, level, slice, bytes, width, height, token, .. }) =
            self.glass_picture(u, false, ordinal, 3) else { return };
        let Some(m) = crate::metal::metal() else { return };
        let pitch = (width as usize * bytes).next_multiple_of(256);
        let size = pitch * height as usize;
        let Some(buf) = m.new_buffer(size) else { return };
        let storage = TempBuffer(buf.handle);
        if buf.cpu == 0 {
            return;
        }
        let stream = &mut self.current.stream;
        stream.barrier();
        stream.download(t.handle, level, slice, [0; 3], [width, height, 1], buf.handle, 0, pitch as u64, size as u64);
        stream.barrier();
        self.current.mask_read = Some(Box::new(MaskRead {
            base: buf.cpu, width: width as usize, height: height as usize, token,
            pitch,
            bytes,
            ordinal,
            frame: crate::frame::current(),
            format: t.console_format,
            finished: std::sync::atomic::AtomicBool::new(false),
            _storage: storage,
        }));
        self.current.keep.push(t);
    }

    /// `VICTORY_CULL_LOG=1` (log only, [`crate::cull_log`]): before an indirect
    /// dispatch whose record is at `records`, if a culling list's group count
    /// is there, that count is copied out for the log.
    fn cull_list_read(&mut self, records: u64) {
        if crate::cull_log::on()
            && let Some(to) = crate::cull_log::reads_count(records)
        {
            self.copy_word_out(records, to);
        }
    }

    /// `VICTORY_CULL_LOG=1`: after a compute dispatch, the lists it filled are
    /// noted, or the counter it gave the draws their places from is copied out.
    fn cull_counts(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::cull_log::{Buffer, Role};
        use victory_shader::native::ResourceType;
        if !crate::cull_log::on() {
            return;
        }
        let Some((shader, _)) = p.stages.first() else { return };
        let Some(role) = crate::cull_log::role(&shader.hash) else { return };
        let Some(translated) = shader.translated() else { return };
        let mut buffers = Vec::new();
        for u in translated.used.iter().filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Table) {
            let Some(&Root::Table(table)) = self.roots[1].get(usize::from(u.slot)) else { continue };
            let at = u.table_offset_dwords * 4;
            let Some(view) = crate::descriptor::view(table + u64::from(at)) else { continue };
            let Some((va, bytes)) = crate::descriptor::host::buffer_range(&view) else { continue };
            buffers.push(Buffer { slot: u.slot, at, va, bytes });
        }
        match role {
            Role::Lister(name) => crate::cull_log::fills(name, &buffers),
            Role::Places => {
                // Its user data: the table at 4, then the four constants.
                let constant = |index: u32| {
                    let u = translated.host.user_data.iter().find(|u| u.index == index && u.root == RootType::Constants)?;
                    let Some(Root::Constants(values)) = self.roots[1].get(usize::from(u.slot)) else { return None };
                    values.get(u.dword as usize).copied()
                };
                let constants: Vec<u32> = (5..9).map_while(constant).collect();
                let Some(counters) = buffers.iter().find(|b| b.at == 0) else { return };
                if let Some((va, to)) = crate::cull_log::gives_places(&constants, counters.va) {
                    self.copy_word_out(va, to);
                }
            }
        }
    }

    /// `VICTORY_BLUR_LOG=1` (log only, [`crate::blur_log`]): the constants a
    /// dispatch of the motion blur's first program has.
    fn blur_read(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::blur_log::{AT, BYTES, SLOT};
        let Some((shader, _)) = p.stages.first() else { return };
        if !crate::blur_log::follows(&shader.hash) {
            return;
        }
        let Some(&Root::Table(table)) = self.roots[1].get(SLOT) else { return };
        let Some(pin) = crate::descriptor::view(table + AT) else { return };
        let &crate::descriptor::View::Constant(at, size) = &*pin else { return };
        if (size as usize) < BYTES || !crate::texture::committed(at as *const u8, BYTES) {
            return;
        }
        // SAFETY: `BYTES` committed bytes of title memory.
        crate::blur_log::note(&unsafe { (at as *const [u8; BYTES]).read_unaligned() });
    }

    /// `VICTORY_GLOW_LOG=1` (log only, [`crate::glow_log`]): the depth picture
    /// a draw of the title's lamp glows reads.
    fn glow_read(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::descriptor::View;
        let Some((shader, _)) = p.stages.first() else { return };
        if !crate::glow_log::follows(&shader.hash) {
            return;
        }
        let (slot, at) = crate::glow_log::DEPTH;
        let picture = || {
            let Some(&Root::Table(table)) = self.roots[0].get(slot) else { return None };
            let pin = crate::descriptor::view(self.lighting_slot(table, at)?)?;
            let t = match &*pin {
                &View::Shader(resource, _) => crate::metal::texture::texture(resource as This)?,
                _ => return None,
            };
            Some(crate::glow_log::Picture {
                address: std::sync::Arc::as_ptr(&t) as usize,
                size: (t.width, t.height),
                format: t.format,
                written: t.written.load(Ordering::Relaxed),
            })
        };
        crate::glow_log::note(picture());
    }

    /// `VICTORY_LAMP_LOG=1` (log only, [`crate::lamp_log`]): what a draw of
    /// a vehicle's lamps is given.
    fn lamp_read(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::lamp_log::{self as lamps, Lamp, Named};
        use victory_shader::native::ResourceType;
        if !lamps::on() {
            return;
        }
        let Some((shader, _)) = p.stages.iter().find(|(s, v)| *v == Visibility::Pixel && lamps::follows(&s.hash)) else { return };
        let Some(translated) = shader.translated() else { return };
        // The table of a buffer the program reads, by the root parameter and its register.
        let handle = |kind, slot: u16, register: u32| {
            let used = &translated.used;
            let u = used.iter().find(|u| u.kind == kind && u.root == RootType::Table && (u32::from(u.slot), u.lower_bound) == (u32::from(slot), register))?;
            let Some(&Root::Table(table)) = self.roots[0].get(usize::from(slot)) else { return None };
            self.lighting_slot(table, u64::from(u.table_offset_dwords) * 4)
        };
        let lies = |handle: Option<u64>| -> (u64, u64) {
            use crate::descriptor::View;
            let range = || {
                let pin = crate::descriptor::view(handle?)?;
                match &*pin {
                    &View::Constant(at, size) => Some((at, u64::from(size))),
                    View::Shader(resource, desc) => {
                        let (at, len) = crate::resource::buffer_bytes(*resource as This)?;
                        let (offset, size) = desc.as_ref().map_or((0, len), |d| crate::descriptor::metal::buffer_range(d, false, len));
                        Some((at as u64 + offset, size))
                    }
                    View::Placed(false, resource, desc) if resource[0] == 1 => {
                        let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                        let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
                        let words: &[u32; 10] = desc[..10].try_into().ok()?;
                        let (offset, size) = crate::descriptor::metal::buffer_range(words, false, len);
                        Some((at + offset, size))
                    }
                    _ => None,
                }
            };
            range().unwrap_or((0, 0))
        };
        let read = |(at, size): (u64, u64), offset: u64, bytes: usize| -> Option<Vec<u8>> {
            if at == 0 || offset + bytes as u64 > size || !crate::texture::committed((at + offset) as *const u8, bytes) {
                return None;
            }
            // SAFETY: committed bytes of title memory, copied out.
            Some(unsafe { std::slice::from_raw_parts((at + offset) as *const u8, bytes) }.to_vec())
        };
        fn words<const N: usize>(b: &[u8]) -> [u32; N] {
            std::array::from_fn(|i| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]))
        }
        let lights_at = handle(ResourceType::Srv, 0, 0);
        let (lights, objects) = (lies(lights_at), lies(handle(ResourceType::Srv, 0, 14)));
        // The others, in the order of `lamps::PARTS`.
        let rest = [(ResourceType::Srv, 0, 14), (ResourceType::Srv, 1, 16), (ResourceType::Srv, 0, 26), (ResourceType::Cbv, 2, 4), (ResourceType::Srv, 0, 20), (ResourceType::Srv, 0, 104)]
            .map(|(kind, slot, register)| handle(kind, slot, register));
        let [_, own, pictures, material, frame, exposed] = rest.map(lies);
        let given = || {
            let object = words::<1>(&read(own, 0x14, 4)?)[0];
            let record = words::<12>(&read(objects, u64::from(object) * 48, 48)?);
            let entry = record[4] >> 16;
            let light = words::<6>(&read(lights, u64::from(entry) * lamps::LIGHT as u64, lamps::LIGHT)?);
            let [day, night] = words::<2>(&read(material, 0x18, 8)?).map(f32::from_bits);
            let dark = f32::from_bits(words::<1>(&read(frame, 0x628, 4)?)[0]);
            let Some(Root::Constants(c)) = self.roots[0].get(4) else { return None };
            let pictures = words::<8>(&read(pictures, u64::from(*c.get(1)?), 32)?);
            let exposure = words::<4>(&read(exposed, 0, 16)?);
            let c = u64::from(*c.get(1)?);
            Some((Lamp { object, record, entry, light, strength: [day, night, dark], pictures, exposure }, c))
        };
        let named = |at: Option<u64>, (from, bytes): (u64, u64)| {
            let at = at?;
            let (_, which) = self.heap_of(at)?;
            let heap = crate::descriptor::heap(self.heaps[which] as This);
            let (index, twin) = (heap.index(at)?, heap.metal()?);
            if twin.needs_mirror(index, at) {
                return Some(Named::Waits);
            }
            let there = crate::metal::memory::translate(from, bytes)?.gpu;
            Some(if twin.gpu_at(index) == Some(there) { Named::There } else { Named::Elsewhere })
        };
        let given = given();
        let at = |table: (u64, u64), offset: u64, bytes: usize| if table.0 == 0 { (0, 0) } else { (table.0 + offset, bytes) };
        let places = given.as_ref().map_or([(0, 0); 7], |(l, c)| {
            [
                at(lights, u64::from(l.entry) * lamps::LIGHT as u64, lamps::LIGHT),
                at(objects, u64::from(l.object) * 48, 48),
                at(own, 0, 32),
                at(pictures, *c, 32),
                at(material, 0x18, 8),
                at(frame, 0x628, 4),
                at(exposed, 0, 16),
            ]
        });
        let tables = [lights, objects, own, pictures, material, frame, exposed];
        let handles = [lights_at, rest[0], rest[1], rest[2], rest[3], rest[4], rest[5]];
        let parts = std::array::from_fn(|i| (places[i], named(handles[i], tables[i]).unwrap_or(Named::Elsewhere)));
        let table = || read(lights, 0, (lights.1 as usize).min(lamps::LIGHT * lamps::LIGHTS)).unwrap_or_default();
        lamps::drawn([lights, objects, pictures, exposed], parts, given.map(|(l, _)| l), material.0, table);
    }

    /// Copies the dword of title memory at `va` to `to` on the GPU.
    fn copy_word_out(&mut self, va: u64, to: (crate::metal::Handle, u64)) {
        let Some(from) = self.translate_cached(va, 4).filter(|p| p.left >= 4) else { return };
        self.current.stream.copy((from.handle, from.offset), to, 4);
        self.current.stream.fix_place(0, 1, va, 4);
    }

    /// Clears or scales the 3D ray-traced alpha-light volume right after
    /// `CS_SpatialFilterAlpha` (`VICTORY_ALPHA_LIGHT`, matching `draw::State::alpha_light`).
    fn alpha_light(&mut self, p: &crate::pipeline::metal::MetalPipeline) {
        use victory_shader::native::ResourceType;
        if !crate::pipeline::alpha_light(self.pipeline as This) {
            return;
        }
        let Some(mode) = crate::alpha_light::mode() else { return };
        let Some((shader, _)) = p.stages.first() else { return };
        let Some(translated) = shader.translated() else { return };
        let (slot, offset) = crate::alpha_light::VOLUME;
        let used = translated.used.iter().any(|u| {
            u.kind == ResourceType::Uav && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
        });
        if !used {
            return;
        }
        let Some(Root::Table(table)) = self.roots[1].get(usize::from(slot)) else { return };
        let Some(at) = self.lighting_slot(*table, u64::from(offset) * 4) else { return };
        let Some(pin) = crate::descriptor::view(at) else { return };
        let placed = crate::descriptor::host::placed_texture(&pin);
        self.alpha_volume(placed.as_ref().unwrap_or(&pin), mode);
    }

    fn alpha_volume(&mut self, view: &crate::descriptor::View, mode: crate::alpha_light_set::Mode) {
        use crate::alpha_light_set::FORMAT;
        let &crate::descriptor::View::Unordered(r, _, desc) = view else { return };
        let volume = r as This;
        let Some(t) = crate::metal::texture::texture(volume) else { return };
        if t.kind != crate::metal::texture::kind::THREE || t.drop != 0 || !format::shader_writable(t.format) {
            return;
        }
        // This override intentionally processes the whole base level.
        // Do not redirect a subset, another output, or a changed layout
        // to that level. The packed radiance can be addressed as R32_UINT.
        if let Some([dxgi, dim, mip, first, count, ..]) = desc
            && (!matches!(dxgi, 0 | FORMAT | 42)
                || !matches!(dim, 0 | 8)
                || mip != 0
                || first != 0
                || (count != 0 && count < t.depth_or_layers))
        {
            return;
        }
        let radiance = format::mtl::RG11B10_FLOAT;
        if t.format != radiance {
            // The underlying Metal texture can have another layout if a
            // different resource named this memory first. A float kernel
            // must see the typed view, never an integer texture handle.
            let Some((_, d)) = crate::resource::texture_memory(volume) else { return };
            if (d.format != FORMAT && !desc.is_some_and(|v| v[0] == FORMAT))
                || crate::resource::element(d.format) != Some((4, 1))
            {
                return;
            }
        }
        let t = crate::metal::texture::with_shader_write(t);
        if t.usage & 2 == 0 {
            return;
        }
        let handle = if t.format == radiance {
            t.handle
        } else {
            let Some(typed) = t.view((radiance, t.kind, 0, 1, 0, 1, 0)) else { return };
            typed.handle
        };
        let (op_mode, values) = match mode {
            crate::alpha_light_set::Mode::Clear => (7u64, [0u32; 4]),
            crate::alpha_light_set::Mode::Scale(s) => (10u64, [s.to_bits(), 0, 0, 0]),
        };
        self.current.stream.clear_uav(
            op_mode,
            handle,
            0,
            u64::from(t.width) | (u64::from(t.height) << 32),
            u64::from(t.depth_or_layers.max(1)),
            values,
        );
        self.current.keep.push(t);
    }
}

/// A render-target or depth record's attachment: its texture (or a view in
/// the record's format), level and slice, with the texture and its level's size.
/// The level, first slice (or 3D depth plane) and slice count a render target
/// view (`depth` false) or depth view description names: `words` as
/// [`RtvRecord::key`] gives them (described flag, then the view).
fn view_subresources(words: &[u32; 7], depth: bool, total_slices: u32) -> (u32, u32, u32) {
    let total = total_slices.max(1);
    if words[0] == 0 {
        return (0, 0, total);
    }
    let count = |raw: u32, first: u32| {
        let avail = total.saturating_sub(first).max(1);
        if raw == 0 || raw == u32::MAX { avail } else { raw.min(avail) }
    };
    if depth {
        // D3D12_DEPTH_STENCIL_VIEW_DESC: format, dimension, flags, then
        // 1D and 2D (mip), 1D and 2D arrays (mip, first slice, slices),
        // 2D multisample (nothing), its array (first slice, slices).
        return match words[2] {
            2 | 4 => (words[4], words[5], count(words[6], words[5])),
            5 => (0, 0, 1),
            6 => (0, words[4], count(words[5], words[4])),
            _ => (words[4], 0, 1),
        };
    }
    // D3D12_RENDER_TARGET_VIEW_DESC: format, dimension, then 1D (mip),
    // 2D (mip, plane), 1D and 2D arrays and 3D (mip, first slice or depth
    // plane, slices), 2D multisample (nothing), its array (first slice, slices).
    match words[2] {
        3 | 5 | 8 => (words[3], words[4], count(words[5], words[4])),
        6 => (0, 0, 1),
        7 => (0, words[3], count(words[4], words[3])),
        _ => (words[3], 0, 1),
    }
}

#[cfg(test)]
fn view_level_and_slice(words: &[u32; 7], depth: bool) -> (u32, u32) {
    let (level, slice, _) = view_subresources(words, depth, 1);
    (level, slice)
}

/// Render target and depth views refused for naming a level or slice their
/// texture has not (a pass with one faults the GPU).
static OUT_OF_RANGE_VIEWS: AtomicU64 = AtomicU64::new(0);

fn attachment(r: &RtvRecord, depth: bool) -> Option<(Attachment, Arc<MetalTexture>, (u32, u32), u32, u64)> {
    let t = crate::metal::texture::texture(r.resource)?;
    let (_, words) = r.key();
    let (described, format) = (words[0] != 0, words[1]);
    // Probe level first so 3D depth-plane count uses that mip's depth.
    let (level_probe, _, _) = view_subresources(&words, depth, 1);
    let slices = if t.kind == crate::metal::texture::kind::THREE {
        t.depth_or_layers.checked_shr(level_probe).unwrap_or(0).max(1)
    } else {
        t.depth_or_layers.max(1)
    };
    let (level, slice, slice_count) = view_subresources(&words, depth, slices);
    // Metal renders only into textures made to be rendered into.
    if t.usage & 4 == 0 {
        if OUT_OF_RANGE_VIEWS.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(depth, ?words, usage = t.usage, "metal: a target view of a texture not made for rendering");
        }
        return None;
    }
    if level >= t.mips.max(1) || slice >= slices {
        if OUT_OF_RANGE_VIEWS.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(depth, ?words, mips = t.mips, slices, "metal: a target view past its texture");
        }
        return None;
    }
    let view_format = if described && format != 0 && !format::has_depth(t.format) {
        format::pixel(crate::resource::pc_format(format))
    } else {
        t.format
    };
    // mac (`VICTORY_METAL_R8_ATOMICS`): the format a target kept wide has.
    let view_format = if t.wide_r8() { crate::metal::wide_r8::view_format(view_format)? } else { view_format };
    let texture = if view_format == t.format {
        t.handle
    } else {
        let view_slices = if t.kind == crate::metal::texture::kind::THREE { 1 } else { t.depth_or_layers.max(1) };
        t.view((view_format, t.kind, 0, t.mips, 0, view_slices, 0))?.handle
    };
    let size = ((t.width >> level).max(1), (t.height >> level).max(1));
    Some((Attachment { texture, level: level as u16, slice: slice as u16, load: 0, store: 0 }, t, size, slice_count, view_format))
}

/// The smaller of two sizes in each dimension, (0, 0) taken as none yet.
fn smallest(a: (u32, u32), b: (u32, u32)) -> (u32, u32) {
    if a == (0, 0) { b } else { (a.0.min(b.0), a.1.min(b.1)) }
}

/// The console's rectangle lists: three corners each, the fourth added by
/// the pipeline's geometry program.
const RECTANGLE_LIST: u32 = 17;

/// `D3D_PRIMITIVE_TOPOLOGY` as `MTLPrimitiveType`. The console's triangle
/// fans, line loops, quads and quad strips are drawn as triangle lists, as
/// the D3D12 path draws them; rectangle lists only through a pipeline with a
/// geometry program ([`Recording::geometry_draw`]).
fn primitive(topology: u32) -> Option<u64> {
    match topology {
        1 => Some(0),
        2 => Some(1),
        3 => Some(2),
        4 | 6 | 18 | 19 | 20 => Some(3),
        5 => Some(4),
        _ => None,
    }
}

fn list_uploads(this: This) -> Vec<Arc<super::Upload>> {
    // SAFETY: called from the list's own methods.
    let list = unsafe { &*this.cast::<List>() };
    list.uploads.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

extern "system" fn close(this: This) -> crate::object::HRESULT {
    // mac: a probe of the frame's path (`VICTORY_DEBUG_DELAY_US`; one load without it).
    crate::debug_delay::here(crate::debug_delay::Place::Close);
    // mac: the threads that close lists (`VICTORY_METAL_FRAME_THREAD=1`, log only).
    crate::metal::frame_thread::closed();
    let uploads = list_uploads(this);
    let mut put_off = false;
    with_state(this, |r| {
        put_off = std::mem::take(&mut r.put_off_any);
        // mac (`VICTORY_ARGS_PLAN`, log only): the list's calls made by the plan.
        plan::count(std::mem::take(&mut r.planned));
        r.close_with(uploads);
    });
    // mac: the slots put off are made here when nothing holds them up, outside the list's lock (`VICTORY_MIRROR_PUT_OFF=1`).
    if put_off {
        crate::descriptor::sync_put_off_at_close();
    }
    crate::object::S_OK
}

extern "system" fn reset(this: This, _allocator: This, pipeline: This) -> crate::object::HRESULT {
    // Drop the list's upload references; any segments already submitted retain
    // their own `Arc<Upload>` clones until the GPU finishes running them.
    // SAFETY: called from the list's own methods.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    let old = std::mem::take(&mut *uploads.lock().unwrap_or_else(|e| e.into_inner()));
    // mac (`VICTORY_THREAD_PRIORITY=record`): the thread starts a recording; nothing without the switch.
    crate::title_recording();
    with_state(this, |r| {
        let arg_buf = std::mem::take(&mut r.arg_buf);
        let stage_args = std::mem::take(&mut r.stage_args);
        let (plan_changed, plan_places) = (std::mem::take(&mut r.plan_changed), std::mem::take(&mut r.plan_places));
        *r = Recording { arg_buf, stage_args, plan_changed, plan_places, ..Recording::with_pipeline(pipeline) };
    });
    // mac: `VICTORY_MASK_COUNT=1` (`crate::mask_count`): the list's mask is
    // full again, as the D3D12 host's reset says (the WinMac port's #77).
    if crate::mask_count::on() {
        crate::mask_count::reset(this, pipeline);
    }
    drop(old);
    crate::object::S_OK
}

extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> crate::object::HRESULT {
    reset(this, allocator, pipeline)
}

pub(super) fn sample_mask(this: This, mask: u64) {
    with_state(this, |r| r.lod_excluded = 15 ^ crate::mask_count::quad(mask));
}

extern "system" fn set_pipeline(this: This, pipeline: This) {
    with_state(this, |r| r.pipeline = pipeline as usize);
    if crate::mask_count::on() {
        crate::mask_count::pipeline(this, pipeline);
    }
}

extern "system" fn topology(this: This, topology: u32) {
    with_state(this, |r| r.topology = topology);
}

extern "system" fn viewports(this: This, count: u32, viewports: *const D3D12_VIEWPORT) {
    if viewports.is_null() {
        return;
    }
    // SAFETY: the title passes `count` viewports.
    let v = unsafe { std::slice::from_raw_parts(viewports, count.min(16) as usize) };
    with_state(this, |r| {
        r.viewports.clear();
        r.viewports.extend(v.iter().map(|v| [v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth]));
        r.pass_vp_dirty = true;
    });
}

extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
    if rects.is_null() {
        return;
    }
    // SAFETY: the title passes `count` rectangles.
    let v = unsafe { std::slice::from_raw_parts(rects, count.min(16) as usize) };
    with_state(this, |r| {
        r.scissors.clear();
        r.scissors.extend(v.iter().map(|s| {
            let (left, top) = (s.left.max(0) as u32, s.top.max(0) as u32);
            [left, top, (s.right.max(0) as u32).saturating_sub(left), (s.bottom.max(0) as u32).saturating_sub(top)]
        }));
        r.pass_sc_dirty = true;
    });
}

extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    // SAFETY: four floats, or null for ones.
    let f = if factor.is_null() { [1.0; 4] } else { unsafe { *factor } };
    with_state(this, |r| {
        r.blend = f;
        r.pass_blend_dirty = true;
    });
}

extern "system" fn stencil_ref(this: This, reference: u32) {
    with_state(this, |r| {
        r.stencil = reference;
        r.pass_sref_dirty = true;
    });
}

extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
    if heaps.is_null() {
        return;
    }
    // SAFETY: the title passes `count` heaps.
    let hs = unsafe { std::slice::from_raw_parts(heaps, count.min(2) as usize) };
    with_state(this, |r| {
        r.heaps = [0; 2];
        r.heap_spans = [None; 2];
        for &h in hs {
            if h.is_null() {
                continue;
            }
            let heap = crate::descriptor::heap(h);
            let i = usize::from(heap.samplers());
            r.heaps[i] = h as usize;
            r.heap_spans[i] = heap.metal_span();
        }
    });
}

fn set_root(this: This, compute: bool, slot: u32, root: Root) {
    with_state(this, |r| {
        let roots = &mut r.roots[usize::from(compute)];
        if roots.len() <= slot as usize {
            roots.resize(slot as usize + 1, Root::None);
        }
        roots[slot as usize] = root;
    });
}

extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    set_root(this, true, slot, Root::Table(handle));
}

extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    set_root(this, false, slot, Root::Table(handle));
}

fn constants(this: This, compute: bool, slot: u32, values: &[u32], offset: u32) {
    with_state(this, |r| {
        let roots = &mut r.roots[usize::from(compute)];
        if roots.len() <= slot as usize {
            roots.resize(slot as usize + 1, Root::None);
        }
        let mut c = match std::mem::take(&mut roots[slot as usize]) {
            Root::Constants(c) => c,
            _ => Vec::new(),
        };
        let end = offset as usize + values.len();
        if c.len() < end {
            c.resize(end, 0);
        }
        c[offset as usize..end].copy_from_slice(values);
        roots[slot as usize] = Root::Constants(c);
    });
}

extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
    constants(this, true, slot, &[value], offset);
}

extern "system" fn graphics_constant(this: This, slot: u32, value: u32, offset: u32) {
    constants(this, false, slot, &[value], offset);
}

extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    if !values.is_null() {
        // SAFETY: the title passes `count` values.
        constants(this, true, slot, unsafe { std::slice::from_raw_parts(values, count as usize) }, offset);
    }
}

extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    if !values.is_null() {
        // SAFETY: the title passes `count` values.
        constants(this, false, slot, unsafe { std::slice::from_raw_parts(values, count as usize) }, offset);
    }
}

extern "system" fn compute_view(this: This, slot: u32, address: u64) {
    set_root(this, true, slot, Root::View(address));
}

extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
    set_root(this, false, slot, Root::View(address));
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    // SAFETY: an index view or null.
    let v = (!view.is_null()).then(|| unsafe { view.read_unaligned() });
    with_state(this, |r| r.index = v.map(|v| (v.address, v.size, v.format)));
}

extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    // Translated vertex programs fetch from memory themselves; pipelines
    // with input layouts read these.
    with_state(this, |r| {
        for i in 0..count {
            let slot = (start + i) as usize;
            if slot < r.vertex.len() {
                // SAFETY: the title passes `count` views, or null to unbind.
                let next = (!views.is_null()).then(|| unsafe { views.add(i as usize).read_unaligned() });
                r.vertex[slot] = next;
                r.pass_vb_valid &= !(1u32 << slot);
            }
        }
    });
}

extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let mut colors = Vec::with_capacity(count.min(8) as usize);
    for i in 0..count.min(8) as usize {
        let handle = if handles.is_null() {
            0
        } else if one_range != 0 {
            // SAFETY: the first handle; the others follow at the RTV step.
            unsafe { *handles + i as u64 * 128 }
        } else {
            // SAFETY: the title passes `count` handles.
            unsafe { *handles.add(i) }
        };
        colors.push(crate::descriptor::rtv_record(handle));
    }
    // SAFETY: a depth handle or null.
    let depth = (!depth.is_null()).then(|| crate::descriptor::dsv_record(unsafe { *depth })).flatten();
    with_state(this, |r| {
        r.colors = colors;
        r.depth = depth;
    });
}

impl Recording {
    /// Whether a draw of the bound pipeline's rectangle lists that is not
    /// indexed goes through its vertex program for them.
    fn rectangles_by_vertices(&mut self) -> bool {
        self.topology == RECTANGLE_LIST
            && crate::pipeline::metal_pipeline(self.pipeline as This).is_some_and(|p| p.rect_vertex.is_some())
            && self.rects_by_vertices()
    }

    /// DrawInstanced.
    fn draw(&mut self, vertices: u32, instances: u32, first: u32, first_instance: u32) {
        if self.topology == RECTANGLE_LIST
            && crate::pipeline::metal_pipeline(self.pipeline as This).is_some_and(|p| !p.rect_inputs.is_empty())
        {
            let rects = vertices / 3;
            if rects > 0 && instances > 0 && self.bind_draw_rects(Some((rects, first))).is_some() {
                self.current.stream.draw(3, 0, rects * 6, instances, first_instance);
            }
            return;
        }
        let Ok(geometry) = self.geometry_draw() else {
            return;
        };
        let Some(kind) = primitive(self.topology).or(geometry.map(|_| 3)) else {
            return;
        };
        let small = if geometry.is_none() && first_instance == 0 && small_passes::on() {
            self.small_pass(vertices, instances, first)
        } else {
            small_passes::Small::No
        };
        if small == small_passes::Small::Kernel {
            return;
        }
        self.rect_draw = geometry.is_some() && self.rectangles_by_vertices();
        let bound = self.bind_draw();
        if std::mem::take(&mut self.rect_draw) {
            if bound.is_some() && vertices >= 3 && instances > 0 {
                self.current.stream.draw(3, 0, vertices / 3 * 6, instances, first_instance);
            }
        } else if let Some(p) = bound {
            match geometry {
                Some(sizes) => self.current.stream.draw_geometry(sizes, None, vertices, instances, first, 0, first_instance),
                None => {
                    let draw = |stream: &mut crate::metal::Stream| stream.draw(kind, first, vertices, instances, first_instance);
                    if !self.keep_wire(p, false, &draw) {
                        draw(&mut self.current.stream);
                        if small == small_passes::Small::Pass {
                            self.current.stream.small_pass_left();
                        }
                    }
                }
            }
        }
    }

    /// Whether the draw goes through the pipeline's geometry program (its
    /// sizes), the input being triangles: a rectangle list, or a triangle
    /// list for a pipeline that has one. `None` for other draws; a
    /// rectangle list without a geometry program is dropped (counted).
    fn geometry_draw(&self) -> Result<Option<crate::metal::stream::GeometrySizes>, ()> {
        let sizes = crate::pipeline::metal_pipeline(self.pipeline as This).and_then(|p| p.geometry);
        match (self.topology, sizes) {
            (RECTANGLE_LIST, None) => Err(()),
            (RECTANGLE_LIST, Some(s)) => Ok(Some(s)),
            (t, Some(s)) if primitive(t) == Some(3) => Ok(Some(s)),
            _ => Ok(None),
        }
    }
}

/// Whether a draw may run as its pipeline's pull variant (`VICTORY_METAL_MESH_PULL`): a mesh draw of
/// the shape the pull takes (`pullable`). mac (`VICTORY_WIRE_OVERLAY=1`): but for one of a pipeline that
/// has an overlay variant (`wire`: only with that switch): pulled, its arguments would be the compute
/// form's and its vertices would live in the scratch ring for its own pass alone, so it could not be drawn
/// again behind it (an owner's run of 22 December: the title's wires are 218 to 278 direct mesh draws a
/// frame of one pipeline, all pulled, none kept).
fn may_pull(pullable: bool, mesh: bool, wire: bool) -> bool {
    pullable && mesh && !wire
}

extern "system" fn draw(this: This, vertices: u32, instances: u32, first: u32, first_instance: u32) {
    super::count_draw();
    super::count_masked(this);
    with(this, |r| r.draw(vertices, instances, first, first_instance));
}

extern "system" fn draw_indexed(this: This, indices: u32, instances: u32, first: u32, base: i32, first_instance: u32) {
    super::count_draw();
    super::count_masked(this);
    with(this, |r| {
        let Ok(geometry) = r.geometry_draw() else {
            return;
        };
        let Some(kind) = primitive(r.topology).or(geometry.map(|_| 3)) else {
            return;
        };
        let Some((address, size, format)) = r.index else { return };
        crate::metal::pages::name_holding(address, u64::from(size));
        // R16_UINT (57) or R32_UINT (42).
        let wide = format == 42;
        let Some(place) = r.translate_cached(address, u64::from(size)) else { return };
        if let Some(bound_pipeline) = r.bind_draw() {
            match geometry {
                // The converter's emulation reads the indices from their
                // start, at the first index.
                Some(sizes) => {
                    let indices_at = crate::metal::stream::GeometryIndices { wide, address: place.gpu };
                    r.current.stream.draw_geometry(sizes, Some(indices_at), indices, instances, first, base, first_instance);
                    r.current.stream.fix_gpu(1, address, u64::from(size));
                }
                None => {
                    let skip = u64::from(first) * if wide { 4 } else { 2 };
                    let offset = place.offset + skip;
                    let draw = |s: &mut crate::metal::Stream| {
                        s.draw_indexed(kind, indices, wide, (place.handle, offset), instances, base, first_instance);
                        s.fix_place(3, 4, address + skip, u64::from(size).saturating_sub(skip).max(1));
                    };
                    // mac (`VICTORY_WIRE_OVERLAY`).
                    if r.keep_wire(bound_pipeline, false, &draw) {
                        return;
                    }
                    draw(&mut r.current.stream);
                }
            }
        }
    });
}

extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
    super::count_draw();
    super::count_masked(this);
    with(this, |r| {
        if let Some((p, pulled)) = r.bind_mesh(y == 1 && z == 1 && x <= 65535).filter(|(p, _)| p.mesh) {
            // mac: a direct draw gets its merged arguments too, so the bridge
            // can run a run of them as one draw (`merge_direct`). Groups in x
            // alone: the merged grid is one-dimensional.
            // (A pulled draw runs through its compute form instead:
            // VICTORY_METAL_MESH_PULL.)
            if !pulled && r.keep_wire(p, false, &|s| s.draw_mesh([x, y, z], p.threads)) {
                return;
            }
            if y == 1 && z == 1 && !pulled && p.wire.is_none() && merge_direct() {
                r.merge_args();
            }
            r.current.stream.draw_mesh([x, y, z], p.threads);
        }
    });
}

extern "system" fn dispatch_mesh_x(this: This, x: u32, _flags: u64, _indirect: u64, _payload: u64) {
    dispatch_mesh(this, x, 1, 1);
}

/// With `VICTORY_MERGE_DRAWS=1`, whether direct mesh draws (`DispatchMesh`)
/// are merged as indirect ones are: each is recorded with its merged
/// pipeline's arguments, and the bridge runs a run of them (one pipeline,
/// only their user data changing, nothing but arguments between) as one
/// draw whose draw table it fills from the groups in the stream. On unless
/// `VICTORY_MERGE_DIRECT=0`. On an M1 Max a mesh draw costs about 4 us of
/// GPU time by itself (`tools/macos/mesh-probe.sh gap`), and a run of
/// 9 December had 1,560 direct mesh draws a frame in 640 such runs.
fn merge_direct() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::pipeline::merge_draws() && !std::env::var("VICTORY_MERGE_DIRECT").is_ok_and(|v| v.trim() == "0");
        if on {
            tracing::info!("VICTORY_MERGE_DRAWS=1: runs of direct mesh draws run as one draw of the merged pipeline too (VICTORY_MERGE_DIRECT=0 leaves them)");
        }
        on
    })
}

/// Whether a dispatch with title pipeline `pipeline` is held back, as the
/// D3D12 path holds it (`State::execute_indirect`, `State::dispatch`): the
/// acceleration-structure builder's in a frame it does not run whole
/// (`crate::pipeline::held_back`; partial runs leave garbage bounds in title
/// memory), and ray passes with nothing to trace.
fn held_back(pipeline: This) -> bool {
    crate::pipeline::held_back(pipeline) || crate::pipeline::ray_pass_left_out(pipeline, false)
}

fn dispatch_with(this: This, asked: [u32; 3], flags: u32) {
    with(this, |r| r.dispatch(asked, flags));
}

impl Recording {
    /// A dispatch, its size in threads where `flags` has 0x20.
    fn dispatch(&mut self, asked: [u32; 3], flags: u32) {
        let r = self;
        if held_back(r.pipeline as This) {
            return;
        }
        let (mut form, mut groups, mut threads) = (None, asked, [0; 3]);
        // Flag 0x20: counted in threads, not groups (as `draw::State::dispatch_x`).
        if flags & 0x20 != 0 {
            match crate::pipeline::metal_counted(r.pipeline as This) {
                crate::pipeline::MetalCounted::Groups => {}
                crate::pipeline::MetalCounted::Form(p, group) => {
                    form = Some(p);
                    threads = asked;
                    groups = std::array::from_fn(|i| asked[i].div_ceil(group[i]));
                }
                crate::pipeline::MetalCounted::Missing(why) => {
                    crate::pipeline::stop_builder(why);
                    return;
                }
            }
        }
        let Some(p) = crate::metal::metal()
            .and(form.or_else(|| crate::pipeline::metal_pipeline(r.pipeline as This)))
            .filter(|p| p.compute)
        else {
            // mac: counted for the frame line, as a draw is (`bind_draw_with`).
            crate::pipeline::note_left_out(r.pipeline as This);
            return;
        };
        r.note_hair_tables(p);
        r.flush_pending_clears(ClearWhy::Dispatch);
        r.end_pass();
        r.thread_counts = threads;
        r.pending_twin_uses.clear();
        let heaps = r.heap_handles();
        let mut args = std::mem::take(&mut r.arg_buf);
        let mut arg_fixes = std::mem::take(&mut r.arg_fixes);
        let ok = r.arguments_into(p, 0, true, &mut args, &mut arg_fixes);
        r.thread_counts = [0; 3];
        if !ok {
            r.arg_buf = args;
            r.arg_fixes = arg_fixes;
            return;
        }
        // `XboxBvhBuilder.dll` copy/init kernel `c42a31951201f9a0`: copies 16-byte chunks
        // from `src` (words[16..18]) to `dst` (words[18..20]) and resets the root AABB only
        // when `flag` (words[21]) != 0. When `src == dst && flag == 0` it is a pure self-copy
        // no-op that otherwise burns ~13 ms/frame running the page-table loop.
        if p.stages.len() == 1
            && p.stages[0].0.hash == "c42a31951201f9a0"
            && arg_fixes.is_empty()
            && args.len() >= 88
        {
            let w = |i: usize| u32::from_le_bytes(args[i * 4..i * 4 + 4].try_into().unwrap());
            let src_lo = w(16);
            let src_hi = w(17) & 0xffff;
            let dst_lo = w(18);
            let dst_hi = w(19) & 0xffff;
            let flag = w(21);
            if src_lo == dst_lo && src_hi == dst_hi && flag == 0 {
                r.arg_buf = args;
                r.arg_fixes = arg_fixes;
                return;
            }
        }
        r.apply_pending_twin_uses();
        r.wave_dry_dispatch(p, &[]);
        r.init_probe_rays(p);
        r.glass_mask(p, Some(groups));
        r.current.stream.dispatch(p.handle, p.threads, heaps, &args, groups);
        r.current.stream.fix_bytes(&arg_fixes);
        if p.barrier_after {
            r.current.stream.barrier();
        }
        r.arg_buf = args;
        r.arg_fixes = arg_fixes;
        r.ambient(p);
        r.alpha_light(p);
        r.cull_counts(p);
        r.blur_read(p);
    }
}

/// mac: `VICTORY_METAL_INT_CLEARS=1` (off by default): a render target of an
/// integer format is cleared with integers. `ClearRenderTargetView`
/// saturates its floats to the format, so R32_UINT cleared to +inf is all
/// ones ("nothing in front"); as a load action's colour it did not land so,
/// and a clear of rectangles wrote the floats' bits. From WinMac
/// (`WINMAC_METAL_INT_CLEARS`, `list/metal.rs` at d58509e, GPL-3.0-or-later),
/// which saw a depth-of-field pass draw large blocks.
fn int_clears() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_METAL_INT_CLEARS"))
}

/// Whether the first such clear was logged already.
fn said_int_clear() -> bool {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    SAID.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// Which of the bridge's clear programs writes a view of `view_format`: 0
/// float, 1 unsigned, 2 signed (after its base mode).
fn int_kind(view_format: u64) -> u64 {
    use format::mtl::*;
    match view_format {
        R8_UINT | R16_UINT | R32_UINT | RG8_UINT | RG16_UINT | RG32_UINT | RGBA8_UINT | RGBA16_UINT | RGBA32_UINT | RGB10A2_UINT => 1,
        R8_SINT | R16_SINT | R32_SINT | RG8_SINT | RG16_SINT | RG32_SINT | RGBA8_SINT | RGBA16_SINT | RGBA32_SINT => 2,
        _ => 0,
    }
}

/// A clear colour as the four words the clear program of `kind` writes:
/// float bits, or integers as D3D converts them (saturating, NaN as 0).
fn clear_words(colour: [f32; 4], kind: u64) -> [u32; 4] {
    match kind {
        1 => colour.map(|c| c as u32),
        2 => colour.map(|c| (c as i32) as u32),
        _ => colour.map(f32::to_bits),
    }
}

/// A texture array view already starts at its requested slice. A 3D
/// view starts at plane zero, so carry the origin with the kernel mode.
/// Older readers reject an unknown mode before encoding any writes.
fn clear_texture_mode(kind: u64, first: u32, component: u64) -> u64 {
    use crate::metal::texture::kind;
    match kind {
        kind::THREE => (7 + component) | (u64::from(first) << 32),
        kind::TWO_ARRAY => 4 + component,
        _ => 1 + component,
    }
}

extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    super::count_dispatch();
    dispatch_with(this, [x, y, z], 0);
}

extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    super::count_dispatch();
    dispatch_with(this, [x, y, z], flags);
}

extern "system" fn barrier(this: This, count: u32, barriers: *const super::Barrier) -> u32 {
    barrier_for(this, count, barriers, false)
}

/// [`barrier`]; `groups`: for the enhanced call ([`barrier_groups`]), which
/// gives no list. `why` (log only, `crate::metal::barrier_stats`): the
/// reasons the barrier recorded is one for no resource.
fn barrier_for(this: This, count: u32, barriers: *const super::Barrier, groups: bool) -> u32 {
    use crate::metal::barrier_stats::why as reason;
    let mut syncs: Vec<(Arc<MetalTexture>, bool)> = Vec::new();
    let mut touched: Vec<This> = Vec::new();
    let mut global_barrier = count == 0 || barriers.is_null();
    let mut why = match (global_barrier, groups) {
        (false, _) => 0,
        (true, false) => reason::COUNT_ZERO,
        (true, true) => reason::BARRIER_GROUPS,
    };
    let mut need_barrier = global_barrier;
    if count > 0 && !barriers.is_null() {
        const BEGIN_ONLY: u32 = 1;
        const UAV: u32 = 0x8;
        // Pure texture read-only states (excluding COMMON=0, buffer-only states
        // VERTEX/INDEX/STREAM_OUT/INDIRECT_ARGUMENT, write states, and raytracing AS).
        const TEXTURE_READ_ONLY: u32 = 0x20 | 0x40 | 0x80 | 0x800 | 0x2000;
        let pure_tex_read = |s: u32| s != 0 && (s & !TEXTURE_READ_ONLY) == 0;
        // SAFETY: the title passes `count` barriers.
        let list = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        for b in list {
            if b.flags & BEGIN_ONLY != 0 {
                continue;
            }
            if b.kind != 0 {
                // Aliasing (1) or UAV (2) barrier.
                need_barrier = true;
                if b.kind == 1 || b.first.is_null() {
                    global_barrier = true;
                    why |= if b.kind == 1 { reason::ALIASING } else { reason::UAV_NULL };
                } else {
                    touched.push(b.first);
                }
                continue;
            }
            let before = ((b.second >> 32) as u32) & 0x01ff_ffff;
            let after = (b.last as u32) & 0x01ff_ffff;
            if pure_tex_read(before) && pure_tex_read(after) {
                continue;
            }
            need_barrier = true;
            if b.first.is_null() {
                global_barrier = true;
                why |= reason::TRANSITION_NULL;
                continue;
            }
            touched.push(b.first);
            let before_uav = before & UAV != 0;
            let after_uav = after & UAV != 0;
            if before_uav != after_uav
                && let Some(t) = crate::metal::texture::texture(b.first)
                && format::has_depth(t.format)
                && t.depth_twin().is_some()
            {
                let to_depth = before_uav && !after_uav;
                static LOG_TWIN: AtomicU64 = AtomicU64::new(0);
                if LOG_TWIN.fetch_add(1, Ordering::Relaxed) < 12 {
                    tracing::warn!(
                        to_depth,
                        before = format_args!("{before:#x}"),
                        after = format_args!("{after:#x}"),
                        console = t.console_format,
                        fmt = t.format,
                        w = t.width,
                        h = t.height,
                        "metal: depth twin sync"
                    );
                }
                syncs.push((t, to_depth));
                global_barrier = true;
                why |= reason::DEPTH_TWIN;
            }
        }
    }
    crate::metal::barrier_stats::call(need_barrier, global_barrier, why);
    if !need_barrier && syncs.is_empty() {
        return 0;
    }
    with_state(this, |r| r.barrier_recorded(global_barrier, need_barrier, &touched, syncs));
    0
}

/// Native Metal depth synchronization for grouped barriers. Adapted from
/// sahib453/WinMac #652 (aa76840395df, GPL-3.0). Preserve the existing full
/// barrier, including its pending-clear behavior when no copy is required.
/// The ordinary transition path above already handles the ungrouped form.
/// ZverDVD 0.6.5 / WinMac 78110c5b also recognize the second leg of a
/// handoff through NO_ACCESS. Keep the existing volume, split, discard,
/// alignment and allocation checks for both routes.
///
/// # Safety
/// Non-null, in-bounds arrays must have count live D3D12_BARRIER_GROUPs
/// and their declared texture records. Raw resources are borrowed.
unsafe fn visit_group_depth_candidates(count: u32, groups: *const u8, mut visit: impl FnMut(This)) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_GROUP,
        D3D12_BARRIER_SYNC_SPLIT, D3D12_BARRIER_TYPE_TEXTURE, D3D12_TEXTURE_BARRIER, D3D12_TEXTURE_BARRIER_FLAG_DISCARD,
    };
    const _: () = {
        assert!(std::mem::size_of::<D3D12_BARRIER_GROUP>() == 16);
        assert!(std::mem::size_of::<D3D12_TEXTURE_BARRIER>() == 64);
        assert!(std::mem::offset_of!(D3D12_TEXTURE_BARRIER, pResource) == 24);
        assert!(std::mem::size_of::<This>() == 8);
    };
    if groups.is_null() || count > 256 {
        return;
    }
    let uav = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0;
    let none = D3D12_BARRIER_ACCESS_NO_ACCESS.0;
    // Depth read, shader resource, copy source and resolve source.
    const READS: u32 = 0x40 | 0x80 | 0x800 | 0x2000;
    for i in 0..count as usize {
        // SAFETY: live group array as above, no alignment required.
        let g = unsafe { groups.cast::<D3D12_BARRIER_GROUP>().add(i).read_unaligned() };
        if g.Type != D3D12_BARRIER_TYPE_TEXTURE || g.NumBarriers == 0 || g.NumBarriers > 4096 {
            continue;
        }
        // SAFETY: only the texture member is used for texture groups.
        let records = unsafe { g.Anonymous.pTextureBarriers };
        if records.is_null() {
            continue;
        }
        for j in 0..g.NumBarriers as usize {
            // SAFETY: the texture array has g.NumBarriers records. Read only
            // scalar fields. The resource is borrowed, never a host COM object.
            let resource = unsafe {
                let p = records.add(j);
                let before = (&raw const (*p).AccessBefore).read_unaligned().0;
                let after = (&raw const (*p).AccessAfter).read_unaligned().0;
                let direct = before & (uav | none) == uav;
                let handed_on = before == none && (after as u32) & READS != 0;
                if !(direct || handed_on) || after & (uav | none) != 0 {
                    continue;
                }
                // A split begins without a consumer. A discarded map has no
                // previous contents to restore from its writable texture.
                if (&raw const (*p).SyncAfter).read_unaligned().0 & D3D12_BARRIER_SYNC_SPLIT.0 != 0
                    || (&raw const (*p).Flags).read_unaligned().0 & D3D12_TEXTURE_BARRIER_FLAG_DISCARD.0 != 0
                {
                    continue;
                }
                (&raw const (*p).pResource).cast::<This>().read_unaligned()
            };
            if !resource.is_null() && resource.is_aligned() {
                visit(resource);
            }
        }
    }
}

/// # Safety
/// As in visit_group_depth_candidates. The resources are live list arguments.
unsafe fn existing_group_twins(count: u32, groups: *const u8) -> Vec<(Arc<MetalTexture>, bool)> {
    let mut syncs: Vec<(Arc<MetalTexture>, bool)> = Vec::new();
    // SAFETY: the caller's contract. Only existing depth allocations
    // participate. Aliases to the same Metal allocation count once per call.
    unsafe {
        visit_group_depth_candidates(count, groups, |resource| {
            if let Some(t) = crate::metal::texture::existing_group_depth(resource)
                && !syncs.iter().any(|(other, _)| Arc::ptr_eq(other, &t))
            {
                syncs.push((t, true));
            }
        });
    }
    syncs
}

/// Enhanced barriers remain global. Opt in only to depth twin synchronization.
/// The older broad enhanced-barrier optimization remains disabled.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    use crate::metal::barrier_stats::why as reason;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var("VICTORY_DEPTH_TWIN_GROUPS").as_deref() == Ok("1")) {
        // SAFETY: same live groups, records and resources as the list method.
        let mut syncs = unsafe { existing_group_twins(count, groups) };
        if !syncs.is_empty() {
            with_state(this, |r| {
                // With no writable plane yet, only the submission prelude
                // can have a copy to do. Keep pending clears as before.
                syncs.retain(|(t, _)| {
                    if t.twin_newer().is_some() {
                        return true;
                    }
                    r.use_depth_twin(t, crate::metal::texture::DEPTH, false);
                    false
                });
                let why = if syncs.is_empty() { 0 } else { reason::DEPTH_TWIN };
                crate::metal::barrier_stats::call(true, true, reason::BARRIER_GROUPS | why);
                r.barrier_recorded(true, true, &[], syncs);
            });
            return;
        }
    }
    barrier_for(this, 0, std::ptr::null(), true);
}

extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const super::Rect) {
    let Some(record) = crate::descriptor::rtv_record(handle) else { return };
    // SAFETY: four floats.
    let colour = if color.is_null() { [0.0; 4] } else { unsafe { *color } };
    // SAFETY: `count` rects when non-null.
    let rects = if count > 0 && !rects.is_null() { unsafe { std::slice::from_raw_parts(rects, count as usize) } } else { &[] };
    with_state(this, |r| r.clear_target(&record, colour, rects));
}

extern "system" fn clear_dsv(this: This, handle: u64, flags: u32, depth: f32, stencil: u8, count: u32, rects: *const super::Rect) {
    let Some(record) = crate::descriptor::dsv_record(handle) else { return };
    // SAFETY: `count` rects when non-null.
    let rects = if count > 0 && !rects.is_null() { unsafe { std::slice::from_raw_parts(rects, count as usize) } } else { &[] };
    with_state(this, |r| {
        r.end_pass();
        if let Some((a, t, size, slice_count, view_format)) = attachment(&record, true) {
            if !rects.is_empty()
                && !(rects.len() == 1
                    && rects[0].left <= 0
                    && rects[0].top <= 0
                    && rects[0].right >= size.0 as i32
                    && rects[0].bottom >= size.1 as i32)
            {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::warn!(count = rects.len(), ?size, "metal: partial-rect clear_dsv cleared whole target"));
            }
            r.use_depth_twin(&t, crate::metal::texture::DEPTH, true);
            r.flush_kept_beside(record.resource, &a, &t, slice_count);
            let memory = r.clear_memory(record.resource);
            // Merge with an existing pending clear on the exact same DSV subresource
            // (e.g. separate depth clear followed by stencil clear).
            if let Some(i) = r.latest_clear(&t, &a, slice_count, true) {
                let prev = &mut r.pending_clears[i];
                prev.flags |= flags;
                if flags & 1 != 0 {
                    prev.dval = depth;
                }
                if flags & 2 != 0 {
                    prev.sval = stencil;
                }
            } else {
                r.pending_clears.push(PendingClear {
                    resource: record.resource,
                    a,
                    tex: t,
                    size,
                    slice_count,
                    view_format,
                    depth: true,
                    flags,
                    color: [0.0; 4],
                    dval: depth,
                    sval: stencil,
                    barrier: false,
                    past_pass: false,
                    memory,
                });
            }
        }
    });
}

extern "system" fn copy_buffer_region(this: This, dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64) {
    let (Some((to, _)), Some((from, _))) = (crate::resource::buffer_bytes(dst), crate::resource::buffer_bytes(src)) else {
        return;
    };
    copy_memory(this, to as u64 + dst_offset, from as u64 + src_offset, len, 0);
}

extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    if len == 0 {
        return;
    }
    with(this, |r| {
        let (to, from) = (crate::metal::memory::translate(dst, len), crate::metal::memory::translate(src, len));
        let (Some(to), Some(from)) = (to, from) else {
            return;
        };
        let bytes = len.min(to.left as u64).min(from.left as u64);
        if bytes == 0 {
            return;
        }
        r.end_pass();
        // Metal blit encoders execute copies strictly in order and automatically
        // synchronize via the bridge fence when switching to/from compute or render
        // encoders, so consecutive buffer copies coalesce into one blit encoder.
        r.current.stream.copy((from.handle, from.offset), (to.handle, to.offset), bytes);
        r.current.stream.fix_place(0, 1, src, bytes);
        r.current.stream.fix_place(2, 3, dst, bytes);
        r.current.gpu_writes.push((dst as usize, bytes as usize));
    });
    crate::lamp_log::copied(dst, len);
}

impl Recording {
    /// `ExecuteIndirect` of a signature of one argument (a draw, an indexed
    /// draw, a dispatch or a mesh dispatch, as the D3D12 path runs them),
    /// its records in title memory, clamped on the GPU before they run
    /// (`metal-bridge.sh`, as `crate::indirect` clamps them). False if it
    /// cannot run (counted as an indirect call dropped): other signatures,
    /// records or a count outside the wraps, geometry pipelines.
    fn indirect(&mut self, signature: This, max: u32, records: This, offset: u64, count: This, count_offset: u64) -> bool {
        use crate::metal::stream::Indirect;
        static WHY_LOG: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
        let topo = self.topology;
        let why = |idx: usize, msg: &str| -> bool {
            if WHY_LOG[idx].fetch_add(1, Ordering::Relaxed) < 3 {
                tracing::warn!(idx, msg, max, offset, count_null = count.is_null(), topology = topo, "metal: indirect dropped");
            }
            false
        };
        let Some((stride, [[kind, ..]])) = crate::signature::layout(signature) else {
            return why(0, "multi-arg or missing signature");
        };
        // D3D12's kinds: draw 0, indexed 1, dispatch 2 (105, the console's
        // single dispatch), mesh 10.
        let kind = match *kind {
            0 => 0,
            1 => 1,
            2 | 105 => 2,
            10 => 3,
            _ => return why(1, "unknown kind"),
        };
        if max == 0 {
            return true;
        }
        let len = u64::from(stride) * u64::from(max - 1) + [16, 20, 12, 12][kind];
        let address = |resource: This, offset: u64| crate::resource::buffer_bytes(resource).map(|(base, _)| base as u64 + offset);
        let records_va = address(records, offset).unwrap_or(0);
        let Some(at) = (records_va != 0)
            .then(|| self.translate_cached(records_va, len).filter(|p| p.left as u64 >= len).map(|p| (p.handle, p.offset)))
            .flatten()
        else {
            return why(2, "records outside wrap");
        };
        let count_va = (!count.is_null()).then(|| address(count, count_offset)).flatten();
        let counted = match count.is_null() {
            true => None,
            false => match count_va
                .and_then(|va| self.translate_cached(va, 4).filter(|p| p.left >= 4).map(|p| (p.handle, p.offset)))
            {
                Some(c) => Some(c),
                None => return why(3, "count outside wrap"),
            },
        };
        // Resolved again at submission: the records (operands 1 and 2) and
        // the count (5 and 6).
        let fix_indirect = |s: &mut crate::metal::Stream| {
            static ZEROS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let zeros = *ZEROS.get_or_init(|| crate::switch::on("VICTORY_METAL_INDIRECT_ZEROS"));
            s.fix_indirect_counts(records_va, len, count_va, zeros);
        };
        let widest = crate::indirect::widest();
        if kind == 2 && held_back(self.pipeline as This) {
            return true;
        }
        if kind == 2 {
            let Some(p) = crate::pipeline::metal_pipeline(self.pipeline as This).filter(|p| p.compute) else {
                // mac: counted for the frame line, as a draw is (`bind_draw_with`).
                crate::pipeline::note_left_out(self.pipeline as This);
                return true;
            };
            self.note_hair_tables(p);
            self.flush_pending_clears(ClearWhy::IndirectDispatch);
            self.end_pass();
            // Group counts come from the records: user data reads 0, every lane.
            self.thread_counts = [0; 3];
            self.pending_twin_uses.clear();
            let heaps = self.heap_handles();
            let mut arguments = std::mem::take(&mut self.arg_buf);
            let mut arg_fixes = std::mem::take(&mut self.arg_fixes);
            if !self.arguments_into(p, 0, true, &mut arguments, &mut arg_fixes) {
                self.arg_buf = arguments;
                self.arg_fixes = arg_fixes;
                return true;
            }
            self.apply_pending_twin_uses();
            // (Log only: the dispatch reads its records and its count.)
            let read = [(records_va, len), (count_va.unwrap_or(0), 4)];
            self.wave_dry_dispatch(p, &read[..if count_va.is_some() { 2 } else { 1 }]);
            self.init_probe_rays(p);
            self.glass_mask(p, None);
            self.cull_list_read(records_va);
            let what = Indirect::Dispatch { pipeline: p.handle, threads: p.threads, heaps, arguments: &arguments };
            self.current.stream.indirect(what, at, stride, max, counted, widest);
            fix_indirect(&mut self.current.stream);
            self.current.stream.fix_bytes(&arg_fixes);
            if p.barrier_after {
                self.current.stream.barrier();
            }
            self.arg_buf = arguments;
            self.arg_fixes = arg_fixes;
            self.ambient(p);
            self.alpha_light(p);
            self.cull_counts(p);
            self.blur_read(p);
            return true;
        }
        // Indirect RECTANGLE_LIST draws (indexed or non-indexed) with a vertex input layout:
        // expand 3-corner rects into 6-vertex triangles on the GPU before the pass.
        if (kind == 0 || kind == 1)
            && max == 1
            && self.topology == RECTANGLE_LIST
            && crate::pipeline::metal_pipeline(self.pipeline as This)
                .is_some_and(|p| !p.compute && p.geometry.is_none() && !p.rect_inputs.is_empty())
        {
            let rect_index = if kind == 1 {
                let Some((address, size, format)) = self.index else {
                    return why(6, "no index buffer");
                };
                let Some(place) = self.translate_cached(address, u64::from(size)) else {
                    return why(5, "index outside wrap");
                };
                let wide = format == 42;
                let avail = u64::from(size).min(place.left as u64);
                let idx_rects = ((avail / if wide { 4 } else { 2 }) / 3).min(u64::from(u32::MAX)) as u32;
                if idx_rects == 0 {
                    return true;
                }
                Some((place.handle, place.offset, wide, idx_rects, address, u64::from(size)))
            } else {
                None
            };
            let Some(p) = self.bind_draw() else { return true };
            let mut expands = Vec::new();
            for slot in 0..16u32 {
                if p.vertex_slots & (1 << slot) == 0 {
                    continue;
                }
                let elems: Vec<u64> = p
                    .rect_inputs
                    .iter()
                    .filter(|&&(s, _, _)| s == slot)
                    .filter_map(|&(_, off, fmt)| {
                        let (n, code) = crate::primitive::rect_element_spec(fmt)?;
                        Some(u64::from(off) | (u64::from(code) << 32) | (u64::from(n) << 40))
                    })
                    .collect();
                if elems.is_empty() {
                    continue;
                }
                let Some(v) = self.vertex[slot as usize].filter(|v| v.address != 0 && v.stride > 0) else {
                    continue;
                };
                let Some(place) = self.translate_cached(v.address, u64::from(v.size)) else {
                    return why(4, "rect vertex outside wrap");
                };
                let avail = u64::from(v.size).min(place.left as u64);
                let src_verts = (avail / u64::from(v.stride)).min(u64::from(u32::MAX)) as u32;
                let max_rects = match rect_index {
                    Some((_, _, _, idx_rects, _, _)) => idx_rects,
                    None => src_verts / 3,
                };
                if src_verts == 0 || max_rects == 0 {
                    continue;
                }
                expands.push((slot, place.handle, place.offset, v.stride, src_verts, max_rects, v.address, u64::from(v.size), elems));
            }
            if !expands.is_empty() {
                for (slot, handle, offset, stride_v, src_verts, max_rects, va, vsize, elems) in expands {
                    self.current.stream.expand_rects_indirect(
                        slot,
                        handle,
                        offset,
                        stride_v,
                        src_verts,
                        max_rects,
                        rect_index.map(|(h, o, w, ..)| (h, o, w)),
                        &elems,
                    );
                    self.current.stream.fix_place(1, 2, va, vsize);
                    if let Some((_, _, _, _, idx_va, idx_len)) = rect_index {
                        self.current.stream.fix_place(6, 7, idx_va, idx_len);
                    }
                }
                let what = match rect_index {
                    Some((ih, io, wide, ..)) => Indirect::Indexed { primitive: 3, wide, index: (ih, io) },
                    None => Indirect::Draw { primitive: 3 },
                };
                self.current.stream.indirect(what, at, stride, max, counted, widest);
                fix_indirect(&mut self.current.stream);
                if let Some((_, _, _, _, idx_va, idx_len)) = rect_index {
                    self.current.stream.fix_place(10, 11, idx_va, idx_len);
                }
                return true;
            }
        }
        let geometry = match kind {
            3 => None,
            _ => match self.geometry_draw() {
                Ok(g) => g,
                Err(()) => return why(4, "geometry draw indirect"),
            },
        };
        let primitive = primitive(self.topology);
        let index = match kind {
            1 => match self.index {
                // R32_UINT (42), else R16_UINT.
                Some((address, size, format)) => match self.translate_cached(address, u64::from(size)) {
                    Some(p) => Some((p.handle, p.offset, p.gpu, format == 42, address, u64::from(size))),
                    None => return why(5, "index outside wrap"),
                },
                None => return why(6, "no index buffer"),
            },
            _ => None,
        };
        self.rect_draw = kind == 0 && geometry.is_some() && self.rectangles_by_vertices();
        let bound = self.bind_mesh(kind == 3 && count.is_null() && max == 1);
        let rects = std::mem::take(&mut self.rect_draw);
        let Some((p, pulled)) = bound else { return true };
        if kind == 3 && p.mesh && count.is_null() && max == 1 && !pulled && p.wire.is_none() && crate::pipeline::merge_draws() {
            self.merge_args();
        }
        let what = match (kind, geometry, primitive, index) {
            _ if rects => Indirect::Rectangles,
            (0, Some(sizes), _, _) => Indirect::Geometry { sizes, indices: None },
            (1, Some(sizes), _, Some((_, _, gpu, wide, _, _))) => {
                Indirect::Geometry { sizes, indices: Some(crate::metal::stream::GeometryIndices { wide, address: gpu }) }
            }
            (0, None, Some(primitive), _) => Indirect::Draw { primitive },
            (1, None, Some(primitive), Some((handle, offset, _, wide, _, _))) => {
                Indirect::Indexed { primitive, wide, index: (handle, offset) }
            }
            (3, _, _, _) if p.mesh => Indirect::Mesh { threads: p.threads },
            _ => return why(7, "topology or non-mesh mismatch"),
        };
        let emit = |s: &mut crate::metal::Stream| {
            s.indirect(what, at, stride, max, counted, widest);
            fix_indirect(s);
            // An indexed one's index buffer: operands 10 and 11 (plain) or operand 12 (geometry GPU address).
            if let Some((_, _, _, _, va, len)) = index {
                if geometry.is_some() {
                    s.fix_gpu(12, va, len);
                } else {
                    s.fix_place(10, 11, va, len);
                }
            }
        };
        let plain = matches!(what, Indirect::Draw { .. } | Indirect::Indexed { .. });
        // mac (`VICTORY_WIRE_OVERLAY`).
        if (plain || matches!(what, Indirect::Mesh { .. })) && !pulled && self.keep_wire(p, true, &emit) {
            return true;
        }
        emit(&mut self.current.stream);
        true
    }
}

impl Recording {
    /// `VICTORY_MERGE_DRAWS`: the merged pipeline's arguments for the
    /// indirect mesh draw about to be recorded, each stage's with where its
    /// user data and its draw-table address sit (`Stream::merge_args`), so
    /// the bridge can merge a run of such draws; nothing without a merged
    /// pipeline or where a stage's arguments cannot be made.
    fn merge_args(&mut self) {
        let Some(m) = crate::pipeline::metal_merged(self.pipeline as This) else { return };
        let heaps = self.heap_handles();
        let mut made = Vec::with_capacity(m.stages.len());
        for i in 0..m.stages.len() {
            let stage = match m.stages[i].1 {
                Visibility::Pixel => RenderStage::Fragment,
                Visibility::Mesh => RenderStage::Mesh,
                _ => return,
            };
            let (mut args, mut fixes) = (Vec::new(), Vec::new());
            if !self.arguments_into(m, i, false, &mut args, &mut fixes) {
                return;
            }
            made.push((stage, args, fixes, merged_layout(m, i)));
        }
        let s = &mut self.current.stream;
        for (stage, args, fixes, (user_at, user_dwords, table_at)) in &made {
            s.merge_args(*stage, heaps, args, *user_at, *user_dwords, *table_at, m.handle);
            s.fix_bytes(fixes);
        }
    }
}

/// Where stage `stage`'s root arguments for pipeline `p` hold its user data
/// (byte offset, dwords) and its draw table's address (byte offset,
/// `u64::MAX` for none), as `Recording::arguments_into` lays them out.
fn merged_layout(p: &crate::pipeline::metal::MetalPipeline, stage: usize) -> (u64, u64, u64) {
    let (_, visibility) = &p.stages[stage];
    let binding = &p.layout.stages[stage];
    let seen = |v: Visibility| v == *visibility || v == Visibility::All;
    let (mut off, mut user, mut table) = (0usize, (0u64, 0u64), u64::MAX);
    for (index, param) in p.layout.root.params.iter().enumerate() {
        if !seen(param.visibility) {
            continue;
        }
        let index = index as u32;
        match param.kind {
            ParamKind::Constants { dwords } => {
                if binding.user_data.is_some_and(|(at, _)| at == index) {
                    user = (off as u64, dwords as u64);
                }
                off += dwords as usize * 4;
            }
            _ => {
                off = off.next_multiple_of(8);
                let slot = binding
                    .root_cbvs
                    .iter()
                    .chain(&binding.root_srvs)
                    .chain(&binding.root_uavs)
                    .find(|(_, at)| *at == index)
                    .map(|(slot, _)| *slot);
                if matches!(param.kind, ParamKind::Srv) && slot == Some(victory_shader::emit::DRAW_TABLE) {
                    table = off as u64;
                }
                off += 8;
            }
        }
    }
    (user.0, user.1, table)
}

extern "system" fn execute_indirect(this: This, signature: This, max: u32, records: This, offset: u64, count: This, count_offset: u64) {
    super::count_draw();
    // mac: `VICTORY_MASK_COUNT=1`: an execution of a draw, indexed draw or
    // mesh signature is one draw, however many records it runs (as the
    // D3D12 host counts it).
    if crate::mask_count::on()
        && let Some((_, [[kind, ..]])) = crate::signature::layout(signature)
        && matches!(*kind, 0 | 1 | 10)
    {
        super::count_masked(this);
    }
    with(this, |r| {
        let _ = r.indirect(signature, max, records, offset, count, count_offset);
    });
}

/// Resolves and unordered clears: dropped for now, counted.

/// A copy location's Metal texture, with the level and slice of
/// subresource `index` and the title's format; none for a stencil plane.
fn texture_at(resource: This, index: u32) -> Option<(Arc<MetalTexture>, u32, u32, u32)> {
    let (_, desc) = crate::resource::texture_memory(resource)?;
    let t = crate::metal::texture::texture(resource)?;
    let (mips, layers) = (t.mips.max(1), if t.kind == 7 { 1 } else { t.depth_or_layers.max(1) });
    let (level, slice, plane) = (index % mips, index / mips % layers, index / mips / layers);
    // A level the texture leaves out (`MetalTexture::drop`) cannot be copied.
    if plane == 0 && level < t.drop {
        crate::metal::texture::keep_all_mips(&t);
        // mac (`VICTORY_METAL_TEX_MIP_COPY_REMADE=1`, `crate::metal::mip_keep`):
        // the copy goes to (or from) the texture made again with every level.
        let remade = crate::metal::mip_keep::copy_remade().then(|| remade_whole(resource, &t)).flatten();
        crate::metal::mip_keep::note_copy(remade.is_some());
        static LEFT_OUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = LEFT_OUT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 16 || n % 1024 == 0 {
            tracing::warn!(n, level, drop = t.drop, width = t.width, height = t.height, format = desc.format, remade = remade.is_some(), "metal: a copy names a mip level that MIP_DROP left out");
        }
        return remade.map(|w| (w, level, slice, desc.format));
    }
    (plane == 0 && level >= t.drop).then_some((t.clone(), level - t.drop, slice, desc.format))
}

/// mac: the texture of `resource` made again with every level after
/// `keep_all_mips` forgot `cut`, none if it is not one (made with levels
/// left out, by another thread before the forgetting, or not made).
fn remade_whole(resource: This, cut: &Arc<MetalTexture>) -> Option<Arc<MetalTexture>> {
    let t = crate::metal::texture::texture(resource)?;
    (t.drop == 0 && !Arc::ptr_eq(&t, cut) && t.mips == cut.mips).then_some(t)
}

/// A level's size in texels (and depth, for a 3D texture).
fn level_size(t: &MetalTexture, level: u32) -> [u32; 3] {
    let level = level + t.drop;
    let depth = if t.kind == 7 { (t.depth_or_layers >> level).max(1) } else { 1 };
    [(t.width >> level).max(1), (t.height >> level).max(1), depth]
}

/// A copy's region: the box's origin and size, else `whole` from 0; cut to
/// what `source` and the destination's `room` from `at` hold.
fn region(source_box: Option<[u32; 6]>, whole: [u32; 3], source: [u32; 3], at: [u32; 3], room: [u32; 3]) -> ([u32; 3], [u32; 3]) {
    let (origin, size) = match source_box {
        Some(b) => ([b[0], b[1], b[2]], [b[3].saturating_sub(b[0]), b[4].saturating_sub(b[1]), b[5].saturating_sub(b[2])]),
        None => ([0; 3], whole),
    };
    let size = std::array::from_fn(|k| size[k].min(source[k].saturating_sub(origin[k])).min(room[k].saturating_sub(at[k])));
    (origin, size)
}

/// Where a footprint's texel `at` is in its buffer, and the bytes a `size`
/// texel region from it spans: (byte offset, bytes, row pitch, image pitch).
fn footprint_span(f: &crate::resource::PlacedFootprint, at: [u32; 3], size: [u32; 3]) -> Option<(u64, u64, u64, u64)> {
    let (element, block) = crate::resource::element(f.format)?;
    let blocks = |t: u32| u64::from(t).div_ceil(block);
    let pitch = u64::from(f.row_pitch);
    let image = pitch * blocks(f.height);
    let offset = f.offset + u64::from(at[2]) * image + u64::from(at[1]) / block * pitch + u64::from(at[0]) / block * element;
    let bytes = u64::from(size[2]).saturating_sub(1) * image + blocks(size[1]).saturating_sub(1) * pitch + blocks(size[0]) * element;
    Some((offset, bytes, pitch, image))
}

/// The `bytes` of title memory at `va` as they are now, in a buffer of the
/// list's own (`VICTORY_HAIR_TABLES`). None if a page of them is not
/// readable, or there is no memory for them.
fn rows_read_now(va: u64, bytes: u64) -> Option<TempBuffer> {
    let len = usize::try_from(bytes).ok().filter(|&n| n > 0)?;
    let buf = crate::metal::metal()?.new_buffer_from(len.next_multiple_of(1 << 16), crate::metal::buffer_sources::Source::Temp)?;
    let rows = TempBuffer(buf.handle);
    // SAFETY: a shared Metal buffer of at least `len` bytes, made just above and named nowhere else.
    let to = unsafe { std::slice::from_raw_parts_mut(buf.cpu as *mut u8, len) };
    crate::host::read_into(va as *const u8, to).then_some(rows)
}

impl Recording {
    /// mac (`VICTORY_HAIR_TABLES=1`): the two textures of colour rows the
    /// hair's resolve has in its first table, if `p` is one
    /// (`crate::hairtables`).
    fn note_hair_tables(&self, p: &crate::pipeline::metal::MetalPipeline) {
        use crate::descriptor::View;
        if !crate::hairtables::on() {
            return;
        }
        let Some((shader, _)) = p.stages.first() else { return };
        crate::hairtables::note(&shader.hash, || {
            let Some(&Root::Table(table)) = self.roots[1].first() else { return [None; 2] };
            crate::hairtables::VIEWS_AT.map(|at| {
                let pin = crate::descriptor::view(table + at)?;
                let placed = crate::descriptor::host::placed_texture(&pin);
                match placed.as_ref().unwrap_or(&pin) {
                    &View::Shader(resource, _) if resource != 0 => Some(resource),
                    _ => None,
                }
            })
        });
    }

    /// Brings copy source `t` up to date with what the title wrote into its
    /// memory, as before a draw reads it (bypassing the once-per-frame check
    /// so reused staging textures updated mid-frame are never copied stale).
    fn fresh(&mut self, t: &MetalTexture) {
        if let Some(staging) = t.refresh_now(crate::frame::current(), &mut self.current.stream) {
            self.current.staging.push(staging);
        }
    }

    /// `CopyTextureRegion` on the GPU: texture to texture, buffer rows to a
    /// texture (title memory, read as the GPU runs the copy) and a texture
    /// to buffer rows (written into title memory, which the title reads
    /// after its fence). False if it cannot be (counted): depth and stencil
    /// textures, formats of different texel sizes, regions past a wrap.
    fn copy_region(&mut self, dst: &super::CopyLocation, at: [u32; 3], src: &super::CopyLocation, source_box: Option<[u32; 6]>) -> bool {
        self.copy_region_inner(dst, at, src, source_box, true)
    }

    fn copy_region_inner(
        &mut self,
        dst: &super::CopyLocation,
        at: [u32; 3],
        src: &super::CopyLocation,
        source_box: Option<[u32; 6]>,
        bracket: bool,
    ) -> bool {
        self.flush_clears_for(src.resource, ClearWhy::Copy);
        self.flush_clears_for(dst.resource, ClearWhy::Copy);
        const FOOTPRINT: u32 = 1;
        let plain = |t: &MetalTexture| !format::has_depth(t.format) && !format::has_stencil(t.format);
        // mac (`VICTORY_METAL_R8_ATOMICS`, `crate::metal::wide_r8`): a copy between texels of 8 and of 32 bits, said and counted.
        let left_out = |t: &MetalTexture, what| {
            crate::metal::wide_r8::note(what, u64::from(t.width), u64::from(t.height));
            false
        };
        match (src.kind == FOOTPRINT, dst.kind == FOOTPRINT) {
            (false, false) => {
                let (Some((from, level, slice, from_format)), Some((to, to_level, to_slice, to_format))) =
                    (texture_at(src.resource, src.footprint.offset as u32), texture_at(dst.resource, dst.footprint.offset as u32))
                else {
                    return false;
                };
                if from.wide_r8() != to.wide_r8() {
                    return left_out(&to, crate::metal::wide_r8::Left::CopyTexture);
                }
                let from_elem = crate::resource::element(from_format);
                let to_elem = crate::resource::element(to_format);
                // Block-size-matched uncompressed <-> BC copy (e.g. RGBA32_UINT -> BC3):
                // Metal forbids direct texture-to-texture copy between uncompressed and
                // block-compressed formats, so bounce through a pooled GPU buffer.
                if let (Some((fe, fb)), Some((te, tb))) = (from_elem, to_elem)
                    && fe == te
                    && ((fb == 1 && tb == 4) || (fb == 4 && tb == 1))
                    && plain(&from)
                    && plain(&to)
                {
                    let whole = level_size(&from, level);
                    let to_lvl = level_size(&to, to_level);
                    let (origin, src_size, dst_size, bw, bh) = if fb == 1 && tb == 4 {
                        let to_blocks = [
                            to_lvl[0].saturating_sub(at[0]).div_ceil(4),
                            to_lvl[1].saturating_sub(at[1]).div_ceil(4),
                            to_lvl[2].saturating_sub(at[2]),
                        ];
                        let (orig, sz) = region(source_box, whole, whole, [0; 3], to_blocks);
                        let dsz = [
                            (sz[0].saturating_mul(4)).min(to_lvl[0].saturating_sub(at[0])),
                            (sz[1].saturating_mul(4)).min(to_lvl[1].saturating_sub(at[1])),
                            sz[2],
                        ];
                        (orig, sz, dsz, sz[0], sz[1])
                    } else {
                        let room_texels = [
                            to_lvl[0].saturating_sub(at[0]).saturating_mul(4),
                            to_lvl[1].saturating_sub(at[1]).saturating_mul(4),
                            to_lvl[2].saturating_sub(at[2]),
                        ];
                        let (orig, sz) = region(source_box, whole, whole, [0; 3], room_texels);
                        let (bw, bh) = (sz[0].div_ceil(4), sz[1].div_ceil(4));
                        let dsz = [
                            bw.min(to_lvl[0].saturating_sub(at[0])),
                            bh.min(to_lvl[1].saturating_sub(at[1])),
                            sz[2],
                        ];
                        (orig, sz, dsz, bw, bh)
                    };
                    if src_size.contains(&0) || dst_size.contains(&0) {
                        return true;
                    }
                    let row = u64::from(bw) * fe;
                    let image = row * u64::from(bh);
                    let bytes = (image * u64::from(src_size[2])) as usize;
                    let Some(buf) = crate::metal::metal().and_then(|m| m.new_buffer_from(bytes.next_multiple_of(1 << 16), crate::metal::buffer_sources::Source::Temp)) else {
                        return false;
                    };
                    self.end_pass();
                    self.fresh(&from);
                    let s = &mut self.current.stream;
                    s.barrier();
                    s.download(from.handle, level, slice, origin, src_size, buf.handle, 0, row, image);
                    s.barrier();
                    s.upload(buf.handle, 0, row, image, to.handle, to_level, to_slice, at, dst_size);
                    s.barrier();
                    to.gpu_wrote();
                    self.current.keep.extend([from, to]);
                    self.current.temp_buffers.push(TempBuffer(buf.handle));
                    return true;
                }
                let whole = level_size(&from, level);
                let (origin, size) = region(source_box, whole, whole, at, level_size(&to, to_level));
                if size.contains(&0) {
                    return true;
                }
                // Formats that differ but hold texels of one size: through a
                // view of the source in the destination's format.
                let source = if from.format == to.format {
                    from.handle
                } else {
                    let same = from_elem.is_some() && from_elem == to_elem;
                    let slices = if from.kind == 7 { 1 } else { from.depth_or_layers };
                    if !plain(&from) || !plain(&to) {
                        return false;
                    }
                    match same.then(|| from.view((to.format, from.kind, 0, from.mips, 0, slices, 0))).flatten() {
                        Some(v) => v.handle,
                        None => {
                            static LOG_C1: AtomicU64 = AtomicU64::new(0);
                            if LOG_C1.fetch_add(1, Ordering::Relaxed) < 5 {
                                tracing::warn!(from_format, to_format, from_mtl = from.format, to_mtl = to.format, from_w = from.width, from_h = from.height, to_w = to.width, to_h = to.height, same, "metal: copy refused (formats)");
                            }
                            return false;
                        }
                    }
                };
                self.end_pass();
                self.fresh(&from);
                self.use_depth_twin(&from, crate::metal::texture::DEPTH, false);
                self.use_depth_twin(&to, crate::metal::texture::DEPTH, true);
                let s = &mut self.current.stream;
                if bracket {
                    s.barrier();
                }
                s.copy_texture((source, level, slice), origin, size, (to.handle, to_level, to_slice), at);
                if bracket {
                    s.barrier();
                }
                to.gpu_wrote();
                self.current.keep.extend([from, to]);
                self.note_texback(dst.resource);
                true
            }
            (true, false) => {
                let Some((to, level, slice, _)) = texture_at(dst.resource, dst.footprint.offset as u32) else { return false };
                if to.wide_r8() {
                    return left_out(&to, crate::metal::wide_r8::Left::CopyFromBuffer);
                }
                let f = &src.footprint;
                let Some((base, _)) = crate::resource::buffer_bytes(src.resource) else { return false };
                let extent = [f.width, f.height, f.depth];
                let (origin, size) = region(source_box, extent, extent, at, level_size(&to, level));
                if size.contains(&0) {
                    return true;
                }
                let Some((offset, bytes, pitch, image)) = footprint_span(f, origin, size) else { return false };
                if !plain(&to) {
                    return false;
                }
                // mac (`VICTORY_HAIR_TABLES=1`): the hair's colour rows, read now
                // and not as the GPU runs the copy.
                if crate::hairtables::read_at_recording(dst.resource as usize) {
                    let rows = rows_read_now(base as u64 + offset, bytes);
                    crate::hairtables::recorded(rows.is_some(), bytes);
                    if let Some(rows) = rows {
                        self.end_pass();
                        let s = &mut self.current.stream;
                        s.barrier();
                        s.upload(rows.0, 0, pitch, image, to.handle, level, slice, at, size);
                        s.barrier();
                        self.current.temp_buffers.push(rows);
                        to.gpu_wrote();
                        self.current.keep.push(to);
                        return true;
                    }
                }
                let place = crate::metal::memory::translate(base as u64 + offset, bytes);
                if let Some(place) = place.filter(|p| p.left as u64 >= bytes) {
                    self.end_pass();
                    let s = &mut self.current.stream;
                    s.barrier();
                    s.upload(place.handle, place.offset, pitch, image, to.handle, level, slice, at, size);
                    s.fix_place(0, 1, base as u64 + offset, bytes);
                    s.barrier();
                } else {
                    let alloc = (bytes as usize).next_multiple_of(65536);
                    let Some(buf) = crate::metal::metal().and_then(|m| m.new_buffer_from(alloc, crate::metal::buffer_sources::Source::Temp)) else {
                        return false;
                    };
                    self.end_pass();
                    let s = &mut self.current.stream;
                    s.barrier();
                    s.upload(buf.handle, 0, pitch, image, to.handle, level, slice, at, size);
                    s.barrier();
                    self.current.buffer_uploads.push(BufferUpload {
                        src_va: base as u64 + offset,
                        dst_ptr: buf.cpu as *mut u8,
                        len: bytes as usize,
                        handle: buf.handle,
                    });
                }
                to.gpu_wrote();
                self.current.keep.push(to);
                true
            }
            (false, true) => {
                let Some((from, level, slice, _)) = texture_at(src.resource, src.footprint.offset as u32) else { return false };
                if from.wide_r8() {
                    return left_out(&from, crate::metal::wide_r8::Left::CopyToBuffer);
                }
                let f = &dst.footprint;
                let Some((base, _)) = crate::resource::buffer_bytes(dst.resource) else { return false };
                let whole = level_size(&from, level);
                let (origin, size) = region(source_box, whole, whole, at, [f.width, f.height, f.depth]);
                if size.contains(&0) {
                    return true;
                }
                let Some((offset, bytes, pitch, image)) = footprint_span(f, at, size) else { return false };
                if !plain(&from) {
                    return false;
                }
                let place = crate::metal::memory::translate(base as u64 + offset, bytes);
                if let Some(place) = place.filter(|p| p.left as u64 >= bytes) {
                    self.end_pass();
                    self.fresh(&from);
                    let s = &mut self.current.stream;
                    s.barrier();
                    s.download(from.handle, level, slice, origin, size, place.handle, place.offset, pitch, image);
                    s.fix_place(9, 10, base as u64 + offset, bytes);
                    self.current.gpu_writes.push(((base as u64 + offset) as usize, bytes as usize));
                    s.barrier();
                } else {
                    let alloc = (bytes as usize).next_multiple_of(65536);
                    let Some(buf) = crate::metal::metal().and_then(|m| m.new_buffer_from(alloc, crate::metal::buffer_sources::Source::Temp)) else {
                        return false;
                    };
                    self.end_pass();
                    self.fresh(&from);
                    let s = &mut self.current.stream;
                    s.barrier();
                    s.download(from.handle, level, slice, origin, size, buf.handle, 0, pitch, image);
                    s.barrier();
                    self.current.buffer_downloads.push(BufferDownload {
                        dst_va: base as u64 + offset,
                        src_ptr: buf.cpu as *const u8,
                        len: bytes as usize,
                        handle: buf.handle,
                    });
                }
                self.current.keep.push(from);
                true
            }
            (true, true) => false,
        }
    }

    /// `CopyResource` of two textures: every level and slice the two share.
    fn copy_whole(&mut self, dst: This, src: This) -> bool {
        let (Some(from), Some(to)) = (crate::metal::texture::texture(src), crate::metal::texture::texture(dst)) else {
            return false;
        };
        let (mips, layers) = (from.mips.min(to.mips), if from.kind == 7 { 1 } else { from.depth_or_layers.min(to.depth_or_layers) });
        let location = |resource, index| super::CopyLocation {
            resource,
            kind: 0,
            // A subresource index shares the footprint's first dword.
            footprint: crate::resource::PlacedFootprint { offset: u64::from(index), format: 0, width: 0, height: 0, depth: 0, row_pitch: 0 },
        };
        self.flush_clears_for(src, ClearWhy::Copy);
        self.flush_clears_for(dst, ClearWhy::Copy);
        self.end_pass();
        crate::metal::barrier_stats::other(crate::metal::barrier_stats::Other::Copy, 2);
        self.current.stream.barrier();
        let mut all = true;
        for slice in 0..layers {
            for level in 0..mips {
                let (s, d) = (slice * from.mips + level, slice * to.mips + level);
                all &= self.copy_region_inner(&location(dst, d), [0; 3], &location(src, s), None, false);
            }
        }
        self.current.stream.barrier();
        all
    }
}

extern "system" fn copy_texture_region(
    this: This,
    dst: *const super::CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const super::CopyLocation,
    source_box: *const [u32; 6],
) {
    // SAFETY: the title passes both locations (null tolerated) and a box or null.
    let (Some(dst), Some(src), b) = (unsafe { dst.as_ref() }, unsafe { src.as_ref() }, unsafe { source_box.as_ref() }.copied())
    else {
        return;
    };
    with(this, |r| {
        if !r.copy_region(dst, [x, y, z], src, b) {
            // A copy the GPU path cannot make is dropped: counted, and named
            // for the first 16 and every 1024th after.
            static DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 16 || n % 1024 == 0 {
                tracing::warn!(n, dst_kind = dst.kind, src_kind = src.kind, "metal: a texture copy was dropped");
            }
        }
    });
}

extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const super::CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const super::CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    match (crate::resource::buffer_bytes(dst), crate::resource::buffer_bytes(src)) {
        (Some((_, a)), Some((_, b))) => copy_buffer_region(this, dst, 0, src, 0, a.min(b)),
        _ => with(this, |r| {
            let _ = r.copy_whole(dst, src);
        }),
    }
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

extern "system" fn resolve(_: This, _: This, _: u32, _: This, _: u32, _: u32) {}

extern "system" fn clear_unordered_uint(
    this: This,
    _gpu: u64,
    cpu: u64,
    _resource: This,
    values: *const [u32; 4],
    count: u32,
    rects: *const RECT,
) {
    clear_unordered(this, cpu, values, false, count, rects);
}

extern "system" fn clear_unordered_float(
    this: This,
    _gpu: u64,
    cpu: u64,
    _resource: This,
    values: *const [f32; 4],
    count: u32,
    rects: *const RECT,
) {
    clear_unordered(this, cpu, values.cast(), true, count, rects);
}

/// `ClearUnorderedAccessViewUint`'s values for a texture of Metal format
/// `format` that holds no integers, as the floats whose writing leaves the
/// bits D3D12 does: the low bits of each value are the channel's. A format
/// that is not normalized takes the number itself. (From WinMac #234,
/// ef69b38, GPL-3.0; the 10-10-10-2 one's alpha of two bits as in macbox-gdk
/// #67.)
fn uint_clear_words(format: u64, values: [u32; 4]) -> [u32; 4] {
    use format::mtl::*;
    let unorm = |v: u32, bits: u32| {
        let most = (1u32 << bits) - 1;
        (v & most) as f32 / most as f32
    };
    let snorm = |v: u32, bits: u32| {
        let left = 32 - bits;
        (((v << left) as i32 >> left) as f32 / ((1u32 << (bits - 1)) - 1) as f32).max(-1.0)
    };
    let [r, g, b, a] = values;
    let floats = match format {
        A8_UNORM | R8_UNORM | RG8_UNORM | RGBA8_UNORM | RGBA8_UNORM_SRGB | BGRA8_UNORM | BGRA8_UNORM_SRGB => values.map(|v| unorm(v, 8)),
        R8_SNORM | RG8_SNORM | RGBA8_SNORM => values.map(|v| snorm(v, 8)),
        R16_UNORM | RG16_UNORM | RGBA16_UNORM => values.map(|v| unorm(v, 16)),
        R16_SNORM | RG16_SNORM | RGBA16_SNORM => values.map(|v| snorm(v, 16)),
        RGB10A2_UNORM => [unorm(r, 10), unorm(g, 10), unorm(b, 10), unorm(a, 2)],
        _ => values.map(|v| v as f32),
    };
    floats.map(f32::to_bits)
}

fn clear_unordered(this: This, cpu: u64, values: *const [u32; 4], float: bool, count: u32, rects: *const RECT) {
    // SAFETY: four 32-bit values (null tolerated).
    let Some(&vals) = (unsafe { values.as_ref() }) else { return };
    // SAFETY: `count` rects when non-null.
    let rects = if count > 0 && !rects.is_null() { unsafe { std::slice::from_raw_parts(rects, count as usize) } } else { &[] };
    let Some(view) = crate::descriptor::view(cpu) else { return };
    let (buf_target, tex_target) = match &*view {
        crate::descriptor::View::Unordered(res, _, desc) => match crate::resource::buffer_bytes(*res as This) {
            Some((at, len)) => (Some((at as u64, len, *desc)), None),
            None => (None, Some((*res as This, *desc))),
        },
        crate::descriptor::View::Placed(_, res, desc) if res[0] == 1 => {
            let len = u64::from(res[4]) | (u64::from(res[5]) << 32);
            let at = u64::from(desc[10]) | (u64::from(desc[11]) << 32);
            let words: Option<[u32; 10]> = desc[..10].try_into().ok();
            (Some((at, len, words)), None)
        }
        crate::descriptor::View::Placed(..) => match crate::descriptor::host::placed_texture(&view) {
            Some(crate::descriptor::View::Unordered(res, _, desc)) => (None, Some((res as This, desc))),
            _ => (None, None),
        },
        _ => (None, None),
    };
    with_state(this, |r| {
        if let Some((at, len, desc)) = buf_target {
            let (offset, size) = desc.as_ref().map_or((0, len), |d| crate::descriptor::metal::buffer_range(d, true, len));
            if size == 0 {
                return;
            }
            let va = at.saturating_add(offset);
            let Some(place) = r.translate_cached(va, size) else { return };
            let avail = size.min(place.left as u64);
            if avail == 0 {
                return;
            }
            r.end_pass();
            let channels: u32 = desc.as_ref().map_or(1, |d| {
                if d[1] != 1 || d[8] & 1 != 0 || d[5] != 0 || d[0] == 0 {
                    1
                } else {
                    match crate::resource::element(d[0]).map(|(b, _)| b) {
                        Some(16) => 4,
                        Some(8) => 2,
                        _ => 1,
                    }
                }
            });
            let v0 = vals[0];
            let byte = (v0 & 0xff) as u8;
            let uniform_byte = v0 == u32::from_ne_bytes([byte; 4]);
            if vals == [0; 4] || (channels == 1 && uniform_byte) {
                r.current.stream.fill(place.handle, place.offset, avail, byte);
                r.current.stream.fix_place(0, 1, va, avail);
            } else {
                let dwords = (avail / 4) as u32;
                if dwords > 0 {
                    r.current.stream.clear_uav(
                        0,
                        place.handle,
                        place.offset,
                        u64::from(dwords) | (u64::from(channels) << 32),
                        0,
                        vals,
                    );
                    r.current.stream.fix_place(1, 2, va, avail);
                }
            }
            r.current.gpu_writes.push((va as usize, avail as usize));
            return;
        }
        let Some((resource, desc)) = tex_target else { return };
        let t = match desc.map(|d| d[0]) {
            Some(dxgi) if dxgi != 0 => crate::metal::texture::texture_as(resource, dxgi),
            _ => crate::metal::texture::texture(resource),
        };
        let Some(t) = t else { return };
        r.flush_clears_for(resource, ClearWhy::UavClear);
        r.end_pass();
        crate::metal::texture::note_unordered(&t);
        r.note_texback(resource);
        let all = |n: u32, of: u32| if n == u32::MAX || n == 0 { of } else { n };
        let (dxgi, dim, level, first_slice, slice_count, plane) = match desc {
            Some(d) => {
                let w = &d[2..];
                let pl = match d[1] {
                    4 => w[1] as usize,
                    5 => w[3] as usize,
                    _ => 0,
                };
                let (lvl, sl, sls) = match d[1] {
                    3 | 5 | 8 => (w[0], w[1], all(w[2], t.depth_or_layers.saturating_sub(w[1]))),
                    _ => (w[0], 0, 1),
                };
                (d[0], d[1], lvl, sl, sls, pl)
            }
            None => (0, 4, 0, 0, 1, 0),
        };
        let pc = if dxgi == 0 { 0 } else { crate::resource::pc_format(dxgi) };
        let (dst_tex, view_format, int_kind) = if format::has_depth(t.format) || format::has_stencil(t.format) {
            let Some(twin) = t.depth_twin() else { return };
            let Some(pt) = twin.planes.get(plane) else { return };
            r.use_depth_twin(&t, crate::metal::texture::TWIN, true);
            // Match the R16_UNORM UAV exposed by texture_entry_of. The
            // integer clear kernel would store the bits of the input float
            // into the 16-bit plane without normalizing its value.
            if float && plane == 0 && twin.is_u16 && format::pixel(pc) == format::mtl::R16_UNORM {
                (pt.clone(), format::mtl::R16_UNORM, None)
            } else {
                (pt.clone(), pt.format, Some(false))
            }
        } else {
            if !format::shader_writable(t.format) {
                return;
            }
            let req = if pc == 0 { format::mtl::INVALID } else { format::pixel(pc) };
            let vf = if req != format::mtl::INVALID && format::shader_writable(req) { req } else { t.format };
            let ik = if pc != 0 {
                crate::descriptor::host::integer_format(pc)
            } else {
                match vf {
                    format::mtl::R8_UINT | format::mtl::R16_UINT | format::mtl::R32_UINT | format::mtl::RG8_UINT
                    | format::mtl::RG16_UINT | format::mtl::RG32_UINT | format::mtl::RGBA8_UINT
                    | format::mtl::RGBA16_UINT | format::mtl::RGBA32_UINT | format::mtl::RGB10A2_UINT => Some(false),
                    format::mtl::R8_SINT | format::mtl::R16_SINT | format::mtl::R32_SINT | format::mtl::RG8_SINT
                    | format::mtl::RG16_SINT | format::mtl::RG32_SINT | format::mtl::RGBA8_SINT
                    | format::mtl::RGBA16_SINT | format::mtl::RGBA32_SINT => Some(true),
                    _ => None,
                }
            };
            (t.clone(), vf, ik)
        };
        let is_3d = dst_tex.kind == crate::metal::texture::kind::THREE;
        if is_3d && level >= dst_tex.mips.max(1) {
            return;
        }
        let level = level.min(dst_tex.mips.saturating_sub(1));
        let max_slices = if is_3d { (dst_tex.depth_or_layers >> level).max(1) } else { dst_tex.depth_or_layers.max(1) };
        if is_3d && first_slice >= max_slices {
            return;
        }
        let first_slice = first_slice.min(max_slices.saturating_sub(1));
        let avail_slices = max_slices.saturating_sub(first_slice).max(1);
        let view_kind = if is_3d {
            crate::metal::texture::kind::THREE
        } else if matches!(dim, 3 | 5) || slice_count > 1 {
            crate::metal::texture::kind::TWO_ARRAY
        } else {
            crate::metal::texture::kind::TWO
        };
        let view_slices = if view_kind == crate::metal::texture::kind::TWO { 1 } else { slice_count.min(avail_slices).max(1) };
        let (v_sl, v_cnt) = if is_3d { (0, 1) } else { (first_slice, view_slices) };
        let Some(v) = dst_tex.view((view_format, view_kind, level, 1, v_sl, v_cnt, 0)) else { return };
        let mip_w = (dst_tex.width >> level).max(1);
        let mip_h = (dst_tex.height >> level).max(1);
        let type_off = match int_kind {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        let clear_vals = if !float && int_kind.is_none() && crate::mac_switches::unorm_clears() {
            uint_clear_words(view_format, vals)
        } else if !float && int_kind.is_none() {
            vals.map(|u| (u as f32).to_bits())
        } else if dst_tex.wide_r8() {
            // mac (`VICTORY_METAL_R8_ATOMICS`): what the title's 8 bits would hold.
            crate::metal::wide_r8::clear_words(vals)
        } else {
            vals
        };
        let mode = clear_texture_mode(view_kind, first_slice, type_off);
        // An implicit UAV names every plane of mip zero. An explicit
        // 3D UAV names only WSize planes, clipped to the selected mip.
        let z = if is_3d && desc.is_none() { max_slices } else { view_slices };
        if rects.is_empty() {
            r.current.stream.clear_uav(
                mode,
                v.handle,
                0,
                u64::from(mip_w) | (u64::from(mip_h) << 32),
                u64::from(z),
                clear_vals,
            );
        } else {
            for rc in rects {
                let x0 = rc.left.max(0) as u32;
                let y0 = rc.top.max(0) as u32;
                let x1 = (rc.right.max(0) as u32).min(mip_w);
                let y1 = (rc.bottom.max(0) as u32).min(mip_h);
                if x1 > x0 && y1 > y0 {
                    r.current.stream.clear_uav(
                        mode,
                        v.handle,
                        u64::from(x0) | (u64::from(y0) << 32),
                        u64::from(x1 - x0) | (u64::from(y1 - y0) << 32),
                        u64::from(z),
                        clear_vals,
                    );
                }
            }
        }
        r.current.keep.push(dst_tex);
        if !Arc::ptr_eq(&t, r.current.keep.last().unwrap()) {
            r.current.keep.push(t);
        }
    });
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    with_state(this, |r| r.current.after.push((address, what, bytes)));
}

extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    defer_write(this, address, Written::Value(u64::from(value)), 4);
}

extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    let what = super::written_kind(value, flags);
    defer_write(this, address, what, 8);
}

fn wait(this: This, wait: ValueWait) {
    let uploads = list_uploads(this);
    with_state(this, |r| {
        // (A barrier owed: its clears and it go before the wait.)
        if !r.current.stream.is_empty() || !r.current.after.is_empty() || r.clears_owed {
            r.close_with(uploads);
        }
        r.current.waits.push(wait);
    });
}

extern "system" fn sync(this: This, _flags: u32, _control: u32, _address: u64, _size: u64) {
    static SYNCS: AtomicU64 = AtomicU64::new(0);
    let n = SYNCS.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n == 100 || n == 10_000 {
        tracing::info!(n, "metal: console pipeline sync recorded");
    }
    with_state(this, |r| {
        r.flush_pending_clears(ClearWhy::Sync);
        r.end_pass();
        crate::metal::barrier_stats::other(crate::metal::barrier_stats::Other::Sync, 1);
        r.current.stream.barrier();
    });
}

extern "system" fn wait32(this: This, address: u64, comparison: u32, reference: u32, mask: u32, _flags: u32) {
    wait(this, ValueWait { address, bytes: 4, comparison, reference: u64::from(reference), mask: u64::from(mask) });
}

extern "system" fn wait64(this: This, address: u64, comparison: u32, reference: u64, _flags: u32) {
    wait(this, ValueWait { address, bytes: 8, comparison, reference, mask: u64::MAX });
}

extern "system" fn resolve_queries(this: This, _heap: This, kind: u32, _first: u32, count: u32, buffer: This, offset: u64) {
    let Some((at, len)) = crate::resource::buffer_bytes(buffer) else { return };
    // As the D3D12 path: occlusion counts pass (1 << 20), binary ones 1,
    // timestamps the clock, statistics zero.
    let (what, bytes) = super::query_value(kind);
    for i in 0..u64::from(count) {
        let address = at as u64 + offset + i * bytes;
        // Written 8 bytes at a time, as the D3D12 path does.
        for piece in 0..bytes / 8 {
            if address + (piece + 1) * 8 <= at as u64 + len {
                defer_write(this, address + piece * 8, if piece == 0 { what } else { Written::Value(0) }, 8);
            }
        }
    }
}

/// The Metal method table: [`super::list_table`]'s, with these in their slots.
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    const METHODS: [(usize, *const ()); 44] = [
        (9, close as *const ()),
        (10, reset as *const ()),
        (12, draw as *const ()),
        (13, draw_indexed as *const ()),
        (14, dispatch as *const ()),
        (15, copy_buffer_region as *const ()),
        (16, copy_texture_region as *const ()),
        (17, copy_resource as *const ()),
        (19, resolve as *const ()),
        (20, topology as *const ()),
        (21, viewports as *const ()),
        (22, scissors as *const ()),
        (23, blend_factor as *const ()),
        (24, stencil_ref as *const ()),
        (25, set_pipeline as *const ()),
        (26, barrier as *const ()),
        (30, resolve_queries as *const ()),
        (32, heaps as *const ()),
        (35, compute_table as *const ()),
        (36, graphics_table as *const ()),
        (37, compute_constant as *const ()),
        (38, graphics_constant as *const ()),
        (39, compute_constants as *const ()),
        (40, graphics_constants as *const ()),
        (41, compute_view as *const ()),
        (42, graphics_view as *const ()),
        (43, compute_view as *const ()),
        (44, graphics_view as *const ()),
        (45, compute_view as *const ()),
        (46, graphics_view as *const ()),
        (47, index_buffer as *const ()),
        (48, vertex_buffers as *const ()),
        (50, targets as *const ()),
        (51, clear_dsv as *const ()),
        (52, clear_rtv as *const ()),
        (53, clear_unordered_uint as *const ()),
        (54, clear_unordered_float as *const ()),
        (59, execute_indirect as *const ()),
        (60, copy_memory as *const ()),
        (69, write32 as *const ()),
        (70, write64 as *const ()),
        (71, wait32 as *const ()),
        (72, wait64 as *const ()),
        (78, dispatch_x as *const ()),
    ];
    const MORE: [(usize, *const ()); 8] = [
        (83, copy_texture_region_x as *const ()),
        (84, copy_resource_x as *const ()),
        (98, dispatch_mesh_x as *const ()),
        (127, dispatch_mesh as *const ()),
        (129, sync as *const ()),
        (130, sync as *const ()),
        (137, reset_x as *const ()),
        (146, barrier_groups as *const ()),
    ];
    let mut f = list_table(newer);
    let mut i = 0;
    while i < METHODS.len() + MORE.len() {
        let (slot, method) = if i < METHODS.len() { METHODS[i] } else { MORE[i - METHODS.len()] };
        // 146 (enhanced barriers) is a newer list's own slot; the rest move
        // as `newer_slot` says.
        let at = if slot == 146 { slot } else if newer { super::newer_slot(slot) } else { slot };
        if slot != 146 || newer {
            f[at] = method;
        }
        i += 1;
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::CopyLocation;
    use crate::resource::{PlacedFootprint, buffer_bytes, test_buffer, test_texture, texture_memory};

    // Synthetic, alignment-independent enhanced texture barriers. No device needed.
    fn twin_record(resource: usize, before: u32, after: u32) -> [u8; 64] {
        let mut data = [0u8; 64];
        data[4..8].copy_from_slice(&0x80u32.to_le_bytes());
        data[8..12].copy_from_slice(&before.to_le_bytes());
        data[12..16].copy_from_slice(&after.to_le_bytes());
        data[24..32].copy_from_slice(&resource.to_le_bytes());
        data
    }

    fn twin_group(records: &[[u8; 64]]) -> windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_GROUP {
        use windows::Win32::Graphics::Direct3D12::*;
        D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: records.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: records.as_ptr().cast() },
        }
    }

    #[test]
    fn grouped_depth_only_completed_unordered_writes() {
        use windows::Win32::Graphics::Direct3D12::*;
        let mut records = [
            twin_record(0x1000, 16, 128),
            twin_record(0x2000, 128, 16),
            twin_record(0x3000, 16, 16),
            twin_record(0x4000, 16, 0x8000_0000),
            twin_record(0x5000, 16, 32),
            twin_record(0x6000, 16, 128),
            twin_record(0x7000, 16, 128),
            twin_record(0, 16, 128),
        ];
        records[5][4..8].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        records[6][56..60].copy_from_slice(&1u32.to_le_bytes());
        let textures = twin_group(&records);
        let groups = [
            D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, ..Default::default() },
            D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_BUFFER, ..Default::default() },
            textures,
            D3D12_BARRIER_GROUP { NumBarriers: 4097, ..textures },
            D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, ..Default::default() },
        ];
        let mut seen = Vec::new();
        // SAFETY: only the live records are visited. Fake identifiers are never dereferenced.
        unsafe {
            visit_group_depth_candidates(groups.len() as u32, groups.as_ptr().cast(), |p| seen.push(p as usize));
            visit_group_depth_candidates(1, std::ptr::null(), |_| panic!("null groups"));
            visit_group_depth_candidates(257, groups.as_ptr().cast(), |_| panic!("oversize groups"));
        }
        assert_eq!(seen, [0x1000, 0x5000]);
    }

    #[test]
    fn grouped_depth_only_finishes_handoffs_to_a_reader() {
        const NONE: u32 = 0x8000_0000;
        let mut records = [
            twin_record(0x1000, 16, NONE),
            twin_record(0x2000, NONE, 0x40),
            twin_record(0x3000, NONE, 0x80),
            twin_record(0x4000, NONE, 0x800),
            twin_record(0x5000, NONE, 0x2000),
            twin_record(0x6000, NONE, 0x20),
            twin_record(0x7000, NONE, 0x90),
            twin_record(0x8000, NONE, 0x80),
            twin_record(0x9000, NONE, 0x80),
            twin_record(0xa000, NONE, NONE | 0x80),
        ];
        records[7][4..8].copy_from_slice(&NONE.to_le_bytes()); // split before a consumer
        records[8][56..60].copy_from_slice(&1u32.to_le_bytes()); // discarded
        let group = twin_group(&records);
        let mut seen = Vec::new();
        // SAFETY: only the records are read, never the synthetic resource ids.
        unsafe {
            visit_group_depth_candidates(1, std::ptr::from_ref(&group).cast(), |p| seen.push(p as usize));
        }
        assert_eq!(seen, [0x2000, 0x3000, 0x4000, 0x5000]);
    }

    #[test]
    fn grouped_depth_syncs_once_and_preserves_the_global_barrier() {
        use crate::metal::stream::Kind;
        use crate::metal::texture::{BOTH, DEPTH, TWIN};
        if crate::metal::metal().is_none() {
            println!("SKIPPED grouped_depth_syncs_once_and_preserves_the_global_barrier: no Metal bridge");
            return;
        }
        let depth = crate::resource::test_texture_depth(16, 16);
        let color = crate::resource::test_target(16, 16, 28);
        let t = crate::metal::texture::texture(depth).expect("depth texture");
        assert!(t.depth_twin().is_some());
        let records = [
            twin_record(depth as usize, 16, 128),
            twin_record(color as usize, 16, 128),
            twin_record(depth as usize, 16, 128),
        ];
        let group = twin_group(&records);
        // SAFETY: the group refers to live records and test resources.
        let syncs = unsafe { existing_group_twins(1, std::ptr::from_ref(&group).cast()) };
        assert_eq!(syncs.len(), 1);
        assert!(Arc::ptr_eq(&syncs[0].0, &t) && syncs[0].1);
        let mut r = Recording::default();
        r.use_depth_twin(&t, TWIN, true);
        r.barrier_recorded(true, true, &[], syncs.clone());
        r.barrier_recorded(true, true, &[], syncs);
        let ops = r.current.stream.kinds();
        let n = |k: Kind| ops.iter().filter(|&&v| v == k as u64).count();
        assert_eq!(n(Kind::SyncDepth), 1);
        assert_eq!(n(Kind::Barrier), 2);
        assert_eq!(ops[0], Kind::Barrier as u64);
        assert_eq!(twin_submitted(DEPTH, None, None, TWIN), (Some(true), BOTH));
        assert_eq!(twin_submitted(DEPTH, None, None, BOTH), (None, BOTH));
    }

    #[test]
    fn glass_coarse_grid_includes_the_odd_final_row_and_skips_padding() {
        let mut tile = vec![255u8; 45 * 512];
        for row in tile.chunks_exact_mut(512) {
            for (x, v) in row[..320].chunks_exact_mut(4).enumerate() {
                v.copy_from_slice(&[0u32, 1, 2, 3, 0x100][x % 5].to_le_bytes());
            }
        }
        assert_eq!(tile_histogram(&tile, 512, 80, 4), ([720; 5], 1440));
        assert!(mask_extent(80, 45) && mask_extent(320, 180) && !mask_extent(80, 44));
    }

    #[test]
    fn glass_tile_counts_keep_both_bits_and_ignore_padding() {
        for bytes in [1usize, 4] {
            let pitch = (320 * bytes).next_multiple_of(256);
            let mut tile = vec![255u8; 180 * pitch];
            for row in tile.chunks_exact_mut(pitch) {
                for (x, texel) in row[..320 * bytes].chunks_exact_mut(bytes).enumerate() {
                    let values = [0u32, 1, 2, 3, if bytes == 1 { 255 } else { 0x100 }];
                    texel.copy_from_slice(&values[x % 5].to_le_bytes()[..bytes]);
                }
            }
            assert_eq!(tile_histogram(&tile, pitch, 320, bytes), ([11520; 5], if bytes == 1 { 34560 } else { 23040 }));
        }
    }

    /// A lamp's shadow map is written by compute. The next reader can use a
    /// bindless index, so no explicit read of the map reaches the recorder.
    /// Check the actual D16 contents after two enhanced barriers, including
    /// the stale-value control with VICTORY_DEPTH_TWIN_GROUPS disabled.
    #[test]
    fn grouped_depth_reaches_a_bindless_reader_on_metal() {
        grouped_depth_readback(false);
    }

    #[test]
    fn grouped_depth_reaches_a_bindless_reader_after_no_access_on_metal() {
        grouped_depth_readback(true);
    }

    fn grouped_depth_readback(through_no_access: bool) {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, allocator_release, create_allocator, create_list, list_release};
        use crate::metal::stream::Kind;
        use crate::metal::texture::{TWIN, existing_group_depth, kind, texture};
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED grouped_depth_reaches_a_bindless_reader_on_metal: no Metal bridge");
            return;
        };
        let enabled = std::env::var("VICTORY_DEPTH_TWIN_GROUPS").as_deref() == Ok("1");
        let null: This = std::ptr::null();
        let (mut allocator, mut list) = (null, null);
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), 0);
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), 0);

        let map = crate::resource::test_texture_flags(16, 16, 55, 1, 6);
        let other = test_texture(16, 16, 55, 1);
        assert!(existing_group_depth(map).is_none());
        let untouched = texture(other).unwrap();
        let tex = texture(map).unwrap();
        let t = tex.depth_twin().unwrap();
        let plane = &t.planes[0];
        let v = plane.view((plane.format, kind::TWO, 0, 1, 0, 1, 0)).unwrap();
        let out = m.new_buffer(65536).unwrap();
        let fill = |s: &mut Stream, value| s.clear_uav(2, v.handle, 0, 16 | (16 << 32), 1, [value, 0, 0, 0]);
        with_state(list, |r| {
            let s = &mut r.current.stream;
            fill(s, 0x1234);
            s.barrier();
            assert!(tex.record_twin_sync(true, s));
            s.barrier();
            fill(s, 0x7fff);
            r.use_depth_twin(&tex, TWIN, true);
        });
        let before = if through_no_access {
            let release = [twin_record(map as usize, 16, 0x8000_0000)];
            let group = twin_group(&release);
            barrier_groups(list, 1, std::ptr::from_ref(&group).cast());
            with_state(list, |r| {
                let ops = r.current.stream.kinds();
                assert_eq!(ops.iter().filter(|&&k| k == Kind::SyncDepth as u64).count(), 1);
            });
            0x8000_0000
        } else {
            16
        };
        let records = [twin_record(map as usize, before, 128), twin_record(other as usize, before, 128)];
        let group = twin_group(&records);
        for _ in 0..2 {
            barrier_groups(list, 1, std::ptr::from_ref(&group).cast());
        }
        assert!(untouched.twin_newer().is_none(), "created an unrelated writable texture");
        with_state(list, |r| {
            let s = &mut r.current.stream;
            let copies = s.kinds().iter().filter(|&&k| k == Kind::SyncDepth as u64).count();
            assert_eq!(copies, 1 + usize::from(enabled));
            s.barrier();
            fill(s, 0);
            s.barrier();
            assert!(tex.record_twin_sync(false, s));
            s.barrier();
            s.download(plane.handle, 0, 0, [0, 0, 0], [16, 16, 1], out.handle, 0, 256, 4096);
            let serial = m.submit(s).unwrap();
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        });
        assert_eq!(m.errors(), 0);
        for row in 0..16 {
            // SAFETY: the completed download has 16 rows of 16 D16 texels,
            // 256 bytes apart in the buffer kept live until the check ends.
            let pixels = unsafe { std::slice::from_raw_parts((out.cpu + row * 256) as *const u16, 16) };
            assert_eq!(pixels, &[if enabled { 0x7fff } else { 0x1234 }; 16]);
        }
        m.release(out.handle);
        list_release(list);
        allocator_release(allocator);
    }

    /// A floating clear of an R16_UNORM shadow UAV must leave normalized
    /// depth in the integer twin, including rectangular clears on an array.
    #[test]
    fn d16_shadow_float_clears_preserve_normalized_depth() {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, allocator_release, create_allocator, create_list, list_release};
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED d16_shadow_float_clears_preserve_normalized_depth: no Metal bridge");
            return;
        };
        let null: This = std::ptr::null();
        let (mut allocator, mut list) = (null, null);
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), 0);
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), 0);
        let map = crate::resource::test_texture_shaped(16, 16, 55, 1, 6, 2, 1);
        let tex = crate::metal::texture::texture(map).unwrap();
        let plane = &tex.depth_twin().unwrap().planes[0];
        let mut slot = [0u64; 4];
        let cpu = slot.as_mut_ptr() as u64;
        let view = |dxgi, slice| {
            let desc = [dxgi, 5, 0, slice, 1, 0, 0, 0, 0, 0];
            crate::descriptor::create_uav(null, map, null, &desc, cpu);
        };
        view(57, 0); // R16_UINT control
        clear_unordered_uint(list, 0, cpu, map, &[0x1234, 0, 0, 0], 0, std::ptr::null());
        view(56, 1); // R16_UNORM, same underlying depth texture
        clear_unordered_float(list, 0, cpu, map, &[1.0; 4], 0, std::ptr::null());
        let rect = RECT { left: 3, top: 1, right: 12, bottom: 10 };
        clear_unordered_float(list, 0, cpu, map, &[0x4321u16 as f32 / 65535.0; 4], 1, &rect);

        let out = m.new_buffer(65536).unwrap();
        with_state(list, |r| {
            let s = &mut r.current.stream;
            s.barrier();
            assert!(tex.record_twin_sync(true, s));
            s.barrier();
            s.clear_uav(5, plane.handle, 0, 16 | (16 << 32), 2, [0; 4]);
            s.barrier();
            assert!(tex.record_twin_sync(false, s));
            s.barrier();
            for layer in 0..2 {
                s.download(plane.handle, 0, layer, [0, 0, 0], [16, 16, 1], out.handle, u64::from(layer) * 4096, 256, 4096);
            }
            let serial = m.submit(s).unwrap();
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        });
        assert_eq!(m.errors(), 0);
        for layer in 0..2 {
            for y in 0..16 {
                let at = out.cpu + layer * 4096 + y * 256;
                // SAFETY: the completed copy has 16 aligned rows of 16 u16s per layer.
                let row = unsafe { std::slice::from_raw_parts(at as *const u16, 16) };
                for (x, &got) in row.iter().enumerate() {
                    let inside = (3..12).contains(&x) && (1..10).contains(&y);
                    let expected = if layer == 0 { 0x1234 } else if inside { 0x4321 } else { 0xffff };
                    assert_eq!(got, expected, "layer {layer}, ({x}, {y})");
                }
            }
        }
        m.release(out.handle);
        list_release(list);
        allocator_release(allocator);
    }

    /// A refused view on the second layer must not publish BOTH or hide the
    /// retry. A successful retry suppresses another copy in the same list.
    #[test]
    fn grouped_depth_retries_a_partial_copy_in_the_list() {
        use crate::metal::stream::Kind;
        use crate::metal::texture::{BOTH, DEPTH, REFUSE_DEPTH_VIEW, TWIN, texture};
        if crate::metal::metal().is_none() {
            println!("SKIPPED grouped_depth_retries_a_partial_copy_in_the_list: no Metal bridge");
            return;
        }
        let tex = texture(crate::resource::test_texture_shaped(16, 16, 20, 1, 6, 2, 1)).unwrap();
        let twin = tex.depth_twin().unwrap();
        assert_eq!(twin.planes.len(), 2);
        for (writer, reader) in [(TWIN, DEPTH), (DEPTH, TWIN)] {
            let mut r = Recording::default();
            r.use_depth_twin(&tex, writer, true);
            REFUSE_DEPTH_VIEW.set(Some((twin.planes[1].handle, 1)));
            for (last, count) in [(writer, 3), (BOTH, 7), (BOTH, 7)] {
                r.use_depth_twin(&tex, reader, false);
                assert_eq!(REFUSE_DEPTH_VIEW.take(), None);
                assert_eq!(r.twin_uses[&(Arc::as_ptr(&tex) as usize)].last, Some(last));
                assert_eq!(r.current.stream.kinds().iter().filter(|&&k| k == Kind::SyncDepth as u64).count(), count);
            }
        }
    }

    /// Record the reader before the first UAV exists. Submit the producer
    /// first through the real queue. No explicit depth read is reported to
    /// the recorder. Verify the touched layer, its neighbour and stencil
    /// through a depth-to-colour round trip, including the switch-off control.
    #[test]
    fn grouped_depth_follows_submission_order_for_array_views() {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, allocator_release, create_allocator, create_list, list_release};
        use crate::metal::queue;
        use crate::metal::texture::{BOTH, REFUSE_DEPTH_VIEW, TWIN, texture};
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED grouped_depth_follows_submission_order_for_array_views: no Metal bridge");
            return;
        };
        let enabled = std::env::var("VICTORY_DEPTH_TWIN_GROUPS").as_deref() == Ok("1");
        let null: This = std::ptr::null();
        let make = || {
            let (mut allocator, mut list) = (null, null);
            assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), 0);
            assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), 0);
            (allocator, list)
        };
        let q = crate::queue::for_test();
        for (format, canary, old, new) in [(55, 0x3210, 0x1234, 0x7fff), (20, 0.5f32.to_bits(), 0.25f32.to_bits(), 0.75f32.to_bits())] {
            let map = crate::resource::test_texture_shaped(16, 16, format, 1, 6, 2, 1);
            let tex = texture(map).unwrap();
            let [(wa, writer), (ra, reader), (na, next)] = [make(), make(), make()];
            let mut records = [twin_record(map as usize, 16, 128)];
            records[0][..4].copy_from_slice(&0x8000_0000u32.to_le_bytes()); // split end
            records[0][32..36].copy_from_slice(&1u32.to_le_bytes()); // subresource 1
            let group = twin_group(&records);
            let transition = |list| barrier_groups(list, 1, std::ptr::from_ref(&group).cast());
            transition(reader);
            transition(reader);
            assert!(tex.twin_newer().is_none(), "a reader must not allocate writable planes");
            assert_eq!(close(reader), 0);
            assert_eq!(segments(reader)[0].twin_uses.len(), usize::from(enabled));

            let fill = |slice, plane, value| {
                let mut slot = [0u64; 4];
                let cpu = slot.as_mut_ptr() as u64;
                let dxgi = if plane == 1 { 62 } else if format == 55 { 57 } else { 42 };
                let desc = [dxgi, 5, 0, slice, 1, plane, 0, 0, 0, 0]; // a single slice of a 2D array
                crate::descriptor::create_uav(null, map, null, &desc, cpu);
                clear_unordered(writer, cpu, &[value, 0, 0, 0], false, 0, std::ptr::null());
            };
            fill(0, 0, canary);
            fill(1, 0, old);
            if format == 20 {
                fill(0, 1, 0x5a);
                fill(1, 1, 0x39);
            }
            let twin = tex.depth_twin().unwrap();
            with_state(writer, |r| {
                let s = &mut r.current.stream;
                s.barrier();
                assert!(tex.record_twin_sync(true, s));
                s.barrier();
            });
            fill(1, 0, new);
            assert_eq!(close(writer), 0);
            let out = m.new_buffer(65536).unwrap();
            // D16: read the result of the original transition. D32/S8:
            // refuse one view once and require the next list to retry.
            let retry = enabled && format == 20;
            if retry {
                transition(next);
            }
            with_state(next, |r| {
                let s = &mut r.current.stream;
                s.barrier();
                assert!(tex.record_twin_sync(false, s));
                s.barrier();
                for (plane, t) in twin.planes.iter().enumerate() {
                    for slice in 0..2 {
                        let offset = (2 * plane as u64 + u64::from(slice)) * 4096;
                        s.download(t.handle, 0, slice, [0, 0, 0], [16, 16, 1], out.handle, offset, 256, 4096);
                    }
                }
            });
            assert_eq!(close(next), 0);
            if retry {
                queue::execute(q, &[writer]);
                REFUSE_DEPTH_VIEW.set(Some((tex.handle, 1)));
                queue::execute(q, &[reader]);
                assert_eq!(REFUSE_DEPTH_VIEW.take(), None);
                assert_eq!(twin.newer.load(Ordering::Relaxed), TWIN);
                queue::execute(q, &[next]);
            } else {
                queue::execute(q, &[writer, reader, next]);
            }
            let token = queue::pending_token();
            if let Some(serial) = queue::serial_for_token(token) {
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
            }
            assert!(queue::token_finished(token));
            assert_eq!(m.errors(), 0);
            assert_eq!(twin.newer.load(Ordering::Relaxed), if enabled { BOTH } else { TWIN });
            for plane in 0..twin.planes.len() {
                let bytes = if plane == 1 { 1 } else if format == 55 { 2 } else { 4 };
                let expected = if plane == 1 { [0x5a, 0x39] } else { [canary, if enabled { new } else { old }] };
                for (slice, value) in expected.into_iter().enumerate() {
                    for row in 0..16 {
                        let at = out.cpu + (2 * plane + slice) * 4096 + row * 256;
                        // SAFETY: the completed 16-wide row fits in its 256-byte pitch.
                        let data = unsafe { std::slice::from_raw_parts(at as *const u8, 16 * bytes) };
                        assert!(data.chunks_exact(bytes).all(|v| v == &value.to_le_bytes()[..bytes]),
                            "format {format}, plane {plane}, slice {slice}, row {row}");
                    }
                }
            }
            m.release(out.handle);
            for (alloc, list) in [(wa, writer), (ra, reader), (na, next)] {
                list_release(list);
                allocator_release(alloc);
            }
        }
    }

    #[test]
    fn alpha_light_touches_only_its_radiance_volume() {
        use crate::alpha_light_set::Mode;
        use crate::descriptor::View;
        use crate::metal::texture::texture;
        use crate::resource::test_uav_volume;
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED alpha_light_touches_only_its_radiance_volume: no Metal bridge");
            return;
        };
        let light = test_uav_volume(26);
        let other = test_uav_volume(28); // second output of the same size
        let uint = test_uav_volume(42);
        let tiny = test_uav_volume(61);
        let desc = |format, mip, first, count| [format, 8, mip, first, count, 0, 0, 0, 0, 0];
        let record = |res: This, d, mode| {
            let mut r = Recording::default();
            r.alpha_volume(&View::Unordered(res as usize, 0, d), mode);
            r
        };
        let t = texture(light).expect("radiance");
        for mode in [Mode::Clear, Mode::Scale(0.5)] {
            for (res, d) in [
                (other, None), (other, Some(desc(28, 0, 0, 64))),
                (uint, None), (uint, Some(desc(42, 0, 0, 64))),
                (tiny, Some(desc(26, 0, 0, 64))),
                (light, Some(desc(28, 0, 0, 64))), (light, Some(desc(26, 1, 0, 32))),
                (light, Some(desc(26, 0, 4, u32::MAX))), (light, Some(desc(26, 0, 0, 63))),
                (light, Some([26, 5, 0, 0, 64, 0, 0, 0, 0, 0])),
            ] {
                let r = record(res, d, mode);
                assert!(r.current.stream.words().is_empty() && r.current.keep.is_empty(), "{d:?}");
            }
            for d in [
                None, Some(desc(26, 0, 0, 64)), Some(desc(42, 0, 0, 64)), Some(desc(0, 0, 0, 0)),
                Some(desc(26, 0, 0, 4095)), Some(desc(26, 0, 0, u32::MAX)),
            ] {
                let r = record(light, d, mode);
                let w = r.current.stream.words();
                assert_eq!(w.len(), 8, "{d:?}");
                assert_eq!(w[2], t.handle);
                assert_eq!((w[3], w[4], w[5]), (0, 32 | (16 << 32), 64));
                assert_eq!(r.current.keep.len(), 1);
            }
        }
        let packed = |exponent: u32| (exponent << 6) | (exponent << 17) | (exponent << 27);
        let out = m.new_buffer(256 * 16 * 64).expect("readback");
        for res in [light, uint] {
            let base = texture(res).unwrap();
            let radiance = base.view((format::mtl::RG11B10_FLOAT, base.kind, 0, 1, 0, 1, 0)).expect("RG11B10 view");
            for (mode, want) in [(Mode::Clear, 0), (Mode::Scale(0.5), packed(14))] {
                let mut r = Recording::default();
                r.current.stream.clear_uav(7, radiance.handle, 0, 32 | (16 << 32), 64, [1.0f32.to_bits(); 4]);
                r.current.stream.barrier();
                r.alpha_volume(&View::Unordered(res as usize, 0, Some(desc(26, 0, 0, 64))), mode);
                let s = &mut r.current.stream;
                s.barrier();
                s.download(base.handle, 0, 0, [0; 3], [32, 16, 64], out.handle, 0, 256, 4096);
                let serial = m.submit(s).expect("submit");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
                assert_eq!(m.errors(), 0);
                for y in 0..16 * 64 {
                    // SAFETY: complete GPU copy, 32 texels per row, 256-byte pitch.
                    let row = unsafe { std::slice::from_raw_parts((out.cpu + 256 * y) as *const u32, 32) };
                    assert!(row.iter().all(|&v| v == want), "{mode:?} row {y}: {:08x}", row[0]);
                }
            }
        }
        m.release(out.handle);
    }

    /// Real title descriptors and both mips, through the bridge's three
    /// 3D clear kernels. Read every texel, including untouched neighbours.
    #[test]
    fn volume_clears_stay_inside_the_requested_depth_planes() {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, Rect, allocator_release, create_allocator, create_list, list_release};
        use crate::metal::texture::texture;
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED volume_clears_stay_inside_the_requested_depth_planes: no Metal bridge");
            return;
        };
        let null: This = std::ptr::null();
        let out = m.new_buffer(2 * 64 * 4096).expect("readback");
        let clip = RECT { left: -4, top: 1, right: 5, bottom: 6 };
        // mode, DXGI format, clear component, its expected byte
        for (mode, dxgi, word, byte) in [(7, 28, 1.0f32.to_bits(), 255u8), (8, 30, 127, 127), (9, 32, -64i32 as u32, 192)] {
            let res = crate::resource::test_target_volume(dxgi);
            let t = texture(res).expect("volume");
            let shape = |level: u32| [32u32 >> level, 16u32 >> level, 64u32 >> level];
            // 0 default, 1 explicit UAV, 2 RTV.
            for (op, level, first, n, clipped) in [
                (0, 0, 0, 64, false),
                (1, 1, 0, 1, false),
                (1, 1, 13, 3, false),
                (1, 1, 31, 1, true),
                (1, 1, 29, u32::MAX, true),
                (1, 1, 23, 0, false),
                (1, 1, 32, 1, false),
                (1, 0, 7, 3, true),
                (2, 1, 11, 2, true),
                (2, 1, 30, 4095, true),
            ] {
                if op == 2 && mode != 7 {
                    continue;
                }
                let (mut alloc, mut list) = (null, null);
                assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut alloc), 0);
                assert_eq!(create_list(null, 0, 0, alloc, null, &LIST_IIDS[0], &mut list), 0);
                with_state(list, |r| {
                    for mip in 0..2 {
                        let v = t.view((t.format, t.kind, mip, 1, 0, 1, 0)).unwrap();
                        let [w, h, z] = shape(mip).map(u64::from);
                        r.current.stream.clear_uav(mode, v.handle, 0, w | (h << 32), z, [0; 4]);
                    }
                    r.current.stream.barrier();
                });
                let mut slot = [0u64; 14];
                let cpu = slot.as_mut_ptr() as u64;
                if op == 2 {
                    crate::descriptor::create_rtv(null, res, &[dxgi, 8, level, first, n, 0], cpu);
                    let target = crate::descriptor::rtv_record(cpu).unwrap();
                    let rc = Rect { left: clip.left, top: clip.top, right: clip.right, bottom: clip.bottom };
                    with_state(list, |r| r.clear_target(&target, [1.0; 4], &[rc]));
                } else {
                    let d = [dxgi, 8, level, first, n, 0, 0, 0, 0, 0];
                    let desc: *const [u32; 10] = if op == 0 { std::ptr::null() } else { &d };
                    crate::descriptor::create_uav(null, res, null, desc, cpu);
                    clear_unordered(list, cpu, &[word; 4], mode == 7, u32::from(clipped), &clip);
                }
                with_state(list, |r| {
                    r.flush_pending_clears(ClearWhy::Close);
                    let s = &mut r.current.stream;
                    s.barrier();
                    for mip in 0..2 {
                        let at = u64::from(mip) * 64 * 4096;
                        s.download(t.handle, mip, 0, [0; 3], shape(mip), out.handle, at, 256, 4096);
                    }
                    let serial = m.submit(s).expect("submit");
                    assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
                    assert_eq!(m.errors(), 0);
                });
                for mip in 0..2 {
                    let [w, h, planes] = shape(mip);
                    for z in 0..planes {
                        let selected = mip == level && z >= first && (n == 0 || z - first < n);
                        for y in 0..h {
                            let addr = out.cpu + ((mip * 64 + z) * 4096 + y * 256) as usize;
                            // SAFETY: completed 3D readback, 256 bytes per row and 4096 per image.
                            let row = unsafe { std::slice::from_raw_parts(addr as *const u8, 4 * w as usize) };
                            for (x, pixel) in row.chunks_exact(4).enumerate() {
                                let inside = !clipped || (x < 5 && (1..6).contains(&y));
                                let want = if selected && inside { byte } else { 0 };
                                assert_eq!(pixel, [want; 4], "mode={mode} op={op} first={first} n={n} mip={mip} x={x} y={y} z={z}");
                            }
                        }
                    }
                }
                list_release(list);
                allocator_release(alloc);
            }
        }
        m.release(out.handle);
    }

    #[test]
    fn an_integer_clear_saturates_as_d3d_converts_it() {
        let c = [f32::INFINITY, -3.7, f32::NAN, 5.9];
        assert_eq!(clear_words(c, 1), [u32::MAX, 0, 0, 5]);
        assert_eq!(clear_words(c, 2), [i32::MAX as u32, -3i32 as u32, 0, 5]);
        assert_eq!(clear_words(c, 0), c.map(f32::to_bits));
        assert_eq!([format::mtl::R32_UINT, format::mtl::R16_SINT, format::mtl::RGBA8_UINT].map(int_kind), [1, 2, 1]);
        assert_eq!(int_kind(format::mtl::R32_FLOAT), 0);
    }

    #[test]
    fn a_new_or_reset_list_retains_the_pipeline_before_any_draw() {
        // Recording stores the address without accessing a device.
        let id: This = std::ptr::dangling::<u8>().cast();
        assert_eq!(Recording::with_pipeline(id).pipeline, id as usize);
        assert_eq!(Recording::with_pipeline(std::ptr::null()).pipeline, 0);
    }

    #[test]
    fn a_fresh_list_blends_with_ones_only_under_the_switch() {
        assert_eq!(first_blend(true), [1.0; 4]);
        assert_eq!(first_blend(false), [0.0; 4]);
        assert_eq!(Recording::default().blend, [0.0; 4], "without the switch, as before");
    }

    /// `VICTORY_WIRE_OVERLAY=1`: a mesh draw of a pipeline with an overlay variant is not pulled (it is
    /// kept instead); without a variant (so without the switch) every draw is pulled as before.
    #[test]
    fn a_wire_pipelines_mesh_draw_is_not_pulled() {
        assert!(may_pull(true, true, false), "no overlay variant: as before");
        assert!(!may_pull(false, true, false) && !may_pull(true, false, false), "as before");
        assert!(!may_pull(true, true, true), "a wire pipeline's");
        assert!(!may_pull(false, true, true) && !may_pull(true, false, true));
    }

    #[test]
    fn wire_resolve_requires_a_readable_depth_plane() {
        use crate::metal::{format::mtl, texture::kind};
        for depth in [mtl::DEPTH16_UNORM, mtl::DEPTH32_FLOAT, mtl::DEPTH32_FLOAT_STENCIL8] {
            assert!(wire_depth_readable(kind::TWO, depth, 1 | 4));
            assert!(!wire_depth_readable(kind::TWO, depth, 4));
            assert!(!wire_depth_readable(kind::TWO_ARRAY, depth, 1));
            assert!(!wire_depth_readable(kind::TWO_MULTISAMPLE, depth, 1));
        }
        for other in [mtl::R32_FLOAT, mtl::R32_UINT, mtl::STENCIL8, mtl::X32_STENCIL8] {
            assert!(!wire_depth_readable(kind::TWO, other, 1 | 4));
        }
    }

    #[test]
    fn a_rejected_upscale_invalidates_prior_inputs_without_a_picture_or_wires() {
        use crate::metal::stream::{Kind, WireMark};
        use crate::metal::wire_overlay::{Capture, View};
        let mut r = Recording::default();
        // A preceding upscale has a real constants patch. These dummy
        // handles are only inspected as stream words, never submitted.
        r.current.stream.upscale([1, 2, 3, 0, 5], &[0; 80]);
        r.pass_wires.push(Capture {
            view: View { input: [4, 4], output: [8, 8], reversed: true, near: 0.1 },
            pipeline: 7,
            raster: Default::default(),
            viewports: Vec::new(),
            stream: Stream::default(),
        });
        let null = std::ptr::null();
        let asked = Upscale { color: null, depth: null, motion: null, exposure: null, output: null, constants: [0; 20] };
        assert_eq!(r.upscale(&asked), Err("its colour is no Metal texture"));
        assert!(r.pass_wires.is_empty() && r.current.keep.is_empty());
        let mut replay = Stream::default();
        replay.barrier();
        replay.append(&r.current.stream);
        replay.barrier();
        if crate::metal::wire_overlay::on() {
            assert_eq!(replay.wire_marks(), &[WireMark::Upscale { number: 0, jitter: [0.0; 2] }]);
        } else {
            assert!(replay.wire_marks().is_empty());
        }
        let got = commands(replay.sealed()).collect::<Vec<_>>();
        assert_eq!(got.len(), 4);
        assert_eq!(got[0].0, Kind::Barrier as u64);
        assert_eq!(got[1].0, Kind::Upscale as u64);
        assert_eq!(&got[1].1[..5], &[1, 2, 3, 0, 5]);
        assert_ne!(got[1].1[5], 0);
        assert_eq!(got[1].1[6], 80);
        assert_eq!(got[2].0, Kind::Upscale as u64);
        assert_eq!(got[2].1, &[0u64; 7]);
        assert_eq!(got[3].0, Kind::Barrier as u64);
    }

    /// Texture copies as the recorder records them, run on the GPU (under
    /// Wine with the bridge; else SKIPPED): a box of title texture A into B
    /// at an offset (A brought up to date from its memory first), all of B
    /// into title buffer rows, a box of those rows into texture C at an
    /// offset, and all of C into another buffer; every texel checked.
    #[test]
    fn depth_views_name_their_level_and_slice_after_their_flags() {
        // A read-only (flags 1) 2D depth view of mip 0: level 0, not 1.
        assert_eq!(view_level_and_slice(&[1, 40, 3, 1, 0, 0, 0], true), (0, 0));
        // A 2D array depth view: flags 2, mip 1, first slice 3.
        assert_eq!(view_level_and_slice(&[1, 40, 4, 2, 1, 3, 1], true), (1, 3));
        // Its multisample array: first slice 2.
        assert_eq!(view_level_and_slice(&[1, 40, 6, 0, 2, 1, 0], true), (0, 2));
        // Render target views keep theirs: a 2D array (mip 2, slice 5), 3D (mip 0, plane 7).
        assert_eq!(view_level_and_slice(&[1, 28, 5, 2, 5, 1, 0], false), (2, 5));
        assert_eq!(view_level_and_slice(&[1, 28, 8, 0, 7, 1, 0], false), (0, 7));
        assert_eq!(view_level_and_slice(&[0, 0, 0, 3, 3, 3, 3], true), (0, 0), "no description: the whole");
        assert_eq!(smallest((0, 0), (64, 32)), (64, 32));
        assert_eq!(smallest((1280, 720), (640, 1080)), (640, 720));
    }

    #[test]
    fn texture_copies_run_on_the_gpu_between_textures_and_title_memory() {
        let name = "texture_copies_run_on_the_gpu_between_textures_and_title_memory";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        const RGBA8_UNORM: u32 = 28;
        let [a, b, c] = [(); 3].map(|_| test_texture(64, 64, RGBA8_UNORM, 1));
        let (memory, _) = texture_memory(a).expect("title memory");
        // SAFETY: A's 64 x 64 x 4 bytes, linear.
        let texels = unsafe { std::slice::from_raw_parts_mut(memory.cast_mut(), 64 * 64 * 4) };
        for (i, t) in texels.iter_mut().enumerate() {
            *t = (i * 7 % 251) as u8 | 1;
        }
        let rows = [(); 2].map(|_| test_buffer(1 << 16));
        for &buffer in &rows {
            let (at, len) = buffer_bytes(buffer).expect("buffer memory");
            assert_eq!(at as usize % (1 << 16), 0, "64 KiB aligned, as the wrap needs");
            crate::metal::memory::wrap(at as usize, len as usize);
        }
        let footprint = PlacedFootprint { offset: 0, format: RGBA8_UNORM, width: 64, height: 64, depth: 1, row_pitch: 256 };
        let mut r = Recording::default();
        assert!(r.copy_region(&CopyLocation::whole(b), [16, 0, 0], &CopyLocation::whole(a), Some([8, 8, 0, 40, 40, 1])));
        assert!(r.copy_region(&CopyLocation::placed(rows[0], footprint), [0; 3], &CopyLocation::whole(b), None));
        assert!(r.copy_region(&CopyLocation::whole(c), [32, 32, 0], &CopyLocation::placed(rows[0], footprint), Some([0, 0, 0, 32, 32, 1])));
        assert!(r.copy_region(&CopyLocation::placed(rows[1], footprint), [0; 3], &CopyLocation::whole(c), None));
        r.close();
        for segment in &r.done {
            let serial = m.submit_words(segment.stream.words()).expect("the stream decodes");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        }
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        let a_at = |x: usize, y: usize| -> [u8; 4] { texels[(y * 64 + x) * 4..][..4].try_into().unwrap() };
        let b_at = |x: usize, y: usize| if (16..48).contains(&x) && y < 32 { a_at(x - 16 + 8, y + 8) } else { [0; 4] };
        let c_at = |x: usize, y: usize| if x >= 32 && y >= 32 { b_at(x - 32, y - 32) } else { [0; 4] };
        for (buffer, want, what) in [(rows[0], &b_at as &dyn Fn(usize, usize) -> [u8; 4], "B"), (rows[1], &c_at, "C")] {
            let (at, _) = buffer_bytes(buffer).unwrap();
            // SAFETY: the buffer's first 64 rows of 256 bytes; the GPU is done.
            let got = unsafe { std::slice::from_raw_parts(at.cast_const(), 64 * 256) };
            let wrong: Vec<(usize, usize)> =
                (0..64 * 64).map(|i| (i % 64, i / 64)).filter(|&(x, y)| got[y * 256 + x * 4..][..4] != want(x, y)).collect();
            assert!(wrong.is_empty(), "{what}: {} texels wrong, the first at {:?}", wrong.len(), wrong.first());
        }
        for &buffer in &rows {
            crate::metal::memory::unwrap(buffer_bytes(buffer).unwrap().0 as usize, 0);
        }
    }

    /// A texture the hair's resolve named takes the rows its source had as
    /// the copy was recorded (`VICTORY_HAIR_TABLES`); any other takes those
    /// it has as the GPU runs the copy, as before.
    #[test]
    fn a_hair_tables_rows_are_the_ones_of_its_recording() {
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED a_hair_tables_rows_are_the_ones_of_its_recording: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        const RGBA8_UNORM: u32 = 28;
        let [table, other] = [(); 2].map(|_| test_texture(64, 64, RGBA8_UNORM, 1));
        let [source, back] = [(); 2].map(|_| test_buffer(1 << 16));
        for &buffer in &[source, back] {
            let (at, len) = buffer_bytes(buffer).expect("buffer memory");
            crate::metal::memory::wrap(at as usize, len as usize);
        }
        // SAFETY: the source buffer's 64 KiB, and the GPU is not running when they are written.
        let rows = unsafe { std::slice::from_raw_parts_mut(buffer_bytes(source).unwrap().0, 1 << 16) };
        rows.fill(0x11);
        let footprint = |offset| PlacedFootprint { offset, format: RGBA8_UNORM, width: 64, height: 64, depth: 1, row_pitch: 256 };
        crate::hairtables::name(table as usize);
        let mut r = Recording::default();
        for (k, texture) in [table, other].into_iter().enumerate() {
            // (Eight rows, a few in from the texture's corner.)
            let rows = Some([0, 0, 0, 64, 8, 1]);
            assert!(r.copy_region(&CopyLocation::whole(texture), [0, 4, 0], &CopyLocation::placed(source, footprint(512)), rows));
            assert!(r.copy_region(&CopyLocation::placed(back, footprint(k as u64 * 64 * 256)), [0; 3], &CopyLocation::whole(texture), None));
        }
        r.close();
        crate::hairtables::unname(table as usize);
        // The title writes its next frame's rows before the list runs.
        rows.fill(0x22);
        for segment in &r.done {
            let serial = m.submit_words(segment.stream.words()).expect("the stream decodes");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        }
        assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        // SAFETY: as above; the GPU is done.
        let got = unsafe { std::slice::from_raw_parts(buffer_bytes(back).unwrap().0.cast_const(), 2 * 64 * 256) };
        for (k, want) in [0x11, 0x22].into_iter().enumerate() {
            let texels = &got[k * 64 * 256..][..64 * 256];
            assert!(texels.iter().enumerate().all(|(i, &b)| b == if (4..12).contains(&(i / 256)) { want } else { 0 }), "texture {k}: not {want:#x}");
        }
        for &buffer in &[source, back] {
            crate::metal::memory::unwrap(buffer_bytes(buffer).unwrap().0 as usize, 0);
        }
    }

    #[cfg(victory_dxc_metal)]
    const ROOT_VIEW: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-root-view.dxil"));

    /// Root views a shader reads through the heap: the user data the
    /// recorder works out for a root SRV and a root UAV (heap indices of
    /// their wraps' raw views in the view heap twin, and the addresses'
    /// offsets there), given to root-view-test.hlsl, which reads 64 dwords
    /// through one and writes them plus one through the other. A root
    /// address no wrap holds reads 0.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn root_views_read_through_the_heap_find_their_wraps() {
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, with_root_signature};
        use victory_shader::emit::{ROOT_SRV_VIEW, ROOT_UAV_VIEW, ROOT_VIEW_OFFSET};
        let name = "root_views_read_through_the_heap_find_their_wraps";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(ROOT_VIEW, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("VICTORY_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        let [from, to] = [(); 2].map(|_| test_buffer(1 << 16));
        let at = |b: This| buffer_bytes(b).expect("buffer memory");
        for b in [from, to] {
            crate::metal::memory::wrap(at(b).0 as usize, at(b).1 as usize);
        }
        // SAFETY: the source's 64 KiB.
        let source = unsafe { std::slice::from_raw_parts_mut(at(from).0.cast::<u32>(), 1 << 14) };
        for (k, w) in source.iter_mut().enumerate() {
            *w = 5000 + k as u32;
        }
        let run = |read: u64, write: u64| {
            let mut r = Recording::default();
            r.roots[1] = vec![Root::View(read), Root::View(write)];
            let values = [(0, ROOT_SRV_VIEW), (0, ROOT_VIEW_OFFSET), (1, ROOT_UAV_VIEW), (1, ROOT_VIEW_OFFSET)]
                .map(|(slot, dword)| r.user_value(true, slot, RootType::Descriptor, dword).expect("a value"));
            let arguments: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            let heaps = r.heap_handles();
            assert_ne!(heaps.0, 0, "our view heap twin");
            let mut s = Stream::default();
            s.dispatch(pipeline.handle, pipeline.threads, heaps, &arguments, [1, 1, 1]);
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            assert_eq!(m.errors(), 0, "a command buffer ended in an error");
        };
        let (read, write) = (at(from).0 as u64 + 0x1234 * 4, at(to).0 as u64 + 0x100);
        run(read, write);
        // SAFETY: the target's first 64 KiB; the GPU is done.
        let out = unsafe { std::slice::from_raw_parts(at(to).0.cast::<u32>(), 1 << 14) };
        for i in 0..64 {
            assert_eq!(out[0x40 + i], 5000 + 0x1234 + i as u32 + 1, "dword {i} through the root views");
        }
        // A root address in no wrap reads 0 (through the null pair).
        run(0x10, write + 0x400);
        // SAFETY: as above.
        let out = unsafe { std::slice::from_raw_parts(at(to).0.cast::<u32>(), 1 << 14) };
        assert!(out[0x140..0x180].iter().all(|&w| w == 1), "{:?}", &out[0x140..0x148]);
        for b in [from, to] {
            crate::metal::memory::unwrap(at(b).0 as usize, 0);
        }
        m.release(pipeline.handle);
    }

    /// Verifies blit-based depth-twin sync (twin -> depth/stencil -> twin) for
    /// both `Depth16Unorm` and `Depth32Float_Stencil8`, plus `K_CLEAR_UAV` for
    /// buffers and partial-rect 2D textures on real Apple Silicon Metal hardware.
    /// `VICTORY_METAL_CLEAR_PAST_BARRIER`: what a full clear, barriers and
    /// the next work record, with the switch and without (B a barrier, P a
    /// pass, E its end); with it a pass to the cleared target takes the
    /// clear after the barrier, and on the GPU the target is cleared.
    #[test]
    fn clears_wait_past_a_barrier_for_their_pass() {
        let name = "clears_wait_past_a_barrier_for_their_pass";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        use crate::metal::stream::Kind;
        let (a, b) = (crate::resource::test_target(64, 64, 28), crate::resource::test_target(64, 64, 28));
        let red = [1.0, 0.0, 0.0, 1.0];
        let clear = |r: &mut Recording, res| r.clear_target(&RtvRecord::whole(res), red, &[]);
        let global = |r: &mut Recording| r.barrier_recorded(true, true, &[], Vec::new());
        let pass = |r: &mut Recording, res| {
            r.colors = vec![Some(RtvRecord::whole(res))];
            assert!(r.pass());
        };
        let run = |on: bool, f: &dyn Fn(&mut Recording)| {
            let mut r = Recording { past_barrier_test: Some(on), ..Recording::default() };
            f(&mut r);
            let k = r.current.stream.kinds();
            let named: String = k
                .iter()
                .filter_map(|&k| match k {
                    k if k == Kind::Barrier as u64 => Some('B'),
                    k if k == Kind::Pass as u64 => Some('P'),
                    k if k == Kind::EndPass as u64 => Some('E'),
                    _ => None,
                })
                .collect();
            (named, r)
        };
        let both = |f: &dyn Fn(&mut Recording)| (run(true, f).0, run(false, f).0);
        // The pass to the cleared target takes it, after the barrier.
        assert_eq!(both(&|r| { clear(r, a); global(r); pass(r, a); }), ("BP".into(), "PEBP".into()));
        // A second barrier with no resource keeps it.
        assert_eq!(both(&|r| { clear(r, a); global(r); global(r); pass(r, a); }), ("BP".into(), "PEBP".into()));
        // A pass to another target: the clear, the barrier, the pass.
        assert_eq!(both(&|r| { clear(r, a); global(r); pass(r, b); }), ("PEBP".into(), "PEBP".into()));
        // Other work (a dispatch's flush) first: as without the switch.
        assert_eq!(both(&|r| { clear(r, a); global(r); r.flush_pending_clears(ClearWhy::Dispatch); }), ("PEB".into(), "PEB".into()));
        // A barrier that names the cleared resource flushes it.
        let named = |r: &mut Recording| r.barrier_recorded(true, true, &[a], Vec::new());
        assert_eq!(both(&|r| { clear(r, a); named(r); pass(r, a); }), ("PEBP".into(), "PEBP".into()));
        // A barrier with resources settles the one owed first.
        let other = |r: &mut Recording| r.barrier_recorded(false, true, &[b], Vec::new());
        assert_eq!(both(&|r| { clear(r, a); global(r); other(r); pass(r, a); }), ("PEBP".into(), "PEBP".into()));
        // Two targets cleared, one pass draws to one: the other's clear
        // goes before the barrier.
        assert_eq!(both(&|r| { clear(r, a); clear(r, b); global(r); pass(r, a); }).0, "PEBP");

        // On the GPU: the target is red after the pass that took its clear.
        let (_, mut r) = run(true, &|r| { clear(r, a); global(r); pass(r, a); });
        r.end_pass();
        let t = crate::metal::texture::texture(a).expect("target");
        let out = m.new_buffer(65536).expect("readback");
        r.current.stream.barrier();
        r.current.stream.download(t.handle, 0, 0, [0, 0, 0], [64, 64, 1], out.handle, 0, 256, 256 * 64);
        let serial = m.submit(&mut r.current.stream).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        assert_eq!(m.errors(), 0, "{name}: GPU errors");
        // SAFETY: the GPU finished; 64 rows of 256 bytes.
        let px = unsafe { std::slice::from_raw_parts(out.cpu as *const u8, 256 * 64) };
        for (x, y) in [(0, 0), (63, 0), (17, 40), (63, 63)] {
            let at = y * 256 + x * 4;
            assert_eq!(&px[at..at + 4], &[255, 0, 0, 255], "{name}: texel {x},{y}");
        }
        m.release(out.handle);
    }

    /// An unnamed barrier can leave a clear for an upcoming load action.
    /// On the first pass that could sample the same aspect, it must instead
    /// have been stored already. A writable aspect can still take its clear.
    #[test]
    fn read_only_views_see_earlier_clears_in_texture_memory() {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, allocator_release, create_allocator, create_list, list_release};
        use crate::metal::stream::Kind;
        if crate::metal::metal().is_none() {
            println!("SKIPPED read_only_views_see_earlier_clears_in_texture_memory: no Metal bridge");
            return;
        }
        let null: This = std::ptr::null();
        let (mut allocator, mut list) = (null, null);
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), 0);
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), 0);
        let plain = crate::resource::test_texture_depth(16, 16);
        let both = crate::resource::test_texture_shaped(16, 16, 45, 1, 2, 1, 1);
        let mut slot = [0u64; 14];
        let cpu = slot.as_mut_ptr() as u64;
        for (target, format, aspects) in [(plain, 40, 1), (both, 45, 3)] {
            for wait in [true, false] {
                for clear in 1..=aspects {
                    for read in 0..=aspects {
                        with_state(list, |r| {
                            *r = Recording { past_pass: Some(false), past_barrier_test: Some(wait), ..Recording::default() };
                        });
                        crate::descriptor::create_dsv(null, target, &[format, 3, 0, 0, 0, 0], cpu);
                        clear_dsv(list, cpu, clear, 0.125, 57, 0, std::ptr::null());
                        crate::descriptor::create_dsv(null, target, &[format, 3, read, 0, 0, 0], cpu);
                        with_state(list, |r| {
                            r.barrier_recorded(true, true, &[], Vec::new());
                            r.depth = Some(crate::descriptor::dsv_record(cpu).unwrap());
                            assert!(r.pass());
                            let separate = !wait || clear & read != 0;
                            assert_eq!(told(r), if separate { "PCEBP" } else { "BPC" },
                                "format={format}, wait={wait}, clear={clear}, read={read}");
                            let last = commands(r.current.stream.words()).last().unwrap();
                            assert_eq!(last.0, Kind::Pass as u64);
                            assert_eq!(last.1[42] & Stream::PASS_DEPTH_READ_ONLY_BIT != 0, read & 1 != 0);
                            assert_eq!(last.1[46] & Stream::PASS_DEPTH_READ_ONLY_BIT != 0, read & 2 != 0);
                            assert_eq!(last.1[42] & 255, u64::from(!separate && clear & 1 != 0));
                            assert_eq!(last.1[46] & 255, u64::from(!separate && clear & 2 != 0));
                            r.end_pass();
                        });
                    }
                }
            }
        }
        list_release(list);
        allocator_release(allocator);
    }

    /// Whole numbers cleared into a normalized texture: each channel's bits.
    #[test]
    fn whole_numbers_clear_a_normalized_texture_by_its_channels_bits() {
        use crate::metal::format::mtl;
        let of = |format, values| uint_clear_words(format, values).map(f32::from_bits);
        assert_eq!(of(mtl::RGBA8_UNORM, [0, 1, 255, u32::MAX]), [0.0, 1.0 / 255.0, 1.0, 1.0]);
        assert_eq!(of(mtl::RGBA8_SNORM, [0, 0x7F, 0x80, 0xFF]), [0.0, 1.0, -1.0, -1.0 / 127.0]);
        assert_eq!(of(mtl::RGBA16_UNORM, [0, 1, 0x1_8000, 0xFFFF]), [0.0, 1.0 / 65535.0, 32768.0 / 65535.0, 1.0]);
        assert_eq!(of(mtl::RGBA16_SNORM, [0, 0x7FFF, 0x8000, 0xFFFF]), [0.0, 1.0, -1.0, -1.0 / 32767.0]);
        assert_eq!(of(mtl::RGB10A2_UNORM, [0, 1023, 511, 3]), [0.0, 1.0, 511.0 / 1023.0, 1.0]);
        assert_eq!(of(mtl::RGB10A2_UNORM, [0, 0, 0, 1])[3], 1.0 / 3.0);
        assert_eq!(of(mtl::R32_FLOAT, [0, 2, 5, 10]), [0.0, 2.0, 5.0, 10.0]);
    }

    /// `VICTORY_METAL_RECT_VERTEX`: a rectangle list is drawn by its second
    /// pipeline with twice the vertices where the list is of the half that
    /// does, else through the geometry program; an indexed one always through
    /// that. The program is the title's own.
    #[test]
    #[ignore = "needs VICTORY_METAL_RECT_VERTEX=1 and VICTORY_TEST_DUMP_DIR, the title's programs"]
    fn rectangle_lists_are_drawn_by_either_pipeline() {
        use crate::metal::stream::Kind;
        let dir = std::env::var("VICTORY_TEST_DUMP_DIR").expect("the folder");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("30ee260ef303ac7b.vertex.cdxil")).expect("the program");
        let pipeline = crate::pipeline::rectangles_for_test(&bytes);
        let p = crate::pipeline::metal_pipeline(pipeline).expect("made");
        let (second, sizes) = (p.rect_vertex.expect("a second pipeline"), p.geometry.expect("a geometry program"));
        assert!(second != p.handle);
        let depth = crate::resource::test_texture_depth(64, 64);
        let mut recorded = Vec::new();
        for by_vertices in [true, false] {
            let mut r = Recording { rect_vertex: Some(by_vertices), topology: RECTANGLE_LIST, pipeline: pipeline as usize, ..Recording::default() };
            r.depth = Some(RtvRecord::whole(depth));
            assert!(r.pass());
            for (vertices, instances) in [(3, 1), (7, 5), (2, 1), (6, 0)] {
                r.draw(vertices, instances, 0, 9);
            }
            assert!(!r.rect_draw);
            r.end_pass();
            let of = |kind: Kind| r.current.stream.operands(kind);
            if by_vertices {
                assert_eq!(of(Kind::RenderPipeline).iter().map(|o| o[0]).collect::<Vec<_>>(), [second]);
                assert_eq!(of(Kind::Draw), [[3, 0, 6, 1, 9], [3, 0, 12, 5, 9]]);
                assert!(of(Kind::DrawGeometry).is_empty());
            } else {
                assert_eq!(of(Kind::RenderPipeline).iter().map(|o| o[0]).collect::<Vec<_>>(), [p.handle]);
                assert!(of(Kind::Draw).is_empty());
                let drawn = of(Kind::DrawGeometry);
                assert_eq!(drawn[0][2..], [3, 1, 0, 0, 9, sizes[0], sizes[1], sizes[2]]);
            }
            recorded.push(r);
        }
    }

    /// A slice in a shadow array also belongs to the layered view. Check
    /// actual D16 and RGBA8 values after batching, a matching load action
    /// and a repeated clear, with and without waiting past unrelated passes.
    #[test]
    fn overlapping_shadow_and_color_clears_keep_the_latest_value() {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, allocator_release, create_allocator, create_list, list_release};
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED overlapping_shadow_and_color_clears_keep_the_latest_value: no Metal bridge");
            return;
        };
        let null: This = std::ptr::null();
        let (mut allocator, mut list) = (null, null);
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), 0);
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), 0);
        let depth = crate::resource::test_texture_shaped(16, 16, 55, 1, 6, 4, 2);
        let color = crate::resource::test_target_array(16, 16, 28, 4, 2);
        let d = crate::metal::texture::texture(depth).unwrap();
        let c = crate::metal::texture::texture(color).unwrap();
        let plane = &d.depth_twin().unwrap().planes[0];
        let mut slot = [0u64; 14];
        let cpu = slot.as_mut_ptr() as u64;
        // First slice, number of slices, clear value. Read mip one from
        // every slice so a correction cannot silently erase its neighbors.
        let one = (1, 1, 0.0f32);
        let all = (0, 4, 1.0f32);
        let cases: &[(&[(u32, u32, f32)], bool, bool)] = &[
            (&[one, all], false, true),
            (&[all, one], true, false),
            (&[all, one, all], false, true),
            (&[all, one], false, false),
        ];
        let out = m.new_buffer(2 * cases.len() * 4 * 4096).unwrap();
        for (i, &(changes, draw, _)) in cases.iter().cycle().take(2 * cases.len()).enumerate() {
            with_state(list, |r| r.past_pass = Some(i >= cases.len()));
            for &(first, count, value) in changes {
                crate::descriptor::create_dsv(null, depth, &[55, 4, 0, 1, first, count], cpu);
                clear_dsv(list, cpu, 1, value, 0, 0, std::ptr::null());
                with_state(list, |r| {
                    let view = RtvRecord::slices(color, 28, 1, first, count);
                    r.clear_target(&view, [value; 4], &[]);
                });
            }
            crate::descriptor::create_dsv(null, depth, &[55, 4, 0, 1, 0, 4], cpu);
            with_state(list, |r| {
                if draw {
                    r.depth = Some(crate::descriptor::dsv_record(cpu).unwrap());
                    r.colors = vec![Some(RtvRecord::slices(color, 28, 1, 0, 4))];
                    assert!(r.pass());
                    r.end_pass();
                    r.depth = None;
                    r.colors.clear();
                } else {
                    r.flush_pending_clears(ClearWhy::Dispatch);
                }
                assert!(r.pending_clears.is_empty());
                let s = &mut r.current.stream;
                s.barrier();
                assert!(d.record_twin_sync(false, s));
                s.barrier();
                for layer in 0..4 {
                    let at = (4 * i as u64 + u64::from(layer)) * 4096;
                    s.download(plane.handle, 1, layer, [0; 3], [8, 8, 1], out.handle, at, 256, 2048);
                    s.download(c.handle, 1, layer, [0; 3], [8, 8, 1], out.handle, at + 2048, 256, 2048);
                }
                s.barrier();
            });
        }
        with_state(list, |r| {
            let serial = m.submit(&mut r.current.stream).unwrap();
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        });
        assert_eq!(m.errors(), 0);
        let mut wrong = Vec::new();
        for (i, &(_, _, all_white)) in cases.iter().cycle().take(2 * cases.len()).enumerate() {
            for layer in 0..4 {
                let want = if all_white || layer != 1 { 255u8 } else { 0 };
                for (offset, bytes) in [(0, 16), (2048, 32)] {
                    let start = out.cpu + (4 * i + layer) * 4096 + offset;
                    for y in 0..8 {
                        // SAFETY: each completed download holds 8 rows of
                        // at most 32 bytes, spaced 256 bytes apart.
                        let row = unsafe { std::slice::from_raw_parts((start + y * 256) as *const u8, bytes) };
                        if row.iter().any(|&v| v != want) {
                            wrong.push((i, layer, bytes, y));
                            break;
                        }
                    }
                }
            }
        }
        m.release(out.handle);
        list_release(list);
        allocator_release(allocator);
        assert!(wrong.is_empty(), "case/layer/row bytes/first wrong row: {wrong:?}");
    }

    /// `VICTORY_METAL_AB=clearpass`: the halves by frames, and the setting.
    #[test]
    fn the_halves_of_a_run_are_blocks_of_frames() {
        const H: u64 = HALF_FRAMES;
        for (from, to) in [(0, 0), (0, H), (0, H + 1), (H - 1, 2 * H + 1), (H + 9, H + 10), (100, 5000), (2 * H - 1, 2 * H), (2 * H, 4 * H)] {
            let b = (from..to).filter(|&f| half_b(f)).count() as u64;
            assert_eq!(frames_by_half(from, to), [to - from - b, b], "{from}..{to}");
        }
        assert!(!half_b(H - 1) && half_b(H) && half_b(2 * H - 1) && !half_b(2 * H));
        use PastPass::{Halves, Off, On};
        for (on, ab, want) in [
            (false, None, Off),
            (false, Some("clearpass"), Off),
            (true, None, On),
            (true, Some("bounds"), On),
            (true, Some("clearpass"), Halves),
        ] {
            assert_eq!(past_pass_rule(on, ab), want, "{on} {ab:?}");
        }
    }

    /// `VICTORY_METAL_CLEAR_PAST_PASS`: what a clear, passes to other
    /// targets and barriers record in every order, with the switch and
    /// without (B a barrier, P a pass, E its end, C the pass clears a
    /// target at its load), and with `VICTORY_METAL_CLEAR_PAST_BARRIER`.
    #[test]
    fn clears_wait_past_passes_to_other_targets_until_a_barrier() {
        let name = "clears_wait_past_passes_to_other_targets_until_a_barrier";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        let [a, b, c] = [(); 3].map(|_| crate::resource::test_target(64, 64, 28));
        let array = crate::resource::test_target_array(64, 64, 28, 4, 2);
        let one = |level, slice| RtvRecord::slices(array, 28, level, slice, 1);
        let clear = |r: &mut Recording, v: RtvRecord| r.clear_target(&v, [1.0, 0.0, 0.0, 1.0], &[]);
        let pass = |r: &mut Recording, v: RtvRecord| {
            r.colors = vec![Some(v)];
            assert!(r.pass());
        };
        let whole = RtvRecord::whole;
        let global = |r: &mut Recording| r.barrier_recorded(true, true, &[], Vec::new());
        let named = |r: &mut Recording, res| r.barrier_recorded(false, true, &[res], Vec::new());
        // With the switch, without it.
        let both = |past_barrier: bool, f: &dyn Fn(&mut Recording)| {
            [true, false].map(|on| {
                let mut r = Recording { past_barrier_test: Some(past_barrier), past_pass: Some(on), ..Recording::default() };
                f(&mut r);
                told(&r)
            })
        };
        // The clear waits for its own pass, past one other or more.
        assert_eq!(both(false, &|r| { clear(r, whole(a)); pass(r, whole(b)); pass(r, whole(a)); }), ["PEPC", "PCEPEP"]);
        assert_eq!(both(false, &|r| { clear(r, whole(a)); pass(r, whole(b)); pass(r, whole(c)); pass(r, whole(a)); }), ["PEPEPC", "PCEPEPEP"]);
        // A barrier between the clear and the other pass: as without it.
        for res in [a, b, c] {
            let [on, off] = both(false, &|r| { clear(r, whole(a)); named(r, res); pass(r, whole(b)); pass(r, whole(a)); });
            assert_eq!(on, off, "a barrier before the pass");
        }
        assert_eq!(both(false, &|r| { clear(r, whole(a)); global(r); pass(r, whole(b)); pass(r, whole(a)); }), ["PCEBPEP"; 2]);
        assert_eq!(both(true, &|r| { clear(r, whole(a)); global(r); pass(r, whole(b)); pass(r, whole(a)); }), ["PCEBPEP"; 2]);
        // A barrier after the other pass: the clear goes before it, or with
        // the other switch past that too.
        assert_eq!(both(false, &|r| { clear(r, whole(a)); pass(r, whole(b)); global(r); pass(r, whole(a)); }), ["PEPCEBP", "PCEPEBP"]);
        assert_eq!(both(true, &|r| { clear(r, whole(a)); pass(r, whole(b)); global(r); pass(r, whole(a)); }), ["PEBPC", "PCEPEBP"]);
        // One that names the cleared target flushes it; one that names
        // another leaves it to the next pass, which flushes it.
        assert_eq!(both(false, &|r| { clear(r, whole(a)); pass(r, whole(b)); named(r, a); }), ["PEPCEB", "PCEPB"]);
        assert_eq!(both(false, &|r| { clear(r, whole(a)); pass(r, whole(b)); named(r, c); pass(r, whole(c)); }), ["PBEPCEP", "PCEPBEP"]);
        // A clear after the barrier is a clear with none since.
        assert_eq!(both(false, &|r| { clear(r, whole(a)); global(r); clear(r, whole(a)); pass(r, whole(b)); pass(r, whole(a)); })[0], "PCEBPEPC");
        // Other work and the close flush it, after the pass it waited past.
        assert_eq!(both(false, &|r| { clear(r, whole(a)); pass(r, whole(b)); r.flush_pending_clears(ClearWhy::Dispatch); r.end_pass(); }), ["PEPCE", "PCEPE"]);
        // Another slice or level is another target; a pass to all of them is not.
        assert_eq!(both(false, &|r| { clear(r, one(0, 0)); pass(r, one(0, 1)); pass(r, one(0, 0)); })[0], "PEPC");
        assert_eq!(both(false, &|r| { clear(r, one(1, 0)); pass(r, one(0, 0)); pass(r, one(1, 0)); })[0], "PEPC");
        let all = RtvRecord::slices(array, 28, 0, 0, 4);
        assert_eq!(both(false, &|r| { clear(r, one(0, 2)); pass(r, all); }), ["PCEP"; 2]);
        assert_eq!(both(false, &|r| { clear(r, all); pass(r, one(0, 2)); }), ["PCEP"; 2]);
        // Two clears of some of the same slices keep their order: neither
        // waits, and a second one flushes the first that did.
        assert_eq!(both(false, &|r| { clear(r, all); clear(r, one(0, 1)); pass(r, whole(b)); }), ["PCEPCEP"; 2]);
        assert_eq!(both(false, &|r| { clear(r, all); pass(r, whole(b)); clear(r, one(0, 1)); pass(r, all); })[0], "PEPCEPCEP");
        // A cleared depth target waits past a colour pass.
        let depth = crate::resource::test_texture_depth(64, 64);
        let depth_clear = |r: &mut Recording| {
            let (a, tex, size, slice_count, view_format) = attachment(&whole(depth), true).expect("a depth target");
            let (color, dval, sval) = ([0.0; 4], 0.5, 0);
            r.pending_clears.push(PendingClear { resource: depth, a, tex, size, slice_count, view_format, depth: true, flags: 1, color, dval, sval, barrier: false, past_pass: false, memory: crate::resource::texture_span(depth).expect("its memory") });
        };
        let to_depth = |r: &mut Recording| {
            r.depth = Some(whole(depth));
            pass(r, whole(b));
        };
        assert_eq!(both(false, &|r| { depth_clear(r); pass(r, whole(b)); to_depth(r); }), ["PEPC", "PCEPEP"]);
    }

    /// The default path need not keep clears past unrelated passes to
    /// encounter aliases. A copy can name the same texture by a different
    /// resource before any draw, as either its source or its destination.
    #[test]
    fn copies_see_the_last_clear_through_a_second_resource() {
        use crate::metal::texture::texture;
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED copies_see_the_last_clear_through_a_second_resource: no Metal bridge");
            return;
        };
        let [a, same, inside] = crate::resource::test_targets_in_one_memory(256, 256, 28);
        let other = crate::resource::test_target(256, 256, 28);
        let t = texture(a).expect("target");
        let u = texture(other).expect("other");
        assert!(Arc::ptr_eq(&t, &texture(same).unwrap()));
        assert_ne!(t.memory, texture(inside).unwrap().memory);
        let red = [1.0, 0.0, 0.0, 1.0];
        let black = [0.0, 0.0, 0.0, 1.0];
        let out = m.new_buffer(4 * 256).expect("readback");
        for past in [false, true] {
            for as_source in [true, false] {
                let mut r = Recording { past_pass: Some(past), ..Recording::default() };
                r.clear_target(&RtvRecord::whole(a), black, &[]);
                r.clear_target(&RtvRecord::whole(other), red, &[]);
                r.flush_pending_clears(ClearWhy::Dispatch);
                r.clear_target(&RtvRecord::whole(a), if as_source { red } else { black }, &[]);
                if !past {
                    // A different base does not share this texture.
                    r.flush_clears_for(inside, ClearWhy::Copy);
                    assert_eq!(r.pending_clears.len(), 1);
                }
                let (dst, src, dest) = if as_source { (other, same, &u) } else { (same, other, &t) };
                assert!(r.copy_whole(dst, src));
                r.flush_pending_clears(ClearWhy::Close);
                let s = &mut r.current.stream;
                s.barrier();
                s.download(dest.handle, 0, 0, [8, 8, 0], [4, 4, 1], out.handle, 0, 256, 1024);
                let serial = m.submit(s).expect("submit");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
                assert_eq!(m.errors(), 0);
                for y in 0..4 {
                    // SAFETY: completed readback with four 16-byte rows pitched at 256.
                    let row = unsafe { std::slice::from_raw_parts((out.cpu + 256 * y) as *const u8, 16) };
                    assert!(row.chunks_exact(4).all(|v| v == [255u8, 0, 0, 255]), "past={past} as_source={as_source} y={y}");
                }
            }
            let mut r = Recording { past_pass: Some(past), ..Recording::default() };
            r.clear_target(&RtvRecord::whole(a), red, &[]);
            r.barrier_recorded(false, true, &[same], Vec::new());
            assert_eq!(told(&r), "PCEB", "past={past}");
        }
        m.release(out.handle);
    }

    /// Two resources of the title's in one memory are one texture here, and a
    /// third in some of it another: what is done to one finds the clear of
    /// the other that waited past a pass.
    #[test]
    fn a_waiting_clear_is_found_through_every_resource_of_its_memory() {
        let name = "a_waiting_clear_is_found_through_every_resource_of_its_memory";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        // (8 bytes a texel: the third is in the half past 4 bytes a texel.)
        let [a, same, inside] = crate::resource::test_targets_in_one_memory(512, 512, 10);
        let b = crate::resource::test_target(64, 64, 28);
        let whole = RtvRecord::whole;
        let of = |r| crate::metal::texture::texture(r).expect("a target");
        assert!(Arc::ptr_eq(&of(a), &of(same)) && !Arc::ptr_eq(&of(a), &of(inside)), "{name}: one texture, and another");
        let pass = |r: &mut Recording, v: RtvRecord| {
            r.colors = vec![Some(v)];
            assert!(r.pass());
        };
        let red = [1.0, 0.0, 0.0, 1.0];
        let on = |f: &dyn Fn(&mut Recording)| {
            let mut r = Recording { past_barrier_test: Some(false), past_pass: Some(true), ..Recording::default() };
            r.clear_target(&whole(a), red, &[]);
            pass(&mut r, whole(b));
            assert_eq!((r.pending_clears.len(), told(&r).as_str()), (1, "P"), "{name}: it waits past the pass to b");
            f(&mut r);
            told(&r)
        };
        for other in [same, inside] {
            // A barrier on the other, for the open pass or a copy to read it.
            assert_eq!(on(&|r| r.barrier_recorded(false, true, &[other], Vec::new())), "PEPCEB");
            // A copy from it with no barrier at all.
            assert_eq!(on(&|r| r.flush_clears_for(other, ClearWhy::Copy)), "PEPCE");
            // A pass to it. (The same texture: the pass takes the clear.)
            assert_eq!(on(&|r| pass(r, whole(other))), if other == same { "PEPC" } else { "PEPCEP" });
        }
        // A clear through the other resource replaces it, and one of another
        // texture there flushes it first.
        assert_eq!(on(&|r| { r.clear_target(&whole(same), red, &[]); pass(r, whole(a)); }), "PEPC");
        assert_eq!(on(&|r| r.clear_target(&whole(inside), red, &[])), "PEPCE");
        // Beside it: nothing to do with it.
        assert_eq!(on(&|r| r.flush_clears_for(b, ClearWhy::Copy)), "P");
    }

    /// Metal redirects recorded handles of promoted render targets. Two
    /// clears from opposite sides of that change still name one subresource.
    #[test]
    fn pending_clears_follow_render_target_promotion() {
        use crate::metal::texture::{TEST_LAZY, note_unordered, texture};
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED pending_clears_follow_render_target_promotion: no Metal bridge");
            return;
        };
        for (first, count) in [(1, 1), (0, 4), (1, 2), (2, 2)] {
            let prev = TEST_LAZY.replace(true);
            let resource = crate::resource::test_target_array(16, 16, 28, 4, 2);
            let old = texture(resource);
            TEST_LAZY.set(prev);
            let old = old.expect("lazy texture");
            let mut r = Recording { past_pass: Some(false), ..Recording::default() };
            let one = RtvRecord::slices(resource, 28, 1, 1, 1);
            let range = RtvRecord::slices(resource, 28, 1, first, count);
            r.clear_target(&one, [0.0; 4], &[]);
            note_unordered(&old);
            let new = old.promoted().expect("promoted");
            assert_ne!(old.handle, new.handle);
            assert!(Arc::ptr_eq(&new, &texture(resource).unwrap()));
            r.clear_target(&range, [1.0; 4], &[]);
            r.flush_pending_clears(ClearWhy::Dispatch);
            // Never submit one pass with the same slice twice, even on a broken build.
            assert_eq!(told(&r), "PCEPCE", "first={first} count={count}");
            let out = m.new_buffer(2048).expect("readback");
            let s = &mut r.current.stream;
            s.barrier();
            s.download(new.handle, 1, 1, [0; 3], [8, 8, 1], out.handle, 0, 256, 2048);
            let serial = m.submit(s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
            assert_eq!(m.errors(), 0);
            let value = if first > 1 { 0u8 } else { 255u8 };
            for y in 0..8 {
                // SAFETY: the completed download spans eight rows of 32 bytes, pitched at 256.
                let row = unsafe { std::slice::from_raw_parts((out.cpu + y * 256) as *const u8, 32) };
                assert_eq!(row, &[value; 32], "first={first} count={count} row={y}");
            }
            m.release(out.handle);
        }
    }

    /// A depth target's clear that waits goes before a copy of what a
    /// program wrote into its twin.
    #[test]
    fn a_waiting_depth_clear_goes_before_a_twin_copy() {
        use crate::metal::stream::Kind;
        use crate::metal::texture::{DEPTH, TWIN};
        let name = "a_waiting_depth_clear_goes_before_a_twin_copy";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        let (depth, b) = (crate::resource::test_texture_depth(64, 64), crate::resource::test_target(64, 64, 28));
        let mut r = Recording { past_pass: Some(true), ..Recording::default() };
        let (a, tex, size, slice_count, view_format) = attachment(&RtvRecord::whole(depth), true).expect("a depth target");
        let t = tex.clone();
        assert!(t.depth_twin().is_some(), "{name}: a twin");
        r.use_depth_twin(&t, DEPTH, true);
        let memory = r.clear_memory(depth);
        r.pending_clears.push(PendingClear {
            resource: depth, a, tex, size, slice_count, view_format, depth: true, flags: 1, color: [0.0; 4], dval: 0.5, sval: 0, barrier: false, past_pass: false, memory,
        });
        r.colors = vec![Some(RtvRecord::whole(b))];
        assert!(r.pass());
        r.use_depth_twin(&t, TWIN, true);
        let kinds = r.current.stream.kinds();
        let sync = kinds.iter().position(|&k| k == Kind::SyncDepth as u64).expect("a copy to the twin");
        assert_eq!(kinds[..sync].iter().filter(|&&k| k == Kind::Pass as u64).count(), 2, "{name}: {kinds:?}");
        assert!(r.pending_clears.is_empty());
    }

    /// Refuse first the colour subrange and then the depth subrange of
    /// a layered pass. Either reduces the whole pass to one slice, but
    /// the clears recorded before it still span both of their slices.
    #[test]
    fn layered_clears_survive_a_refused_pass_view() {
        use super::super::{ALLOCATOR_IIDS, LIST_IIDS, allocator_release, create_allocator, create_list, list_release};
        use crate::metal::texture::{REFUSE_DEPTH_VIEW, texture};
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED layered_clears_survive_a_refused_pass_view: no Metal bridge");
            return;
        };
        let null: This = std::ptr::null();
        let (mut allocator, mut list) = (null, null);
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), 0);
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), 0);
        let depth = crate::resource::test_texture_shaped(16, 16, 55, 1, 6, 4, 2);
        let color = crate::resource::test_target_array(16, 16, 28, 4, 2);
        let (d, c) = (texture(depth).unwrap(), texture(color).unwrap());
        let plane = &d.depth_twin().unwrap().planes[0];
        let mut slot = [0u64; 14];
        let cpu = slot.as_mut_ptr() as u64;
        let out = m.new_buffer(4 * 4096).expect("readback");
        for refuse in [None, Some(c.handle), Some(d.handle)] {
            // Start every case from black in all layers, then clear only
            // the middle two to white and begin a pass on those two.
            for (first, count, value) in [(0, 4, 0.0), (1, 2, 1.0)] {
                crate::descriptor::create_dsv(null, depth, &[55, 4, 0, 1, first, count], cpu);
                clear_dsv(list, cpu, 1, value, 0, 0, std::ptr::null());
                with_state(list, |r| {
                    let view = RtvRecord::slices(color, 28, 1, first, count);
                    r.clear_target(&view, [value; 4], &[]);
                    if first == 0 {
                        r.flush_pending_clears(ClearWhy::Dispatch);
                    } else {
                        r.colors = vec![Some(view)];
                        r.depth = Some(crate::descriptor::dsv_record(cpu).unwrap());
                    }
                });
            }
            with_state(list, |r| {
                REFUSE_DEPTH_VIEW.set(refuse.map(|t| (t, 1)));
                assert!(r.pass());
                assert_eq!(REFUSE_DEPTH_VIEW.take(), None);
                r.end_pass();
                assert!(r.pending_clears.is_empty());
                let s = &mut r.current.stream;
                s.barrier();
                assert!(d.record_twin_sync(false, s));
                s.barrier();
                for layer in 0..4 {
                    let at = u64::from(layer) * 4096;
                    s.download(plane.handle, 1, layer, [0; 3], [8, 8, 1], out.handle, at, 256, 2048);
                    s.download(c.handle, 1, layer, [0; 3], [8, 8, 1], out.handle, at + 2048, 256, 2048);
                }
                let serial = m.submit(s).expect("submit");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
                assert_eq!(m.errors(), 0);
                *s = Stream::default();
            });
            for layer in 0..4 {
                let want = if layer == 1 || layer == 2 { 255u8 } else { 0 };
                for (offset, bytes) in [(0, 16), (2048, 32)] {
                    for y in 0..8 {
                        let start = out.cpu + layer * 4096 + offset + y * 256;
                        // SAFETY: completed readback, 8 rows at a pitch of 256.
                        let row = unsafe { std::slice::from_raw_parts(start as *const u8, bytes) };
                        assert!(row.iter().all(|&n| n == want), "refuse={refuse:?} layer={layer} bytes={bytes} y={y}");
                    }
                }
            }
        }
        m.release(out.handle);
        list_release(list);
        allocator_release(allocator);
    }

    /// The commands of `r` for the table above.
    fn told(r: &Recording) -> String {
        use crate::metal::stream::Kind;
        let mut out = String::new();
        for (kind, o) in commands(r.current.stream.words()) {
            if kind == Kind::Barrier as u64 {
                out.push('B');
            } else if kind == Kind::EndPass as u64 {
                out.push('E');
            } else if kind == Kind::Pass as u64 {
                out.push('P');
                if (0..8).map(|i| 5 * i).chain([40, 44]).any(|i| o[i] != 0 && o[i + 2] & 0xff == 1) {
                    out.push('C');
                }
            }
        }
        out
    }

    fn commands(words: &[u64]) -> impl Iterator<Item = (u64, &[u64])> {
        let mut at = 0;
        std::iter::from_fn(move || {
            let head = *words.get(at)?;
            let len = ((head >> 16) & 0xffff).max(1) as usize;
            let command = (head & 0xffff, &words[at + 1..at + len]);
            at += len;
            Some(command)
        })
    }

    /// Clears, passes, barriers and reads in orders by chance, of three
    /// targets and the slices of a fourth: with `VICTORY_METAL_CLEAR_PAST_PASS`
    /// and `VICTORY_METAL_CLEAR_PAST_BARRIER` in every combination, each draw
    /// and dispatch finds in every target a barrier made readable, and in
    /// those it draws to, what the title's calls say; and so at the end.
    /// What a target holds is followed through the recorded commands: its
    /// last clear and the draws since. (Where the recorder is wrong with
    /// neither switch, the same wrong will do: it may lose the order of two
    /// clears of some of the same slices with nothing between, those of a
    /// slice and of the whole array, as it did before the switch.)
    #[test]
    fn what_is_read_is_the_same_with_clears_that_wait_past_passes() {
        use crate::metal::stream::Kind;
        use std::collections::HashMap;
        let name = "what_is_read_is_the_same_with_clears_that_wait_past_passes";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        }
        let [first, again, _] = crate::resource::test_targets_in_one_memory(128, 128, 28);
        let single = [first, crate::resource::test_target(128, 128, 28), crate::resource::test_target(128, 128, 28)];
        let array = crate::resource::test_target_array(128, 128, 28, 3, 1);
        // Views: each target, each slice of the array, all of the array, and
        // the first target through another resource in its memory.
        // (resource, view, the subresources by number: 0 to 2, then the slices)
        let mut views: Vec<(This, RtvRecord, Vec<usize>)> = single.iter().enumerate().map(|(i, &t)| (t, RtvRecord::whole(t), vec![i])).collect();
        views.extend((0..3).map(|s| (array, RtvRecord::slices(array, 28, 0, s, 1), vec![3 + s as usize])));
        views.push((array, RtvRecord::slices(array, 28, 0, 0, 3), vec![3, 4, 5]));
        views.push((again, RtvRecord::whole(again), vec![0]));
        let place: HashMap<u64, usize> =
            single.iter().chain([&array]).enumerate().map(|(i, &t)| (crate::metal::texture::texture(t).expect("target").handle, i)).collect();
        const READ: u32 = 1;
        #[derive(Clone, Copy, Debug)]
        enum Op {
            Clear(usize),
            /// A pass to a view and a second one, with a draw.
            Draw(usize, usize),
            Global,
            Named(usize),
            Dispatch,
            /// The read of a barriered target by a copy: flushes its clears alone.
            Copy(usize),
        }
        let two = |v: usize, w: usize| views[v].2.len() == 1 && views[w].2.len() == 1 && views[v].2 != views[w].2;
        let record = |ops: &[Op], past_pass: bool, past_barrier: bool| {
            let mut r = Recording { past_barrier_test: Some(past_barrier), past_pass: Some(past_pass), ..Recording::default() };
            for (id, op) in ops.iter().enumerate() {
                match *op {
                    Op::Clear(v) => r.clear_target(&views[v].1, [id as f32, 0.0, 0.0, 1.0], &[]),
                    Op::Draw(v, w) => {
                        r.colors = vec![Some(views[v].1)];
                        if two(v, w) {
                            r.colors.push(Some(views[w].1));
                        }
                        assert!(r.pass());
                        r.current.stream.stencil_ref(id as u32, 0);
                    }
                    Op::Global => r.barrier_recorded(true, true, &[], Vec::new()),
                    Op::Named(v) => r.barrier_recorded(false, true, &[views[v].0], Vec::new()),
                    Op::Dispatch => {
                        r.flush_pending_clears(ClearWhy::Dispatch);
                        r.end_pass();
                        r.current.stream.stencil_ref(id as u32, READ);
                    }
                    Op::Copy(v) => {
                        r.flush_clears_for(views[v].0, ClearWhy::Copy);
                        r.end_pass();
                        r.current.stream.stencil_ref(id as u32, READ);
                    }
                }
            }
            r.flush_pending_clears(ClearWhy::Close);
            r.end_pass();
            r
        };
        // What each subresource holds at each draw or read, and at the end.
        let follow = |r: &Recording| {
            let mut held: [Vec<u64>; 6] = Default::default();
            let mut seen: HashMap<u64, [Vec<u64>; 6]> = HashMap::new();
            let (mut open, mut passes): (Vec<usize>, usize) = (Vec::new(), 0);
            for (kind, o) in commands(r.current.stream.words()) {
                if kind == Kind::Pass as u64 {
                    passes += 1;
                    assert!(open.is_empty(), "a pass in a pass");
                    for c in (0..8).map(|i| &o[5 * i..5 * i + 5]).filter(|c| c[0] != 0) {
                        let (target, slice) = (place[&c[0]], (c[1] >> 16) as usize);
                        let layers = if target == 3 { o[51].max(1) as usize } else { 1 };
                        for s in 0..layers {
                            let at = if target == 3 { 3 + slice + s } else { target };
                            if c[2] & 0xff == 1 {
                                held[at] = vec![1 << 32 | c[3] & 0xffff_ffff];
                            }
                            open.push(at);
                        }
                    }
                } else if kind == Kind::EndPass as u64 {
                    open.clear();
                } else if kind == Kind::StencilRef as u64 {
                    seen.insert(o[0], held.clone());
                    open.iter().for_each(|&at| held[at].push(o[0]));
                }
            }
            seen.insert(u64::MAX, held);
            (seen, passes)
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut chance = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % n
        };
        let (mut passes, mut reads, mut wrong) = ([0usize; 4], 0usize, [0usize; 4]);
        for round in 0..8000 {
            // First with clears of the whole array and no second resource,
            // then the other way round: then the switch must be right alone.
            if round == 4000 {
                println!("{reads} reads; wrong {wrong:?} (for the order of two clears); passes recorded: neither switch {}, past passes {}, past barriers {}, both {}", passes[0], passes[1], passes[2], passes[3]);
                assert!(wrong[1] <= wrong[0] && wrong[0] * 100 < reads, "{wrong:?} of {reads}");
                assert!(passes[1] < passes[0] && passes[3] < passes[2], "{passes:?}");
                (passes, reads, wrong) = ([0; 4], 0, [0; 4]);
            }
            let late = round >= 4000;
            let ops: Vec<Op> = (0..4 + chance(14))
                .map(|_| match chance(16) {
                    0..5 if late => Op::Clear([0, 1, 2, 3, 4, 5, 7][chance(7)]),
                    0..5 => Op::Clear(chance(7)),
                    5..11 => Op::Draw(chance(7 + usize::from(late)), chance(7 + usize::from(late))),
                    11 => Op::Global,
                    12 | 13 => Op::Named(chance(7 + usize::from(late))),
                    14 => Op::Dispatch,
                    _ => Op::Copy(chance(7 + usize::from(late))),
                })
                .collect();
            // What may be looked at, by op: the targets a barrier followed the
            // last write of (the title may read them), and those drawn to.
            let mut written = [false; 6];
            let mut may: HashMap<u64, Vec<usize>> = HashMap::new();
            // And what each holds there by the title's calls.
            let mut right: [Vec<u64>; 6] = Default::default();
            let mut truth: HashMap<u64, [Vec<u64>; 6]> = HashMap::new();
            for (id, op) in ops.iter().enumerate() {
                let drawn = |v: usize, w: usize| {
                    views[v].2.iter().chain(two(v, w).then_some(&views[w].2).into_iter().flatten()).copied().collect::<Vec<_>>()
                };
                truth.insert(id as u64, right.clone());
                match *op {
                    Op::Clear(v) => views[v].2.iter().for_each(|&s| right[s] = vec![1 << 32 | u64::from((id as f32).to_bits())]),
                    Op::Draw(v, w) => drawn(v, w).into_iter().for_each(|s| right[s].push(id as u64)),
                    _ => {}
                }
                let readable = |written: &[bool; 6]| (0..6).filter(|&s| !written[s]).collect::<Vec<_>>();
                match *op {
                    Op::Clear(v) => views[v].2.iter().for_each(|&s| written[s] = true),
                    Op::Draw(v, w) => {
                        let to = drawn(v, w);
                        let mut all = readable(&written);
                        all.extend(&to);
                        to.iter().for_each(|&s| written[s] = true);
                        may.insert(id as u64, all);
                    }
                    Op::Global => written = [false; 6],
                    Op::Named(v) => (0..6).filter(|&s| views.iter().any(|x| x.0 == views[v].0 && x.2.contains(&s))).for_each(|s| written[s] = false),
                    Op::Dispatch => {
                        may.insert(id as u64, readable(&written));
                    }
                    Op::Copy(v) => {
                        may.insert(id as u64, readable(&written).into_iter().filter(|s| views[v].2.contains(s)).collect());
                    }
                }
            }
            may.insert(u64::MAX, (0..6).collect());
            truth.insert(u64::MAX, right);
            let mut first = None;
            for (k, (past_pass, past_barrier)) in [(false, false), (true, false), (false, true), (true, true)].into_iter().enumerate() {
                let (seen, n) = follow(&record(&ops, past_pass, past_barrier));
                passes[k] += n;
                let first = first.get_or_insert_with(|| seen.clone());
                for (id, subs) in &may {
                    for &s in subs {
                        reads += 1;
                        let want = &truth[id][s];
                        if seen[id][s] == *want {
                            continue;
                        }
                        wrong[k] += 1;
                        assert_eq!(seen[id][s], first[id][s], "{want:?} is right; round {round}, at {id}, target {s}, past passes {past_pass}, past barriers {past_barrier}: {ops:?}");
                    }
                }
            }
        }
        println!("with two resources in one memory: {reads} reads; wrong {wrong:?}; passes recorded: {passes:?}");
        assert_eq!((wrong[1], wrong[3]), (0, 0), "with the switch");
        assert!(passes[1] < passes[0] && passes[3] < passes[2], "{passes:?}");
    }

    /// `VICTORY_METAL_CLEAR_PAST_PASS` on the GPU: a target cleared before a
    /// pass to another, and drawn to after it, holds its clear, and the other
    /// its own; the same with a barrier and a flush between.
    #[test]
    fn a_clear_kept_past_a_pass_lands_on_the_gpu() {
        let name = "a_clear_kept_past_a_pass_lands_on_the_gpu";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        let [a, b] = [(); 2].map(|_| crate::resource::test_target(64, 64, 28));
        let [red, blue, green] = [[1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [0.0, 1.0, 0.0, 1.0]];
        let pass = |r: &mut Recording, res| {
            r.colors = vec![Some(RtvRecord::whole(res))];
            assert!(r.pass());
        };
        for end in 0..3 {
            let mut r = Recording { past_barrier_test: Some(true), past_pass: Some(true), ..Recording::default() };
            for res in [a, b] {
                r.clear_target(&RtvRecord::whole(res), green, &[]);
            }
            r.flush_pending_clears(ClearWhy::Close);
            r.current.stream.barrier();
            r.clear_target(&RtvRecord::whole(a), red, &[]);
            r.clear_target(&RtvRecord::whole(b), blue, &[]);
            pass(&mut r, b);
            assert_eq!(r.pending_clears.len(), 1, "{name}: a's clear waits past the pass to b");
            match end {
                0 => pass(&mut r, a),
                1 => {
                    r.barrier_recorded(true, true, &[], Vec::new());
                    pass(&mut r, a);
                }
                _ => r.flush_pending_clears(ClearWhy::Dispatch),
            }
            r.end_pass();
            let out = [(); 2].map(|_| m.new_buffer(65536).expect("readback"));
            r.current.stream.barrier();
            for (res, out) in [a, b].iter().zip(&out) {
                let t = crate::metal::texture::texture(*res).expect("target");
                r.current.stream.download(t.handle, 0, 0, [0, 0, 0], [64, 64, 1], out.handle, 0, 256, 256 * 64);
            }
            let serial = m.submit(&mut r.current.stream).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
            assert_eq!(m.errors(), 0, "{name}: GPU errors");
            for (out, want) in out.iter().zip([[255, 0, 0, 255], [0, 0, 255, 255]]) {
                // SAFETY: the GPU finished; 64 rows of 256 bytes.
                let px = unsafe { std::slice::from_raw_parts(out.cpu as *const u8, 256 * 64) };
                assert!(px.chunks_exact(4).all(|p| p == want), "{name}: end {end}, {:?} for {want:?}", &px[..4]);
                m.release(out.handle);
            }
        }
    }

    /// With VICTORY_METAL_CLEAR_PAST_PASS=1, VICTORY_METAL_AB=clearpass and
    /// VICTORY_METAL_GPU_TIMES=1: seven seconds of command buffers of one half,
    /// the other, both and neither, for the bridge's "ab clearpass" (or "ab
    /// rects") line.
    #[test]
    #[ignore = "seven seconds, for the bridge's line; needs the switches"]
    fn the_bridge_tells_the_halves_of_passes_apart() {
        let m = crate::metal::metal().expect("the bridge");
        assert!(clear_halves() || rect_halves(), "the switches");
        let [a, b] = [(); 2].map(|_| crate::resource::test_target(512, 512, 28));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(7);
        let mut counts = [0u64; 4];
        while std::time::Instant::now() < until {
            for kind in [0usize, 1, 1, 1, 2, 3] {
                let mut r = Recording { past_pass: Some(true), ..Recording::default() };
                for (i, res) in [a, b].into_iter().enumerate().filter(|_| kind < 3) {
                    r.current.stream.set_half_b(kind == 1 || (kind == 2 && i == 1));
                    r.colors = vec![Some(RtvRecord::whole(res))];
                    assert!(r.pass());
                }
                r.end_pass();
                if kind == 3 {
                    r.current.stream.barrier();
                }
                let serial = m.submit(&mut r.current.stream).expect("submit");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
                counts[kind] += 1;
            }
        }
        println!("command buffers: A {}, B {}, both {}, with no pass {}; two passes each", counts[0], counts[1], counts[2], counts[3]);
    }

    /// `VICTORY_METAL_INIT_PROBE_RAYS`: the zeroing of the probe directions
    /// takes whole probes only, and on the GPU zeroes its range and nothing
    /// beside it (under Wine with the bridge; else SKIPPED).
    #[test]
    fn probe_directions_are_zeroed_in_their_range_alone() {
        let name = "probe_directions_are_zeroed_in_their_range_alone";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        let buffer = test_buffer(1 << 16);
        let (at, len) = buffer_bytes(buffer).expect("buffer memory");
        crate::metal::memory::wrap(at as usize, len as usize);
        // SAFETY: the test buffer is idle until the submission.
        unsafe { std::ptr::write_bytes(at, 0x5a, len as usize) };
        let mut r = Recording::default();
        let start = at as u64 + 512;
        r.clear_probe_directions(start, 508);
        assert!(r.current.gpu_writes.is_empty(), "{name}: not whole probes, nothing");
        r.clear_probe_directions(start, 1024);
        assert_eq!(r.current.gpu_writes, [(start as usize, 1024)]);
        let serial = m.submit(&mut r.current.stream).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "{name}: the GPU did not finish");
        assert_eq!(m.errors(), 0, "{name}: GPU errors");
        // SAFETY: the GPU finished and the wrap is live.
        let bytes = unsafe { std::slice::from_raw_parts(at, len as usize) };
        assert!(bytes[..512].iter().all(|&v| v == 0x5a), "{name}: before the range");
        assert!(bytes[512..1536].iter().all(|&v| v == 0), "{name}: the range");
        assert!(bytes[1536..].iter().all(|&v| v == 0x5a), "{name}: after the range");
        crate::metal::memory::unwrap(at as usize, 0);
    }

    #[cfg(victory_dxc_metal)]
    const ATOMIC_MARK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-atomic-mark.dxil"));
    #[cfg(victory_dxc_metal)]
    const ATOMIC_READ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-atomic-read.dxil"));

    /// `VICTORY_METAL_R8_ATOMICS=1`: a program's atomic operations on an
    /// R8Uint texture keep every bit, seen through a read-only view of the
    /// title's format, and change none of the textures beside it; the
    /// texture's clears are those of 8 bits, as a target and through an
    /// unordered view; a copy between two such textures is made, one with a
    /// texture or a buffer of 8 bits is left out and counted; a view in
    /// another format there is none. Without the switch the textures stay R8.
    /// Stage each OR through the existing R32 readback texture in that case:
    /// native dword atomics on R8 write outside the allocation on Apple7.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn atomic_operations_on_r8_textures_keep_their_bits_in_wide_ones() {
        use crate::metal::format::mtl;
        use crate::metal::wide_r8::{FORCED, Left, counted};
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, with_root_signature};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let name = "atomic_operations_on_r8_textures_keep_their_bits_in_wide_ones";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let mut made = Vec::new();
        for program in [ATOMIC_MARK, ATOMIC_READ] {
            match m.compute_pipeline(&with_root_signature(program, &layout.serialize()).expect("container")) {
                Ok(p) => made.push(p),
                Err(e) if e.contains("VICTORY_MSC_LIB") => {
                    println!("SKIPPED {name}: {e}");
                    return;
                }
                Err(e) => panic!("pipeline: {e}"),
            }
        }
        const W: u32 = 320;
        const H: u32 = 180;
        const TEXELS: usize = (W * H) as usize;
        const R8_UINT: u32 = 62;
        const R8_UNORM: u32 = 61;
        const R32_UINT: u32 = 42;
        // SAFETY: a fresh allocation of ours, of a heap's first entries.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let heap = m.wrap(at as *const u8, 1 << 16).expect("wrap the heap");
        let out = m.new_buffer((8 * TEXELS * 4).next_multiple_of(1 << 16)).expect("buffer");
        // Match Texture2D and RWTexture2D in atomic-test.hlsl. An array
        // of one has a different type even when it refers to the same texels.
        let written = |format| [format, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        let read = |format| [format, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
        let entry = |resource, desc: [u32; 10], unordered| crate::descriptor::metal::texture_entry_for_test(resource, &desc, unordered);
        let mut control = None;
        for on in [false, true] {
            struct Restore(Option<bool>);
            impl Drop for Restore {
                fn drop(&mut self) {
                    FORCED.set(self.0);
                }
            }
            let _restore = Restore(FORCED.replace(Some(on)));
            // Made one after another: 1, 3 and 5 are marked, those around them keep what they were cleared to.
            let masks = [(); 7].map(|_| crate::resource::test_target_written(W.into(), H, R8_UINT));
            let kept = masks.map(|t| crate::metal::texture::texture(t).expect("a texture"));
            let read_out = crate::resource::test_texture_written(W.into(), H, R32_UINT);
            let texels = crate::metal::texture::texture(read_out).expect("a texture");
            assert_eq!(kept.each_ref().map(|t| t.format), [if on { mtl::R32_UINT } else { mtl::R8_UINT }; 7], "{name}: {on}");
            assert!(kept.iter().all(|t| t.wide_r8() == on) && !texels.wide_r8(), "{name}: {on}");
            let set = |slot: usize, e: Option<[u64; 3]>| {
                // SAFETY: a slot of the heap above; the GPU is idle.
                unsafe { (at as *mut [u64; 3]).add(slot).write(e.expect("a view")) }
            };
            for (i, &mask) in masks.iter().enumerate() {
                set(1 + i, entry(mask, written(R8_UINT), true));
                set(11 + i, entry(mask, read(R8_UINT), false));
            }
            set(20, entry(read_out, written(R32_UINT), true));
            if !on {
                set(21, entry(read_out, read(R32_UINT), false));
            }
            let mut r = Recording::default();
            for (i, &mask) in masks.iter().enumerate() {
                r.clear_target(&RtvRecord::whole(mask), if i % 2 == 1 { [0.0, 0.0, 0.0, 1.0] } else { [85.0; 4] }, &[]);
            }
            r.flush_pending_clears(ClearWhy::Close);
            r.end_pass();
            let s = &mut r.current.stream;
            s.barrier();
            let groups = [W.div_ceil(8), H.div_ceil(8), 1];
            let run = |s: &mut Stream, which: usize, mut ud: [u32; 4]| {
                ud[3] = W | (H << 16);
                let arguments: Vec<u8> = ud.iter().flat_map(|v| v.to_le_bytes()).collect();
                s.dispatch(made[which].handle, made[which].threads, (heap.handle, 0), &arguments, groups);
                s.barrier();
            };
            for i in [1, 3, 5] {
                if on {
                    run(s, 0, [1 + i, 0, 0, 0]);
                } else {
                    // Keep the same R8 SRV/UAV pairs and guard textures.
                    // Only the atomic operation requires a dword backing.
                    run(s, 1, [0, 11 + i, 20, 0]);
                    run(s, 0, [20, 0, 0, 0]);
                    run(s, 1, [0, 21, 1 + i, 0]);
                }
            }
            let (row, image) = (u64::from(W) * 4, TEXELS as u64 * 4);
            for i in 0..7 {
                run(s, 1, [0, 11 + i, 20, 0]);
                s.download(texels.handle, 0, 0, [0; 3], [W, H, 1], out.handle, u64::from(i) * image, row, image);
                s.barrier();
            }
            r.close();
            let submit = |r: &Recording| {
                for segment in &r.done {
                    let serial = m.submit_words(segment.stream.words()).expect("the stream decodes");
                    assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "{name}: the GPU did not finish");
                }
                assert_eq!(m.errors(), 0, "{name}: a command buffer ended in an error");
            };
            submit(&r);
            // SAFETY: read each completed image only while the GPU is
            // idle, with no shared reference held across the next submit.
            let of = |i: usize| unsafe {
                std::slice::from_raw_parts((out.cpu + 4 * i * TEXELS) as *const u32, TEXELS)
            };
            let lost = [1, 3, 5].map(|i| of(i).iter().enumerate().filter(|&(k, &v)| v != 1 << (k as u32 % W % 8)).count());
            let beside = [0, 2, 4, 6].map(|i| of(i).iter().filter(|&&v| v != 85).count());
            println!("{name}: switch {on}: of {TEXELS} texels wrong in the marked textures {lost:?}, changed in those beside them {beside:?}");
            if !on {
                control = Some((lost, beside));
                continue;
            }
            assert_eq!((lost, beside), ([0; 3], [0; 4]), "{name}");

            // Clears past 8 bits, as a target and by an unordered view; a copy between two kept wide.
            let mut r = Recording::default();
            r.clear_target(&RtvRecord::whole(masks[0]), [300.0; 4], &[]);
            r.flush_pending_clears(ClearWhy::Close);
            r.end_pass();
            let view = kept[1].view((mtl::R8_UINT, crate::metal::texture::kind::TWO, 0, 1, 0, 1, 0)).expect("a view");
            r.current.stream.clear_uav(2, view.handle, 0, u64::from(W) | u64::from(H) << 32, 1, crate::metal::wide_r8::clear_words([0x1_0007, 0, 0, 0]));
            r.current.stream.barrier();
            assert!(r.copy_region(&CopyLocation::whole(masks[2]), [0; 3], &CopyLocation::whole(masks[3]), None), "{name}: both are kept wide");
            let s = &mut r.current.stream;
            for i in 0..3 {
                run(s, 1, [0, 11 + i, 20, 0]);
                s.download(texels.handle, 0, 0, [0; 3], [W, H, 1], out.handle, u64::from(i) * image, row, image);
                s.barrier();
            }
            r.close();
            submit(&r);
            assert!(of(0).iter().all(|&v| v == 255) && of(1).iter().all(|&v| v == 7), "{name}: clears of 8 bits: {} {}", of(0)[0], of(1)[0]);
            assert!(of(2).iter().enumerate().all(|(k, &v)| v == 1 << (k as u32 % W % 8)), "{name}: the copy");

            // What is not translated: left out and counted, nothing recorded.
            let left = [Left::CopyTexture, Left::CopyFromBuffer, Left::CopyToBuffer, Left::View];
            let before = left.map(counted);
            let mut r = Recording::default();
            let narrow = test_texture(W.into(), H, R8_UINT, 1);
            let rows = CopyLocation::placed(test_buffer(1 << 16), PlacedFootprint { offset: 0, format: R8_UINT, width: W, height: H, depth: 1, row_pitch: 512 });
            assert!(!r.copy_region(&CopyLocation::whole(narrow), [0; 3], &CopyLocation::whole(masks[0]), None));
            assert!(!r.copy_region(&CopyLocation::whole(masks[0]), [0; 3], &CopyLocation::whole(narrow), None));
            assert!(!r.copy_region(&CopyLocation::whole(masks[0]), [0; 3], &rows, None));
            assert!(!r.copy_region(&rows, [0; 3], &CopyLocation::whole(masks[0]), None));
            assert!(r.current.stream.is_empty(), "{name}: something was recorded");
            assert!(entry(masks[0], read(R8_UNORM), false).is_none(), "{name}: a view Metal would stop at");
            let after = left.map(counted);
            assert!(std::array::from_fn::<_, 4, _>(|i| after[i] - before[i]).iter().zip([2, 1, 1, 1]).all(|(&n, least)| n >= least), "{name}: {before:?} {after:?}");
        }
        assert_eq!(control, Some(([0; 3], [0; 4])), "{name}: staged R8 control");
        for p in made {
            m.release(p.handle);
        }
        for h in [heap.handle, out.handle] {
            m.release(h);
        }
    }

    /// The compute shader and its views both specify a 2D array. Mark
    /// one layer of a dword array, transfer through a byte array, and
    /// read every layer of all three textures independently of the shader.
    #[cfg(victory_dxc_metal)]
    #[test]
    fn atomic_operations_on_arrays_respect_the_view_base() {
        use crate::descriptor::metal::texture_entry_for_test;
        use crate::metal::texture::{kind, texture};
        use victory_shader::emit::root::{Param, ParamKind, RootLayout, with_root_signature};
        let Some(m) = crate::metal::metal().filter(|_| std::env::var_os("VICTORY_MSC_LIB").is_some()) else {
            println!("SKIPPED atomic_operations_on_arrays_respect_the_view_base: no bridge or converter");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let programs: [&[u8]; 2] = [
            include_bytes!(concat!(env!("OUT_DIR"), "/metal-atomic-mark-array.dxil")),
            include_bytes!(concat!(env!("OUT_DIR"), "/metal-atomic-read-array.dxil")),
        ];
        let made = programs.map(|p| m.compute_pipeline(&with_root_signature(p, &layout.serialize()).unwrap()).expect("array pipeline"));
        // Both dimensions have an incomplete last group. Each row fits
        // into a 256-byte pitch even at four bytes per pixel.
        const W: u32 = 37;
        const H: u32 = 19;
        const IMAGE: usize = 256 * H as usize;
        let formats = [42u32, 62, 42];
        let initial = [0u32, 0x5a, 0xa5];
        let resources = formats.map(|f| crate::resource::test_texture_shaped(W.into(), H, f, 1, 4, 4, 1));
        let textures = resources.map(|res| texture(res).expect("four-layer texture"));
        assert!(textures.iter().all(|t| t.kind == kind::TWO_ARRAY && t.depth_or_layers == 4 && !t.wide_r8()));
        assert_eq!(textures.each_ref().map(|t| t.format), formats.map(format::pixel));
        let heap = m.new_buffer(1 << 16).expect("heap");
        let out = m.new_buffer(12 * IMAGE).expect("readback");
        for (base, count, layer) in [([0, 0, 0], 4, 3), ([1, 0, 2], 2, 1), ([3, 2, 1], 1, 0)] {
            let set = |slot: usize, target: usize, write: bool| {
                let (fmt, first) = (formats[target], base[target]);
                let desc = if write {
                    [fmt, 5, 0, first, count, 0, 0, 0, 0, 0]
                } else {
                    [fmt, 5, 0x1688, 0, 0, 1, first, count, 0, 0]
                };
                let entry = texture_entry_for_test(resources[target], &desc, write).expect("array view");
                // SAFETY: five entries of a 64 KiB heap. The previous submission has completed.
                unsafe { (heap.cpu as *mut [u64; 3]).add(slot).write(entry) };
            };
            set(1, 0, true);
            set(2, 0, false);
            set(3, 1, true);
            set(4, 1, false);
            set(5, 2, true);
            let mut s = Stream::default();
            for (t, value) in textures.iter().zip(initial) {
                s.clear_uav(5, t.handle, 0, u64::from(W) | (u64::from(H) << 32), 4, [value; 4]);
            }
            s.barrier();
            let dispatch = |s: &mut Stream, p: usize, args: [u32; 4]| {
                let arguments: Vec<u8> = args.iter().flat_map(|v| v.to_le_bytes()).collect();
                s.dispatch(made[p].handle, made[p].threads, (heap.handle, 0), &arguments, [W.div_ceil(8), H.div_ceil(8), 1]);
                s.barrier();
            };
            let extent = W | H << 16;
            dispatch(&mut s, 0, [1, layer, 0, extent]);
            dispatch(&mut s, 1, [layer, 2, 3, extent]);
            dispatch(&mut s, 1, [layer, 4, 5, extent]);
            for (index, t) in textures.iter().enumerate() {
                for z in 0..4 {
                    let offset = (index * 4 + z as usize) * IMAGE;
                    s.download(t.handle, 0, z, [0; 3], [W, H, 1], out.handle, offset as u64, 256, IMAGE as u64);
                }
            }
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
            assert_eq!(m.errors(), 0);
            for index in 0..3 {
                for z in 0..4 {
                    let start = out.cpu + (index * 4 + z as usize) * IMAGE;
                    for y in 0..H as usize {
                        let row = start + 256 * y;
                        for x in 0..W as usize {
                            // SAFETY: completed copy of four layers per texture, with 256-byte rows.
                            let got = unsafe {
                                if index == 1 { u32::from(*(row as *const u8).add(x)) } else { *(row as *const u32).add(x) }
                            };
                            let want = if z == base[index] + layer { 1 << (x & 7) } else { initial[index] };
                            assert_eq!(got, want, "array {index}, base {base:?}, count {count}, layer {layer}, ({x}, {y}, {z})");
                        }
                    }
                }
            }
        }
        for h in [heap.handle, out.handle, made[0].handle, made[1].handle] {
            m.release(h);
        }
    }

    #[test]
    fn depth_twin_sync_and_clear_uav_work_on_metal() {
        let name = "depth_twin_sync_and_clear_uav_work_on_metal";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        let test_depth = |dxgi: u32, check_stencil: bool| {
            let res = test_texture(16, 16, dxgi, 1);
            let mt = crate::metal::texture::texture(res).expect("depth metal texture");
            assert_eq!(mt.usage & 2, 0, "depth textures must not request ShaderWrite");
            let twin = mt.depth_twin().expect("depth twin");
            let p0 = &twin.planes[0];
            let (bpp, pattern_u32): (u64, u32) = if twin.is_u16 { (2, 0x7fff) } else { (4, 0.25f32.to_bits()) };
            let bpr = (16 * bpp).next_multiple_of(256);
            let out_d = m.new_buffer((bpr * 16).next_multiple_of(65536) as usize).expect("readback d");
            let out_s = m.new_buffer(65536).expect("readback s");
            let mut s = Stream::default();
            // Fill twin plane 0 (and stencil plane 1) via K_CLEAR_UAV, sync -> depth,
            // zero twin, sync depth -> twin, and download to verify exact round-trip.
            let v0 = p0.view((p0.format, crate::metal::texture::kind::TWO, 0, 1, 0, 1, 0)).expect("v0");
            s.clear_uav(2, v0.handle, 0, 16 | (16 << 32), 1, [pattern_u32, 0, 0, 0]);
            if check_stencil {
                let p1 = &twin.planes[1];
                let v1 = p1.view((p1.format, crate::metal::texture::kind::TWO, 0, 1, 0, 1, 0)).expect("v1");
                s.clear_uav(2, v1.handle, 0, 16 | (16 << 32), 1, [0x5a, 0, 0, 0]);
            }
            s.barrier();
            assert!(mt.record_twin_sync(true, &mut s));
            s.barrier();
            s.clear_uav(2, v0.handle, 0, 16 | (16 << 32), 1, [0, 0, 0, 0]);
            if check_stencil {
                let p1 = &twin.planes[1];
                let v1 = p1.view((p1.format, crate::metal::texture::kind::TWO, 0, 1, 0, 1, 0)).expect("v1");
                s.clear_uav(2, v1.handle, 0, 16 | (16 << 32), 1, [0, 0, 0, 0]);
            }
            s.barrier();
            assert!(mt.record_twin_sync(false, &mut s));
            s.barrier();
            s.download(p0.handle, 0, 0, [0, 0, 0], [16, 16, 1], out_d.handle, 0, bpr, bpr * 16);
            if check_stencil {
                let p1 = &twin.planes[1];
                s.download(p1.handle, 0, 0, [0, 0, 0], [16, 16, 1], out_s.handle, 0, 256, 256 * 16);
            }
            let serial = m.submit(&mut s).expect("submit");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
            assert_eq!(m.errors(), 0, "depth twin sync GPU error for dxgi={dxgi}");
            // SAFETY: GPU finished; read first texel of row 0 and row 15.
            unsafe {
                for row in [0usize, 15] {
                    let row_ptr = (out_d.cpu + row * bpr as usize) as *const u8;
                    if twin.is_u16 {
                        let got = u16::from_le_bytes([*row_ptr, *row_ptr.add(1)]);
                        assert_eq!(got, pattern_u32 as u16, "dxgi={dxgi} row {row}");
                    } else {
                        let got = u32::from_le_bytes([*row_ptr, *row_ptr.add(1), *row_ptr.add(2), *row_ptr.add(3)]);
                        assert_eq!(got, pattern_u32, "dxgi={dxgi} row {row}");
                    }
                    if check_stencil {
                        let sp = (out_s.cpu + row * 256) as *const u8;
                        assert_eq!(*sp, 0x5a, "stencil dxgi={dxgi} row {row}");
                    }
                }
            }
            m.release(out_d.handle);
            m.release(out_s.handle);
        };
        test_depth(55, false); // DXGI_FORMAT_D16_UNORM -> Depth16Unorm
        test_depth(20, true);  // DXGI_FORMAT_D32_FLOAT_S8X24_UINT -> Depth32Float_Stencil8

        // Buffer pattern clear via K_CLEAR_UAV (mode 0, 2-channel pattern).
        let buf = m.new_buffer(65536).expect("clear buf");
        let mut s = Stream::default();
        s.clear_uav(0, buf.handle, 0, 16 | (2 << 32), 0, [0x11223344, 0x55667788, 0, 0]);
        let serial = m.submit(&mut s).expect("submit buf clear");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        assert_eq!(m.errors(), 0);
        // SAFETY: GPU finished; 16 dwords written.
        let words = unsafe { std::slice::from_raw_parts(buf.cpu as *const u32, 16) };
        for i in 0..16 {
            assert_eq!(words[i], if i % 2 == 0 { 0x11223344 } else { 0x55667788 }, "word {i}");
        }
        m.release(buf.handle);
    }

    /// Adapted from ZverDVD 0.6.5 (098a8d38), following WinMac #533 by
    /// bgrishin. The render target alone must trigger the copy, without a UAV.
    #[test]
    fn a_photo_drawn_into_a_linear_target_lands_in_title_memory() {
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED a_photo_drawn_into_a_linear_target_lands_in_title_memory: no Metal bridge");
            return;
        };
        let _kinds = crate::texback::force();
        let (photo, other) = (crate::resource::test_target(960, 536, 28), crate::resource::test_target(536, 536, 28));
        let (layout, at, size) = crate::resource::title_texture(photo).expect("linear photo target");
        assert_eq!((layout.desc.swizzle, size), (victory_formats::texture::Swizzle::LINEAR, 960 * 536 * 4));
        // SAFETY: the target stays alive and neither the GPU nor a landing writes while the bytes are read.
        let memory = || unsafe { std::slice::from_raw_parts(at as *const u8, size) };
        assert!(memory().iter().all(|&b| b == 0));
        let (_, other_at, other_size) = crate::resource::title_texture(other).expect("control target");
        for (paint, expected) in [
            ([1.0, 0.0, 0.2, 1.0], [255_u8, 0, 51, 255]),
            ([0.2, 0.0, 1.0, 1.0], [51, 0, 255, 255]),
        ] {
            let mut r = Recording::default();
            for (target, color) in [(photo, paint), (other, [0.0, 1.0, 0.0, 1.0])] {
                r.clear_target(&RtvRecord::whole(target), color, &[]);
                r.colors = vec![Some(RtvRecord::whole(target))];
                assert!(r.pass());
            }
            r.close();
            let backs: Vec<_> = r.done.iter().flat_map(|segment| segment.texbacks.iter().cloned()).collect();
            assert_eq!(backs.len(), 1, "only the camera target should be copied back");
            for segment in &r.done {
                let serial = m.submit_words(segment.stream.words()).expect("the stream decodes");
                assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            }
            assert_eq!(m.errors(), 0);
            crate::texback::land_all_metal(&backs);
            let wrong = memory().chunks_exact(4).position(|texel| texel != expected);
            assert_eq!(wrong, None, "first incorrect camera texel");
            drop(backs);
            drop(r);
            // SAFETY: the control resource is still live and all writes have completed.
            let untouched = unsafe { std::slice::from_raw_parts(other_at as *const u8, other_size) };
            assert!(untouched.iter().all(|&b| b == 0));
        }
        crate::object::release_ref(photo);
        crate::object::release_ref(other);
    }
}
