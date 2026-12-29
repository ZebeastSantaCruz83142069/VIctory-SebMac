//! mac: the native Metal backend, `VICTORY_GPU=metal`.
//!
//! VIctory calls Metal directly through a Wine unix library ([`bridge`]),
//! bypassing D3D12/D3DMetal (`crate::host::host()` is `None`). Translated
//! DXIL shaders carry serialized RTS0 root signatures converted by Apple's
//! Metal shader converter (`libmetalirconverter`), title memory is wrapped
//! zero-copy via `MTLResidencySet` / shared `MTLHeap`s, and command lists
//! stream directly into Metal command buffers and `CAMetalLayer`.

pub(crate) mod bridge;
pub(crate) mod buffer_sources;
pub(crate) mod cpu_pictures;
pub(crate) mod discards;
pub(crate) mod format;
pub(crate) mod frame_hist;
pub(crate) mod frame_thread;
pub(crate) mod memory;
pub(crate) mod mip_keep;
pub(crate) mod mipcard;
pub(crate) mod pages;
pub(crate) mod queue;
pub(crate) mod barrier_stats;
pub(crate) mod clear_stats;
pub(crate) mod evict_limits;
pub(crate) mod evict_watch;
pub(crate) mod queue_stats;
pub(crate) mod rt_usage;
pub(crate) mod send_report;
pub(crate) mod small_looks;
pub(crate) mod stream;
pub(crate) mod wire_overlay;
pub(crate) mod streaming;
pub(crate) mod texture;
pub(crate) mod upload_repeats;
pub(crate) mod upload_stats;
mod unpaid;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
pub(crate) mod pull_merge_tests;
#[cfg(test)]
mod touched_tests;
#[cfg(test)]
mod grid_tests;
pub(crate) mod waits;
// mac (`VICTORY_METAL_R8_ATOMICS=1`): R8Uint textures programs write, kept as R32Uint.
pub(crate) mod wide_r8;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(all(test, victory_dxc_metal))]
use bridge::RegionArgs;
use bridge::{
    Bridge, Call, InitArgs, LayerArgs, NewBufferArgs, PipelineArgs, PresentArgs, ReleaseArgs, SubmitArgs, WaitArgs,
    WrapArgs,
};
pub(crate) use bridge::{DepthArgs, SamplerArgs, TextureArgs, VertexInput, ViewArgs, blend_word};
pub(crate) use stream::{Handle, Stream};

/// Whether `VICTORY_GPU=metal` asks for this backend (read once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("metal"));
        if on {
            tracing::info!("VICTORY_GPU=metal: native Metal backend enabled (D3D12 host disabled)");
            let _ = crate::mac_switches::rt_lazy_usage();
        }
        on
    })
}

/// The Metal device behind the bridge.
pub(crate) struct Metal {
    bridge: Bridge,
    presenting: Mutex<Presenting>,
}

/// The Metal backend, made on first use; `None` when the bridge or the
/// device is missing (said once, with why).
/// The calling thread's processor time so far in nanoseconds; `None` without
/// the Metal bridge, which asks macOS for it (Wine's own answer is the
/// process's).
pub fn thread_cpu_ns() -> Option<u64> {
    metal().map(|m| m.bridge.thread_cpu_ns()).filter(|&ns| ns != 0)
}

/// mac (`VICTORY_EXIT_BY_HOST=1`, `crate::exit_by_host`): the process ends
/// in the bridge's library; comes back only without the bridge.
pub(crate) fn process_exit(code: u32) {
    if let Some(m) = metal() {
        m.bridge.process_exit(code);
    }
}

/// The calling thread's priority as macOS has it, base and current (Wine's
/// server makes the base one of the Windows priority; the current one is
/// what the scheduler runs it at); `None` without the Metal bridge.
pub fn thread_mac_priority() -> Option<[u32; 2]> {
    let [_, base, current] = metal()?.bridge.thread_cpu();
    (base != 0 && current != 0).then(|| [base as u32 - 1, current as u32 - 1])
}

/// `crate::memory_writable` with Metal on.
pub(crate) fn memory_writable(at: usize, len: usize) -> Option<bool> {
    let mut args = bridge::MemoryWritable { at: at as u64, len: len as u64, answer: 2, tag: 0 };
    // SAFETY: `MemoryWritable` is `struct memory_writable_args`; the entry
    // only looks at the process's map.
    let status = unsafe { metal()?.bridge.call(bridge::Call::MemoryWritable, &mut args) };
    match (status, args.answer) {
        (0, 1) => Some(true),
        (0, 0) => Some(false),
        _ => None,
    }
}

/// mac (`VICTORY_THREAD_PRIORITY=record_fixed`): a thread's Mach port, with a
/// right of ours to it: while this lives its name is not given to another
/// thread, and after the thread's end macOS refuses what is asked of it.
#[derive(Debug)]
pub struct ThreadPort(u64);

impl ThreadPort {
    /// The calling thread's; `None` without the Metal bridge.
    pub fn of_this_thread() -> Option<ThreadPort> {
        let port = metal()?.bridge.thread_level(0, 0).port;
        (port != 0).then_some(ThreadPort(port))
    }

    fn ask(&self, how: u64) -> Option<[u32; 2]> {
        let a = metal()?.bridge.thread_level(self.0, how);
        (a.error == 0 && a.base != 0 && a.current != 0).then(|| [a.base as u32 - 1, a.current as u32 - 1])
    }

    /// Sets the thread to 10 over normal, not timeshared (`fixed`), or to 9
    /// over normal, timeshared, as Wine's server sets
    /// `THREAD_PRIORITY_HIGHEST`; its priority then as macOS has it, base
    /// and current. `None`: refused.
    pub fn set(&self, fixed: bool) -> Option<[u32; 2]> {
        self.ask(if fixed { 1 } else { 2 })
    }

    /// The thread's priority as macOS has it, base and current.
    pub fn look(&self) -> Option<[u32; 2]> {
        self.ask(3)
    }
}

impl Drop for ThreadPort {
    fn drop(&mut self) {
        if let Some(m) = metal() {
            m.bridge.thread_level(self.0, 4);
        }
    }
}

/// mac: the calling thread stands where a frame's threads do, until dropped
/// ([`raised`]).
pub(crate) struct Raised([u64; 3]);

/// Raises the calling thread to where Wine puts one at
/// `THREAD_PRIORITY_HIGHEST` (9 over normal), as the title's recording
/// threads, the submitting one and a heap sync's workers are in play. Its
/// Windows priority stays and reads as it was. `None` if it stands as high.
pub(crate) fn raised() -> Option<Raised> {
    let words = metal()?.bridge.thread_rank([1009, 0, 0]);
    (words[1] != 0).then_some(Raised(words))
}

impl Drop for Raised {
    fn drop(&mut self) {
        if let Some(metal) = metal() {
            metal.bridge.thread_rank([0, self.0[1], self.0[2]]);
        }
    }
}

pub(crate) fn metal() -> Option<&'static Metal> {
    static METAL: OnceLock<Option<Metal>> = OnceLock::new();
    METAL
        .get_or_init(|| match make() {
            Ok(metal) => Some(metal),
            Err(e) => {
                tracing::error!("VICTORY_GPU=metal: no Metal backend: {e}");
                None
            }
        })
        .as_ref()
}

/// Words the library writes: the last serial the GPU finished, and how many
/// command buffers ended in an error.
static COMPLETED: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
/// The GPU's time running command buffers, summed (ns; the library adds).
static GPU_NS: AtomicU64 = AtomicU64::new(0);

fn make() -> Result<Metal, String> {
    let bridge = Bridge::load()?;
    let mut init = InitArgs {
        abi: bridge::ABI,
        ok: 0,
        completion: COMPLETED.as_ptr() as u64,
        errors: ERRORS.as_ptr() as u64,
        gpu_ns: GPU_NS.as_ptr() as u64,
        mod_menu: if std::env::var("VICTORY_MOD_MENU").as_deref() == Ok("1") {
            crate::MOD_MENU.as_ptr() as u64
        } else {
            0
        },
        max_buffer: 0,
        working_set: 0,
        unified: 0,
        max_samplers: 0,
        name: [0; 64],
        err: [0; 128],
    };
    // SAFETY: the entry's struct.
    unsafe { bridge.call(Call::Init, &mut init) };
    if init.ok == 0 {
        return Err(bridge::text(&init.err));
    }
    // The cost of one call into the library, for the rule of one call per
    // submission, present or batch and never one per draw.
    let calls = 10_000u32;
    let start = Instant::now();
    for _ in 0..calls {
        bridge.nop();
    }
    let call_ns = start.elapsed().as_nanos() as u64 / u64::from(calls);
    tracing::info!(
        device = bridge::text(&init.name),
        max_buffer_gib = init.max_buffer as f64 / f64::from(1u32 << 30),
        working_set_gib = init.working_set as f64 / f64::from(1u32 << 30),
        unified = init.unified != 0,
        argument_buffer_samplers = init.max_samplers,
        call_ns,
        "Metal device ready through the bridge"
    );
    crate::pipeline::note_skips();
    crate::pipeline::no_depth_write::note();
    crate::ambient::announce();
    crate::ray_skip::announce();
    crate::alpha_light::announce();
    crate::exposure_rate::announce();
    crate::texback::announce();
    streaming::init();
    Ok(Metal { bridge, presenting: Mutex::new(Presenting::default()) })
}

/// A compute pipeline: its handle and thread-group size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ComputePipeline {
    pub(crate) handle: Handle,
    pub(crate) threads: [u64; 3],
}

/// A render pipeline: its handle and, for a mesh pipeline, its programs'
/// thread-group size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RenderPipeline {
    pub(crate) handle: Handle,
    pub(crate) threads: [u64; 3],
}

/// The programs before a render pipeline's fragment program.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Program<'a> {
    Vertex(&'a [u8]),
    Mesh(&'a [u8]),
    /// A vertex program feeding a geometry program (triangles in), through
    /// the shader converter's emulation; the pipeline's `threads` are its
    /// [`stream::GeometrySizes`].
    Geometry { vertex: &'a [u8], geometry: &'a [u8] },
}

/// What a render pipeline is made of besides its programs.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RenderTargets {
    /// `MTLPixelFormat` per target (0: none), depth and stencil formats.
    pub(crate) colors: [u64; 8],
    pub(crate) depth: u64,
    pub(crate) stencil: u64,
    pub(crate) samples: u64,
    pub(crate) alpha_to_coverage: bool,
    /// [`blend_word`] per target.
    pub(crate) blend: [u64; 8],
    /// A vertex pipeline's `MTLPrimitiveTopologyClass`.
    pub(crate) topology: u64,
}

/// Memory wrapped as a Metal buffer: its handle and GPU address.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Wrapped {
    pub(crate) handle: Handle,
    pub(crate) gpu: u64,
}

/// A shared, untracked Metal buffer allocated for backing physical pages.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SharedBuffer {
    pub(crate) handle: Handle,
    pub(crate) gpu: u64,
    pub(crate) cpu: usize,
}

/// A texture or sampler: its handle and the resource id heap entries hold.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Object {
    pub(crate) handle: Handle,
    pub(crate) resource_id: u64,
}

impl Metal {
    /// Wraps `len` bytes of our memory at `va` (both page-aligned) as a Metal
    /// buffer, with no copy; resident until released.
    pub(crate) fn wrap(&self, va: *const u8, len: usize) -> Option<Wrapped> {
        let mut a = WrapArgs { va: va as u64, len: len as u64, ..Default::default() };
        // SAFETY: the entry's struct; the memory is the caller's to share.
        unsafe { self.bridge.call(Call::Wrap, &mut a) };
        (a.ok != 0).then_some(Wrapped { handle: a.handle, gpu: a.gpu })
    }

    /// Allocates a shared, untracked Metal buffer of `len` zeroed bytes,
    /// resident until released (directly or via its owning heap).
    // Outside tests every caller names its source (`new_buffer_from`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new_buffer(&self, len: usize) -> Option<SharedBuffer> {
        self.new_buffer_from(len, buffer_sources::Source::Other)
    }

    /// [`Self::new_buffer`] for `source` (mac: the "buffer sources" line).
    pub(crate) fn new_buffer_from(&self, len: usize, source: buffer_sources::Source) -> Option<SharedBuffer> {
        let mut a = NewBufferArgs { len: len as u64, ..Default::default() };
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::NewBuffer, &mut a) };
        if a.ok != 0 && a.cpu != 0 {
            buffer_sources::made(a.handle, len as u64, source);
        }
        (a.ok != 0 && a.cpu != 0).then_some(SharedBuffer {
            handle: a.handle,
            gpu: a.gpu,
            cpu: a.cpu as usize,
        })
    }

    /// Releases a handle the library handed out.
    pub(crate) fn release(&self, handle: Handle) {
        buffer_sources::released(handle);
        let mut a = ReleaseArgs { handle };
        // SAFETY: the entry's struct; the handle is no longer used.
        unsafe { self.bridge.call(Call::Release, &mut a) };
    }

    /// `VICTORY_METAL_NOBOUNDS`: builds `dxil`, the container `plain` was made
    /// from, once more without the converter's bounds checks, for the bridge
    /// to run in `plain`'s place (it owns the second pipeline, which goes with
    /// the first). `listed`: how many programs the switch lists, for its line,
    /// and `title` this one's hash.
    pub(crate) fn without_bounds(&self, dxil: &[u8], plain: Handle, listed: usize, title: u64) -> Result<(), String> {
        self.pipeline_of_kind(0x100, dxil, plain, [listed as u64, title, 0]).map(|_| ())
    }

    /// `VICTORY_METAL_AB=rcp` and `=loops`: a pipeline of `dxil`, the program
    /// of `plain` translated with that switch, for the bridge to run in
    /// `plain`'s place in every other window (it owns it, as above).
    /// `unchecked`: without bounds checks, as the pipeline that runs in the
    /// other half.
    pub(crate) fn second_pipeline(&self, dxil: &[u8], plain: Handle, which: crate::mac_switches::Second, title: u64, unchecked: bool) -> Result<(), String> {
        self.pipeline_of_kind(0x400, dxil, plain, [which as u64, title, u64::from(unchecked)]).map(|_| ())
    }

    /// And a program that has none, and why, for the bridge's line.
    pub(crate) fn no_second_pipeline(&self, why: crate::mac_switches::SecondMade) {
        let _ = self.pipeline_of_kind(0x500, &[], 0, [why as u64, 0, 0]);
    }

    /// `VICTORY_METAL_SKIP_DISPATCH`: the bridge leaves out every dispatch of
    /// `pipeline` from now on (in the halves `VICTORY_METAL_AB=skip` gives it).
    pub(crate) fn skip_dispatches(&self, pipeline: Handle) {
        let _ = self.pipeline_of_kind(0x600, &[], pipeline, [0; 3]);
    }

    /// `VICTORY_METAL_TOUR`: the bridge leaves out the draws and dispatches of
    /// `pipeline` at the stops whose bits `stops` has.
    pub(crate) fn leave_out(&self, pipeline: Handle, stops: u64) {
        let _ = self.pipeline_of_kind(0x600, &[], pipeline, [stops, 0, 0]);
    }

    /// `VICTORY_METAL_CULL_CUT`: `pipeline` is the title's meshlet cull, which
    /// the bridge keeps apart from the programs that write its counts.
    pub(crate) fn meshlet_cull(&self, pipeline: Handle) {
        let _ = self.pipeline_of_kind(0x600, &[], pipeline, [0, 1, 0]);
    }

    /// Identify render pipelines for the opt-in lamp visibility diagnostic.
    pub(crate) fn lamp_coverage(&self, pipeline: Handle) {
        let _ = self.pipeline_of_kind(0x600, &[], pipeline, [0, 2, 0]);
    }

    /// Mark a deferred writer without applying the emissive table layout.
    pub(crate) fn surface_coverage(&self, pipeline: Handle) {
        let _ = self.pipeline_of_kind(0x600, &[], pipeline, [0, 3, 0]);
    }

    /// `VICTORY_METAL_SHADOW_PAIRS`: `pipeline` blurs a shadow's density along
    /// `axis` (1: y), and the bridge may do two texels at once.
    pub(crate) fn pair_shadow_blur(&self, pipeline: Handle, axis: u64) -> Result<(), String> {
        self.pipeline_of_kind(0x900, &[], pipeline, [axis, 0, 0]).map(drop)
    }

    /// `VICTORY_METAL_AB=bounds`: compute encoders that begin with `pipeline`
    /// are timed as chain `chain` (0 or 1) by the bridge's "ab bounds" line.
    pub(crate) fn time_chain(&self, pipeline: Handle, chain: u64) {
        let _ = self.pipeline_of_kind(0x200 + (chain << 8), &[], pipeline, [0; 3]);
    }

    /// A compute pipeline from a DXIL container that carries its root
    /// signature.
    pub(crate) fn compute_pipeline(&self, dxil: &[u8]) -> Result<ComputePipeline, String> {
        self.pipeline_of_kind(0, dxil, 0, [0; 3])
    }

    /// [`Metal::compute_pipeline`] without the converter's bounds checks
    /// (`VICTORY_METAL_NOBOUNDS_ALL`).
    pub(crate) fn compute_pipeline_unchecked(&self, dxil: &[u8]) -> Result<ComputePipeline, String> {
        self.pipeline_of_kind(0, dxil, 0, [1, 0, 0])
    }

    /// The bridge's compute pipeline entry: kind 0 makes one (without bounds
    /// checks where the first word of `more` is 1); 0x100, 0x200
    /// and 0x300 are about the one at `plain` ([`Metal::without_bounds`],
    /// [`Metal::time_chain`]), with `more` in the first two thread words.
    fn pipeline_of_kind(&self, kind: u64, dxil: &[u8], plain: Handle, more: [u64; 3]) -> Result<ComputePipeline, String> {
        let mut a = PipelineArgs {
            kind,
            dxil: dxil.as_ptr() as u64,
            len: dxil.len() as u64,
            ok: 0,
            handle: plain,
            threads: more,
            convert_us: 0,
            build_us: 0,
            err: [0; 256],
        };
        // SAFETY: the entry's struct; `dxil` outlives the call.
        unsafe { self.bridge.call(Call::Pipeline, &mut a) };
        if a.ok == 0 {
            return Err(bridge::text(&a.err));
        }
        tracing::debug!(convert_us = a.convert_us, build_us = a.build_us, "metal: compute pipeline");
        Ok(ComputePipeline { handle: a.handle, threads: a.threads })
    }

    pub(crate) fn small_pass_ready(&self) -> bool {
        self.bridge.small_pass_ready()
    }

    pub(crate) fn wires_ready(&self) -> bool {
        self.bridge.wires_ready()
    }

    /// mac (`VICTORY_WIRE_OVERLAY`, `wire_overlay`; from WinMac 0e60f97): a vertex (or, with `mesh`, a
    /// mesh) program (a DXIL container carrying its root signature) with the library's wire coverage
    /// fragment program (kind flag [`bridge::WIRE_OVERLAY`]): an `R16Float` target the draws add up in
    /// and an `R32Float` one that keeps the most, of [`wire_overlay::SAMPLES`] samples; no depth.
    pub(crate) fn wire_overlay_pipeline(&self, first: &[u8], mesh: bool, topology: u64) -> Result<Handle, String> {
        let one = 1; // MTLBlendFactorOne
        let mut colors = [0; 8];
        colors[..2].copy_from_slice(&[format::mtl::R16_FLOAT, format::mtl::R32_FLOAT]);
        let mut blend = [0; 8];
        let most = 4; // MTLBlendOperationMax
        blend[0] = blend_word(true, [one, one, 0], [one, one, 0], 15);
        blend[1] = blend_word(true, [one, one, most], [one, one, most], 15);
        let mut a = bridge::GraphicsArgs {
            kind: (if mesh { 2 } else { 1 }) | bridge::WIRE_OVERLAY,
            first: first.as_ptr() as u64,
            first_len: first.len() as u64,
            geometry: 0,
            geometry_len: 0,
            fragment: 0,
            fragment_len: 0,
            colors,
            depth: 0,
            stencil: 0,
            samples: u64::from(wire_overlay::SAMPLES),
            alpha_to_coverage: 0,
            topology,
            blend,
            inputs: 0,
            input: [VertexInput::default(); 16],
            ok: 0,
            handle: 0,
            threads: [0; 3],
            convert_us: 0,
            build_us: 0,
            err: [0; 256],
        };
        // SAFETY: the entry's struct; the container outlives the call.
        unsafe { self.bridge.call(Call::Graphics, &mut a) };
        if a.ok != 1 {
            return Err(bridge::text(&a.err));
        }
        Ok(a.handle)
    }

    /// A render pipeline from a vertex (or, with `mesh`, a mesh) program and
    /// an optional fragment program, each a DXIL container that carries its
    /// own root signature.
    pub(crate) fn render_pipeline(
        &self,
        first: Program<'_>,
        fragment: Option<&[u8]>,
        targets: &RenderTargets,
        inputs: &[VertexInput],
    ) -> Result<RenderPipeline, String> {
        let mut input = [VertexInput::default(); 16];
        for (to, from) in input.iter_mut().zip(inputs) {
            *to = *from;
        }
        let (kind, first, geometry) = match first {
            Program::Vertex(v) => (1, v, None),
            Program::Mesh(m) => (2, m, None),
            Program::Geometry { vertex, geometry } => (3, vertex, Some(geometry)),
        };
        let mesh = kind == 2;
        let mut a = bridge::GraphicsArgs {
            kind,
            first: first.as_ptr() as u64,
            first_len: first.len() as u64,
            geometry: geometry.map_or(0, |g| g.as_ptr() as u64),
            geometry_len: geometry.map_or(0, |g| g.len() as u64),
            fragment: fragment.map_or(0, |f| f.as_ptr() as u64),
            fragment_len: fragment.map_or(0, |f| f.len() as u64),
            colors: targets.colors,
            depth: targets.depth,
            stencil: targets.stencil,
            samples: targets.samples,
            alpha_to_coverage: u64::from(targets.alpha_to_coverage),
            topology: targets.topology,
            blend: targets.blend,
            inputs: inputs.len().min(16) as u64,
            input,
            ok: 0,
            handle: 0,
            threads: [0; 3],
            convert_us: 0,
            build_us: 0,
            err: [0; 256],
        };
        // SAFETY: the entry's struct; the containers outlive the call.
        unsafe { self.bridge.call(Call::Graphics, &mut a) };
        if a.ok == 0 {
            return Err(bridge::text(&a.err));
        }
        tracing::debug!(convert_us = a.convert_us, build_us = a.build_us, mesh, "metal: render pipeline");
        Ok(RenderPipeline { handle: a.handle, threads: a.threads })
    }

    /// A depth-stencil state.
    pub(crate) fn depth_state(&self, mut desc: DepthArgs) -> Option<Handle> {
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::Depth, &mut desc) };
        (desc.ok != 0).then_some(desc.handle)
    }

    /// Encodes `stream` into one command buffer and commits it; the serial
    /// [`Metal::completed`] reaches when the GPU has finished it, or the
    /// word where decoding stopped.
    pub(crate) fn submit(&self, stream: &mut Stream) -> Result<u64, u64> {
        let words = stream.sealed();
        self.submit_words(words)
    }

    /// [`Metal::submit`] of a stream sealed already ([`Stream::sealed`]),
    /// which nothing recorded into since.
    ///
    /// mac (`VICTORY_METAL_RT_LAZY_USAGE`): heap slots naming textures
    /// promoted since the last submission are rewritten first
    /// (`texture::repoint_promoted`), and no promotion runs between that and
    /// the submission (`texture::PROMOTING`).
    pub(crate) fn submit_words(&self, words: &[u64]) -> Result<u64, u64> {
        self.submit_words_since(words, Default::default())
    }

    /// [`Metal::submit_words`] of work of the title's: when its submission
    /// began and when it was queued, where known (log only, the bridge's "gpu
    /// holes").
    pub(crate) fn submit_words_since(&self, words: &[u64], since: queue::Since) -> Result<u64, u64> {
        let _promoting = loop {
            if texture::repoints_waiting() {
                texture::repoint_promoted(self);
            }
            let guard = texture::PROMOTING.read().unwrap_or_else(|e| e.into_inner());
            if !texture::repoints_waiting() {
                break guard;
            }
        };
        let mut a = SubmitArgs { stream: words.as_ptr() as u64, words: words.len() as u64, ..Default::default() };
        let ago = |at: Option<std::time::Instant>| at.map_or(0, |at| (at.elapsed().as_nanos() as u64).max(1));
        (a.prepared_ago, a.queued_ago) = (ago(since.prepared), ago(since.queued));
        // SAFETY: the entry's struct; the words and the argument bytes they
        // point at outlive the call.
        unsafe { self.bridge.call(Call::Submit, &mut a) };
        if a.ok == 0 { Err(a.bad) } else { Ok(a.serial) }
    }

    /// The last serial the GPU finished (one atomic load).
    pub(crate) fn completed(&self) -> u64 {
        COMPLETED.load(Ordering::Acquire)
    }

    /// Command buffers that ended in an error so far.
    pub(crate) fn errors(&self) -> u64 {
        ERRORS.load(Ordering::Relaxed)
    }

    /// Waits until the GPU has finished `serial` or `timeout` passed; the
    /// last serial finished.
    pub(crate) fn wait(&self, serial: u64, timeout: Duration) -> u64 {
        let mut a = WaitArgs { serial, timeout_ms: timeout.as_millis() as u64, done: 0 };
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::Wait, &mut a) };
        a.done
    }

    /// A texture, resident until released.
    pub(crate) fn texture(&self, mut desc: TextureArgs) -> Option<Object> {
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::Texture, &mut desc) };
        (desc.ok != 0).then_some(Object { handle: desc.handle, resource_id: desc.resource_id })
    }

    /// A view of a texture (another format, type, levels, slices or
    /// channel order).
    /// A typed buffer view: `width` texels of Metal pixel format `format`
    /// (`bytes` each) over buffer `buffer` from byte `offset` (16-byte
    /// aligned).
    pub(crate) fn buffer_view(&self, buffer: Handle, offset: u64, width: u64, format: u64, bytes: u64) -> Option<Object> {
        let mut a = bridge::BufferViewArgs { buffer, offset, width, format, bytes_per_texel: bytes, ..Default::default() };
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::BufferView, &mut a) };
        (a.ok != 0).then_some(Object { handle: a.handle, resource_id: a.resource_id })
    }

    pub(crate) fn texture_view(&self, mut desc: ViewArgs) -> Option<Object> {
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::View, &mut desc) };
        (desc.ok != 0).then_some(Object { handle: desc.handle, resource_id: desc.resource_id })
    }

    /// Copies texture `old` into `new`, of the same shape with more usage,
    /// after everything submitted so far, and has every stream submitted
    /// after this call name `new` (or its view) where it names the first of
    /// one of `pairs` (`[old, new]` handles: the texture's own and each of
    /// its views'), until that handle is released. The serial the GPU
    /// reaches when the copy is done, or why it was not made.
    pub(crate) fn promote(&self, old: Handle, new: Handle, pairs: &[[Handle; 2]]) -> Result<u64, String> {
        let mut a = bridge::PromoteArgs {
            old,
            neu: new,
            pairs: pairs.as_ptr() as u64,
            count: pairs.len() as u64,
            ok: 0,
            serial: 0,
            err: [0; 128],
        };
        // SAFETY: the entry's struct; `pairs` is two words a pair and
        // outlives the call.
        unsafe { self.bridge.call(Call::Promote, &mut a) };
        if a.ok == 0 { Err(bridge::text(&a.err)) } else { Ok(a.serial) }
    }

    /// A sampler that heaps can hold.
    pub(crate) fn sampler(&self, mut desc: SamplerArgs) -> Option<Object> {
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::Sampler, &mut desc) };
        (desc.ok != 0).then_some(Object { handle: desc.handle, resource_id: desc.resource_id })
    }

    /// Copies a 2D region of level 0, slice 0 of a shared texture from
    /// (`upload`) or into `memory`, rows `row_bytes` apart, on the CPU.
    #[cfg(all(test, victory_dxc_metal))]
    pub(crate) fn texture_region(&self, texture: Handle, upload: bool, size: (u32, u32), memory: *mut u8, row_bytes: usize) {
        let mut a = RegionArgs {
            texture,
            write: u64::from(upload),
            width: u64::from(size.0),
            height: u64::from(size.1),
            depth: 1,
            memory: memory as u64,
            row_bytes: row_bytes as u64,
            image_bytes: (row_bytes * size.1 as usize) as u64,
            ..Default::default()
        };
        // SAFETY: the entry's struct; `memory` holds the region's rows.
        unsafe { self.bridge.call(Call::Region, &mut a) };
    }

    /// Uploads the whole of `level` (of `size`) of a shared 2D texture from
    /// `memory`, rows `row_bytes` apart, on the CPU.
    #[cfg(all(test, victory_dxc_metal))]
    pub(crate) fn texture_level(&self, texture: Handle, level: u32, size: (u32, u32), memory: *mut u8, row_bytes: usize) {
        let mut a = RegionArgs {
            texture,
            write: 1,
            level: u64::from(level),
            width: u64::from(size.0),
            height: u64::from(size.1),
            depth: 1,
            memory: memory as u64,
            row_bytes: row_bytes as u64,
            image_bytes: (row_bytes * size.1 as usize) as u64,
            ..Default::default()
        };
        // SAFETY: the entry's struct; `memory` holds the level's rows.
        unsafe { self.bridge.call(Call::Region, &mut a) };
    }
}

/// The window's layer and what presenting cost.
#[derive(Default)]
struct Presenting {
    /// The window, once it has a layer.
    window: Option<usize>,
    /// When the next try for a layer may come, after a failed one.
    retry: Option<Instant>,
    failures: u32,
    /// Since the last report: frames, CPU in our call, and the first frame's time.
    frames: u64,
    cpu_ns: u64,
    since: Option<Instant>,
    size: (u64, u64),
    /// mac: the last present, the slowest frame since the report, and the
    /// frames slower than 200 ms (under 5 fps) and 125 ms (under 8 fps).
    last: Option<Instant>,
    worst_ns: u64,
    under5: u32,
    under8: u32,
    /// mac: the frames since the report by their time (the frame line's
    /// `frame_hist`, for a run's 1% low).
    hist: frame_hist::Hist,
}

/// How often the frame line is written.
const REPORT: Duration = Duration::from_secs(5);

/// `VICTORY_METAL_VIEW_LOG=1` (log only, off by default): the frame line
/// is followed by the view table's (`crate::descriptor::log_views`: its
/// entries and the placed views' shapes). Read once.
#[cfg(windows)]
fn view_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_METAL_VIEW_LOG"))
}
/// Frames between checks that the drawable still has the window's size.
pub(crate) const REFIT: u64 = 30;
/// Tries for a layer before presenting stops for the run.
const TRIES: u32 = 20;

/// Every title frame's time (present to present), for the frame line.
static FRAME_NS: AtomicU64 = AtomicU64::new(0);
static HAS_LAYER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Metal {
    /// Whether the window's Metal layer has already been attached.
    pub(crate) fn has_layer(&self) -> bool {
        HAS_LAYER.load(Ordering::Acquire)
    }

    /// Shows title frame `frame`, whose shown plane is `size` (width,
    /// height) when known, in VIctory's window.
    pub(crate) fn present(&self, frame: u64, size: Option<(u32, u32)>, texture: Handle, overlay: Handle) {
        let mut p = self.presenting.lock().unwrap_or_else(|e| e.into_inner());
        if p.window.is_none() && !self.find_layer(&mut p, size) {
            return;
        }
        HAS_LAYER.store(true, Ordering::Release);
        let mut args = PresentArgs { frame, refit: u64::from(frame % REFIT == 0), texture, overlay, ..Default::default() };
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::Present, &mut args) };
        let now = Instant::now();
        let since = *p.since.get_or_insert(now);
        if let Some(last) = p.last.replace(now) {
            let ns = (now - last).as_nanos() as u64;
            p.worst_ns = p.worst_ns.max(ns);
            p.under5 += u32::from(ns > 200_000_000);
            p.under8 += u32::from(ns > 125_000_000);
            p.hist.add(ns);
        }
        p.frames += 1;
        p.cpu_ns += args.cpu_ns;
        if args.waited_ns > 0 {
            waits::add(waits::Wait::Drawable, Duration::from_nanos(args.waited_ns));
        }
        if args.ok != 0 {
            p.size = (args.width, args.height);
        }
        let elapsed = now - since;
        if elapsed >= REPORT {
            let frames = p.frames.max(1) as f64;
            let seconds = elapsed.as_secs_f64();
            FRAME_NS.store((seconds * 1e9 / frames) as u64, Ordering::Relaxed);
            let gpu_ms = GPU_NS.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            let upload_ms = queue::take_upload_ns() as f64 / 1e6 / frames;
            let waits = waits::line(&waits::take(), frames);
            let (bytes, wraps, ..) = memory::counts();
            // Draws and dispatches left out for want of a pipeline: not made yet, refused.
            let [unmade, refused] = crate::pipeline::take_left_out();
            crate::descriptor::reports::log(frames);
            // mac: the view table's line, which only the D3D12 path's frame
            // line wrote (host.rs), with `VICTORY_METAL_VIEW_LOG=1` (it walks
            // the table under its read lock).
            #[cfg(windows)]
            if view_log() {
                crate::descriptor::log_views(frames);
            }
            // mac: `VICTORY_MASK_COUNT=1`'s line, which only the D3D12
            // path's frame line wrote (host.rs); nothing without it.
            crate::mask_count::log(frames);
            // mac: `VICTORY_CULL_LOG=1`'s lines; nothing without it.
            #[cfg(windows)]
            crate::cull_log::log();
            crate::texback::log(frames);
            upload_stats::log(frames);
            upload_repeats::log(frames);
            mipcard::cover_log();
            streaming::log(frames);
            crate::delivery_log::log(frames);
            #[cfg(windows)]
            crate::exception_stats::log(frames);
            // mac: with `VICTORY_MEMORY_KINDS=1`, the costs per kind of
            // title memory and the guards' counts, which only the D3D12
            // path's frame line wrote (host.rs).
            // And the guards' line with `VICTORY_METAL_DELIVERY_LOG=1` too
            // (the faults on blocks found open, `VICTORY_OPENED_FAULTS`).
            if crate::memory_kinds::on() {
                crate::memory_kinds::log(frames);
            }
            if crate::memory_kinds::on() || crate::delivery_log::on() {
                tracing::info!("metal guards per frame{}", crate::watch::frame_line(frames));
            }
            if crate::delivery_log::on() {
                tracing::info!("metal viewed textures with no write watch: {}", texture::untracked_line());
            }
            if cpu_pictures::on() {
                tracing::info!("metal pictures the CPU draws (VICTORY_METAL_CPU_PICTURES), per frame: {}", cpu_pictures::line(frames));
            }
            if let Some(line) = crate::list::metal::small_passes::line(frames as f64) {
                tracing::info!("{line}");
            }
            if let Some(line) = wire_overlay::line(frames as f64) {
                tracing::info!("{line}");
            }
            if small_looks::a_frame() > 0 {
                tracing::info!("metal small pictures (VICTORY_METAL_SMALL_LOOKS): {}", small_looks::line(frames));
            }
            if discards::on() {
                tracing::info!("metal discards (DiscardResource): {}", discards::line(frames));
            }
            if rt_usage::on() {
                tracing::info!(
                    "metal render target usage census (shader write, pixel format views): {}",
                    rt_usage::line()
                );
                if rt_usage::lazy() {
                    tracing::info!("metal lazy render target usage (VICTORY_METAL_RT_LAZY_USAGE): {}", rt_usage::lazy_line());
                }
            }
            tracing::info!(
                frame,
                fps = format_args!("{:.2}", frames / seconds),
                frame_ms = format_args!("{:.1}", seconds * 1e3 / frames),
                gpu_ms = format_args!("{gpu_ms:.1}"),
                upload_ms = format_args!("{upload_ms:.1}"),
                present_ms = format_args!("{:.2}", p.cpu_ns as f64 / 1e6 / frames),
                drawable = format_args!("{}x{}", p.size.0, p.size.1),
                wrapped_mib = bytes >> 20,
                wraps,
                pipelines = ?crate::pipeline::metal::made(),
                // Pipelines queued and not made now; and per frame, the draws and dispatches left out
                // because theirs was not made yet (the price of a short `VICTORY_PIPELINE_WAIT_MS`
                // and of not waiting twice, `pipeline::make`), or was refused, not translated or skipped.
                pipelines_waiting = crate::pipeline::making(),
                skipped_unmade = format_args!("{:.2}", unmade as f64 / frames),
                skipped_refused = format_args!("{:.2}", refused as f64 / frames),
                unmade_count = unmade,
                refused_count = refused,
                gpu_errors = self.errors(),
                completed = self.completed(),
                worst_ms = format_args!("{:.0}", p.worst_ns as f64 / 1e6),
                under5 = p.under5,
                under8 = p.under8,
                // The frames by their time: `<under this many ms>:<frames>`, the last `+` (`frame_hist`).
                frame_hist = %p.hist.text(),
                // Per frame: CPU time outside the GPU's command buffers, milliseconds/spans (`waits`).
                waits = %waits,
                "metal frame summary"
            );
            // mac (`VICTORY_HEAP_SYNC_CALLER=1`): the shares the asking thread did itself, and its wait at the end.
            if let Some(line) = crate::sync_caller::line(frames as f64) {
                tracing::info!("metal: {line}");
            }
            // mac (`VICTORY_ARGS_PLAN`): the calls whose arguments were made by their pipeline's plan.
            if let Some(line) = crate::list::metal::plan::line(frames) {
                tracing::info!("metal: {line}");
            }
            // mac (`VICTORY_HEAP_SYNC_CACHE=1`, log only): what the slots written from what was kept did besides.
            if let Some(line) = crate::descriptor::metal::kept_line(frames) {
                tracing::info!("metal: {line}");
            }
            // mac (`VICTORY_SLOT_NULLS`): the slots of empty references written from what their records gave once.
            if let Some(line) = crate::descriptor::metal::nulls::line(frames) {
                tracing::info!("metal: {line}");
            }
            if crate::pipeline::mesh_pull() {
                // (made, compute pipeline refused, render pipeline refused), and the
                // mesh pipelines without a variant by reason.
                let [geometry_emulation, linked_pair, primitive_outputs, no_position, clip_distance, other_system_value, other] =
                    crate::pipeline::metal::pull_none();
                tracing::info!(
                    pull_pipelines = ?crate::pipeline::metal::pull_made(),
                    pull_merged = ?crate::pipeline::metal::pull_merged_made(),
                    geometry_emulation,
                    linked_pair,
                    primitive_outputs,
                    no_position,
                    clip_distance,
                    other_system_value,
                    other,
                    "metal mesh pull variants (VICTORY_METAL_MESH_PULL); then pipelines without one, by reason"
                );
                if crate::pipeline::pull_lean_reads() {
                    tracing::info!("VICTORY_METAL_PULL_LEAN=reads: {}", crate::pipeline::metal::lean_text());
                }
            }
            (p.frames, p.cpu_ns, p.since) = (0, 0, Some(now));
            (p.worst_ns, p.under5, p.under8) = (0, 0, 0);
            p.hist = frame_hist::Hist::default();
        }
    }

    /// Puts a Metal layer on the title's window, or on a window of ours
    /// (the plane's size, else 1280x720). False while there is none yet.
    fn find_layer(&self, p: &mut Presenting, size: Option<(u32, u32)>) -> bool {
        let now = Instant::now();
        if p.failures >= TRIES || p.retry.is_some_and(|at| now < at) {
            return false;
        }
        let (width, height) = size.unwrap_or((1280, 720));
        let hwnd = match crate::host::title_window() {
            Some(hwnd) => hwnd,
            None => match crate::host::window(width, height) {
                Ok(hwnd) => hwnd,
                Err(e) => {
                    p.failures = TRIES;
                    tracing::error!(error = %e, "metal: no window to present to");
                    return false;
                }
            },
        };
        let mut args = LayerArgs { hwnd: hwnd.0 as usize as u64, ok: 0, width: 0, height: 0, err: [0; 128] };
        // SAFETY: the entry's struct.
        unsafe { self.bridge.call(Call::Layer, &mut args) };
        if args.ok == 0 {
            p.failures += 1;
            p.retry = Some(now + Duration::from_millis(250));
            tracing::warn!(tries = p.failures, "metal: no layer on the window yet: {}", bridge::text(&args.err));
            return false;
        }
        tracing::info!(width = args.width, height = args.height, "metal: presenting through the window's Metal layer");
        p.window = Some(hwnd.0 as usize);
        true
    }
}
