//! `amd_fidelityfx_loader_xbox.dll`: AMD FidelityFX's API, served by the
//! host's PC build of it on the host GPU when the user names a folder that
//! holds one (`VICTORY_FIDELITYFX_DIR`). Without it, or if it offers no
//! upscaler for the host GPU, this module stays out of the registry and the
//! title's own console DLLs run as before.
//!
//! Both builds have the same API (the FidelityFX SDK's, MIT): five functions
//! over chains of descriptions, each starting with a type id and the next
//! one's address; contexts are opaque pointers. The console-specific parts
//! are translated: the backend description names the console device (type
//! 0x0100_0002; on PC type 2 with the host device), and a dispatch names the
//! title's command list and resources (their host list and host copies, in
//! the states the title gives, see `victory_gpu::external`). The rest passes
//! through unchanged: sizes, flags, jitter, motion-vector scale, camera
//! values, the resource descriptions, the context. Only the upscaler: other
//! effects (frame generation) are refused.
//!
//! mac: `VICTORY_METAL_UPSCALER=probe` (off by default) answers the same five
//! functions here, with no host library, and logs what the title asks: the
//! context it makes, its queries and each upscaling it would run (sizes,
//! flags, the seven resources' descriptions and states). Nothing is upscaled,
//! so the world's picture is not written; the title's own console DLL does
//! not run. The answers to the jitter queries are the ones vodka-macos gives
//! (`larp-gpu/src/dlss.rs` at e64c6ae, GPL-3, which follows FSR's own
//! `ffx_fsr3upscaler.cpp`).
//!
//! mac: `VICTORY_METAL_UPSCALER=metalfx` (off by default, `VICTORY_GPU=metal`)
//! answers and logs the same way, and records each upscaling for the Metal
//! backend's own upscaler in the title's list where the dispatch stands
//! (`victory_gpu::external::metal_upscale`): MetalFX's temporal upscaler in
//! place of FidelityFX's, then a sharpening pass into the title's output.
//! What a FidelityFX context flag or dispatch value means to the upscaler
//! (HDR, inverted depth, exposure found by the upscaler, motion vectors of
//! the output's size; a motion-vector scale of 0 read as 1, a pre-exposure
//! that is not finite and above 0 read as 1) follows vodka-macos's DLSS path
//! in the same file.
#![allow(non_snake_case)]
// Title code calls these through its import table.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use victory_gpu::object::Object;
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::core::Interface;

use crate::{HleModule, hle_export};

/// The PC build's upscaler, which has the five functions itself.
const DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";

// Return codes.
const OK: u32 = 0;
const UNKNOWN_TYPE: u32 = 2;
const NO_PROVIDER: u32 = 4;
const PARAMETER: u32 = 6;

// Description types.
const CREATE_UPSCALE: u64 = 0x1_0000;
const DISPATCH_UPSCALE: u64 = 0x1_0001;
const CONSOLE_BACKEND: u64 = 0x100_0002;
const HOST_BACKEND: u64 = 2;
const GET_VERSIONS: u64 = 4;
const GET_PROVIDER_VERSION: u64 = 6;
const MEMORY_USAGE_WITH_DEVICE: u64 = 0x1_0009;
// The upscaler's queries the probe answers (`ffx_upscale.h`).
const JITTER_PHASE_COUNT: u64 = 0x1_0004;
const JITTER_OFFSET: u64 = 0x1_0005;
const MEMORY_USAGE: u64 = 0x1_0008;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

/// An upscaler context: flags, largest render and output sizes, a message
/// callback.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: usize,
}

/// The backend description: a device.
#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

/// A resource, its description (type, format, sizes, mips, flags, usage)
/// and the state it is in.
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

/// One upscaling: the command list, then colour, depth, motion vectors,
/// exposure, reactive mask, transparency mask and output; then jitter,
/// motion-vector scale, sizes, sharpening, frame time, pre-exposure, reset,
/// camera and flags, which pass through.
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    list: *mut c_void,
    resources: [Resource; 7],
    rest: [u32; 18],
}

const _: () = assert!(size_of::<CreateUpscale>() == 0x30);
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<DispatchUpscale>() == 0x1b0);

/// The versions a backend offers: count in and out, ids, names.
#[repr(C)]
struct GetVersions {
    header: Header,
    create_kind: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const c_char,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const c_char,
}

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
/// Configure, query and dispatch.
type Call = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;

struct Host {
    create: Create,
    destroy: Destroy,
    configure: Call,
    query: Call,
    dispatch: Call,
    device: ID3D12Device,
}

// SAFETY: D3D12 devices are free-threaded; the rest is code.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

static HOST: OnceLock<Host> = OnceLock::new();

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// mac: the switch of the probe (and, later, of the Metal backend's own
/// upscaler): `probe`; unset, empty, `0` and `off` leave everything as it is.
pub const SWITCH: &str = "VICTORY_METAL_UPSCALER";

/// What answers the title's calls when no host library does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Own {
    /// Nothing of ours: the title's own DLLs run.
    Off,
    /// The calls are answered and logged; nothing is upscaled.
    Probe,
    /// The calls are answered and logged, and each upscaling is run by the
    /// Metal backend's own upscaler (MetalFX), then sharpened.
    MetalFx,
}

/// The switch's meaning; `Err` holds a value it does not know.
fn own_of(value: Option<&str>) -> Result<Own, String> {
    match value.map(str::trim) {
        None | Some("" | "0" | "off") => Ok(Own::Off),
        Some("probe") => Ok(Own::Probe),
        Some("metalfx") => Ok(Own::MetalFx),
        Some(other) => Err(other.to_owned()),
    }
}

/// [`SWITCH`], read once. `metalfx` needs the Metal backend.
fn own() -> Own {
    static OWN: OnceLock<Own> = OnceLock::new();
    *OWN.get_or_init(|| {
        let own = own_of(std::env::var(SWITCH).ok().as_deref()).unwrap_or_else(|other| {
            tracing::warn!("{SWITCH}={other}: expected probe or metalfx; the title's own FidelityFX DLLs run");
            Own::Off
        });
        if own == Own::MetalFx && !victory_gpu::external::metal_on() {
            tracing::warn!("{SWITCH}=metalfx needs VICTORY_GPU=metal; the title's own FidelityFX DLLs run");
            return Own::Off;
        }
        own
    })
}

/// Whether the calls are answered here without a host library: the switch
/// asks for it and no host library serves.
fn probing() -> bool {
    HOST.get().is_none() && own() != Own::Off
}

/// `VICTORY_METAL_UPSCALER_SHARPEN=<0..1>`: the strength of the sharpening
/// after the Metal backend's upscaler (0.2 unset, as vodka-macos has it; 0:
/// none).
fn sharpen_of(value: Option<&str>) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|s| s.is_finite())
        .map_or(0.2, |s| s.clamp(0.0, 1.0))
}

/// `VICTORY_METAL_UPSCALER_JITTER=<x>,<y>`: what the title's jitter is
/// multiplied by for the Metal backend's upscaler (1,1 unset; -1,-1 if the
/// upscaler takes the offset the other way round), to settle by eye.
fn jitter_signs_of(value: Option<&str>) -> [f32; 2] {
    value
        .and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some([x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?])
        })
        .filter(|s| s.iter().all(|m| m.is_finite()))
        .unwrap_or([1.0, 1.0])
}

/// The sharpening's strength and the jitter's multipliers, read once.
fn tuning() -> (f32, [f32; 2]) {
    static TUNING: OnceLock<(f32, [f32; 2])> = OnceLock::new();
    *TUNING.get_or_init(|| {
        (
            sharpen_of(std::env::var("VICTORY_METAL_UPSCALER_SHARPEN").ok().as_deref()),
            jitter_signs_of(std::env::var("VICTORY_METAL_UPSCALER_JITTER").ok().as_deref()),
        )
    })
}

/// A context of ours: what the title made it with, its number among the
/// contexts made (a new one starts the upscaler's history anew), and how
/// many upscalings the title has asked of it.
struct Probe {
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    number: u32,
    dispatches: AtomicU64,
}

/// The constants the Metal library reads for an upscaling
/// (`victory_gpu::external::MetalUpscale`): the context's flags and largest
/// sizes, and the dispatch's sizes, jitter (times `signs`), motion-vector
/// scale (0 read as 1), reset and pre-exposure (1 unless finite and above 0:
/// anything else would blank the picture, as vodka-macos notes for DLSS),
/// with `sharpen`. The exposure is left to the upscaler when the context
/// says so or the dispatch names no exposure texture. The last four are the
/// dispatch's camera near and far planes, vertical field of view and frame
/// time (ms) as float bits, untouched: for what follows the upscaler.
fn metal_constants(probe: &Probe, dispatch: &DispatchUpscale, sharpen: f32, signs: [f32; 2]) -> [u32; 20] {
    let r = &dispatch.rest;
    let float = |i: usize| f32::from_bits(r[i]);
    let scale = |i: usize| if float(i) == 0.0 { 1.0 } else { float(i) };
    let pre_exposure = Some(float(11)).filter(|p| p.is_finite() && *p > 0.0).unwrap_or(1.0);
    let auto_exposure = probe.flags & 0x20 != 0 || dispatch.resources[3].resource.is_null();
    let flags = u32::from(probe.flags & 1 != 0)
        | u32::from(probe.flags & 8 != 0) << 1
        | u32::from(auto_exposure) << 2
        | u32::from(r[12] & 0xff != 0) << 3
        | u32::from(probe.flags & 2 != 0) << 4;
    [
        r[4],
        r[5],
        r[6],
        r[7],
        (float(0) * signs[0]).to_bits(),
        (float(1) * signs[1]).to_bits(),
        scale(2).to_bits(),
        scale(3).to_bits(),
        flags,
        pre_exposure.to_bits(),
        sharpen.to_bits(),
        probe.number,
        probe.max_render[0],
        probe.max_render[1],
        probe.max_output[0],
        probe.max_output[1],
        r[13],
        r[14],
        r[15],
        r[10],
    ]
}

/// `VICTORY_METAL_UPSCALER=metalfx`: the upscaling recorded for the Metal
/// backend's own upscaler in the title's list, where the dispatch stands.
fn metal_dispatch(probe: &Probe, dispatch: &DispatchUpscale) -> u32 {
    let object = |i: usize| dispatch.resources[i].resource.cast::<Object>().cast_const();
    let (sharpen, signs) = tuning();
    let asked = victory_gpu::external::MetalUpscale {
        color: object(0),
        depth: object(1),
        motion: object(2),
        exposure: object(3),
        output: object(6),
        constants: metal_constants(probe, dispatch, sharpen, signs),
    };
    match victory_gpu::external::metal_upscale(dispatch.list.cast::<Object>().cast_const(), &asked) {
        Ok(textures) => {
            once!(
                info,
                ?textures,
                sharpen,
                jitter_x_times = signs[0],
                jitter_y_times = signs[1],
                "FidelityFX: first upscaling recorded for the Metal backend's own upscaler; each texture's Metal format, width and height (colour, depth, motion vectors, exposure, output)"
            );
            OK
        }
        Err(why) => {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!("FidelityFX: an upscaling was not recorded for the Metal backend's upscaler: {why}; the picture is not written");
            }
            PARAMETER
        }
    }
}

/// The upscaler's query for its jitter sequence's length.
#[repr(C)]
struct PhaseCount {
    header: Header,
    render_width: u32,
    display_width: u32,
    out: *mut i32,
}

/// The upscaler's query for one jitter offset of the sequence.
#[repr(C)]
struct JitterOffset {
    header: Header,
    index: i32,
    count: i32,
    x: *mut f32,
    y: *mut f32,
}

/// The upscaler's query for its memory: total and aliasable bytes.
#[repr(C)]
struct MemoryUsage {
    header: Header,
    out: *mut [u64; 2],
}

const _: () = assert!(size_of::<PhaseCount>() == 0x20);
const _: () = assert!(size_of::<JitterOffset>() == 0x28);
const _: () = assert!(size_of::<MemoryUsage>() == 0x18);

/// The length of the jitter sequence for a render and a display width, as
/// FSR gives it: 8 times the ratio of the pixel areas.
fn phase_count(render_width: u32, display_width: u32) -> i32 {
    (8.0f32 * (display_width as f32 / render_width as f32).powi(2)) as i32
}

/// FSR's Halton number.
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current /= base;
    }
    result
}

/// Offset `index` of a jitter sequence of `count` (above 0), in pixels of
/// the render size, each within half a pixel.
fn jitter(index: i32, count: i32) -> [f32; 2] {
    let i = index.rem_euclid(count) + 1;
    [halton(i, 2) - 0.5, halton(i, 3) - 0.5]
}

// Diagnostic only. The sign of Halton X normally predicts frame parity.
// Permute adjacent pairs within a cycle to test those variables separately
// at the same resolution, with the exact same set of sample positions.
fn phase_index(index: i32, count: i32, probe: bool) -> i32 {
    if !probe {
        return index;
    }
    let i = index.rem_euclid(count);
    match i % 4 {
        1 if i + 1 < count => i + 1,
        2 => i - 1,
        _ => i,
    }
}

/// The kinds of a chain of descriptions, the first 8.
fn chain(mut desc: *const Header) -> Vec<String> {
    let mut kinds = Vec::new();
    // SAFETY: the title's chain, each description starting with its header.
    while let Some(h) = unsafe { desc.as_ref() } {
        if kinds.len() == 8 {
            break;
        }
        kinds.push(format!("{:#x}", h.kind));
        desc = h.next;
    }
    kinds
}

/// The names of an upscaling's resources, in the description's order.
const RESOURCES: [&str; 7] = [
    "colour",
    "depth",
    "motion vectors",
    "exposure",
    "reactive",
    "transparency",
    "output",
];

/// What of an upscaling stays the same from frame to frame: which resources
/// it names, their descriptions and states, the render and output sizes,
/// the motion-vector scale, sharpening and the flags.
fn asked(dispatch: &DispatchUpscale) -> String {
    let mut text = String::new();
    for (name, r) in RESOURCES.iter().zip(&dispatch.resources) {
        if r.resource.is_null() {
            text.push_str(&format!("{name}: none; "));
            continue;
        }
        let [kind, format, width, height, depth, mips, flags, usage] = r.description;
        text.push_str(&format!(
            "{name}: type {kind} format {format} {width}x{height}x{depth} mips {mips} flags {flags:#x} usage {usage:#x} state {:#x}; ",
            r.state
        ));
    }
    let r = &dispatch.rest;
    let float = |i: usize| f32::from_bits(r[i]);
    text.push_str(&format!(
        "render {}x{} upscale {}x{} motion-vector scale {} {} sharpen {} at {} camera near {} far {} fov {} metres {} flags {:#x}",
        r[4],
        r[5],
        r[6],
        r[7],
        float(2),
        float(3),
        r[8] & 0xff,
        float(9),
        float(13),
        float(14),
        float(15),
        float(16),
        r[17],
    ));
    text
}

/// The probe's line for an upscaling: said for the first, for the first 32
/// that ask other than the one before, and for every 1,024th, so the log
/// shows both what is asked and that it is asked every frame.
fn probe_dispatch(probe: &Probe, dispatch: &DispatchUpscale) {
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    static CHANGES: AtomicU64 = AtomicU64::new(0);
    let n = probe.dispatches.fetch_add(1, Ordering::Relaxed) + 1;
    let now = asked(dispatch);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let changed = last.as_deref() != Some(now.as_str());
    let r = &dispatch.rest;
    let float = |i: usize| f32::from_bits(r[i]);
    if changed && CHANGES.fetch_add(1, Ordering::Relaxed) < 32 {
        tracing::info!(
            n,
            list = !dispatch.list.is_null(),
            jitter_x = float(0),
            jitter_y = float(1),
            frame_ms = float(10),
            pre_exposure = float(11),
            reset = r[12] & 0xff,
            "FidelityFX probe: an upscaling asked (not run): {now}"
        );
    } else if n % 1024 == 0 {
        tracing::info!(
            n,
            jitter_x = float(0),
            jitter_y = float(1),
            frame_ms = float(10),
            reset = r[12] & 0xff,
            "FidelityFX probe: upscalings asked of this context so far"
        );
    }
    if changed {
        *last = Some(now);
    }
}

/// Serves the title's FidelityFX calls with the PC upscaler in `dir`
/// (`VICTORY_FIDELITYFX_DIR`) if it offers one for the host GPU; else the
/// title's own DLLs run. Call once, before the import registry is first
/// used: it holds this module only when serving.
pub fn use_host_dir(dir: Option<&Path>) {
    let Some(dir) = dir else {
        match own() {
            Own::Off => {}
            Own::Probe => {
                tracing::info!(
                    "{SWITCH}=probe: the title's FidelityFX calls are answered here and logged; nothing is upscaled, the title's own FidelityFX DLLs do not run"
                );
                return;
            }
            Own::MetalFx => {
                let (sharpen, signs) = tuning();
                tracing::info!(
                    sharpen,
                    jitter_x_times = signs[0],
                    jitter_y_times = signs[1],
                    "{SWITCH}=metalfx: the title's FidelityFX calls are answered here and each upscaling is run by the Metal backend's own upscaler (MetalFX), then sharpened (VICTORY_METAL_UPSCALER_SHARPEN, VICTORY_METAL_UPSCALER_JITTER); the title's own FidelityFX DLLs do not run"
                );
                return;
            }
        }
        tracing::info!(
            "no FidelityFX folder (VICTORY_FIDELITYFX_DIR): a title's own FidelityFX DLLs run"
        );
        return;
    };
    match load(dir) {
        Ok((host, versions)) => {
            tracing::info!(folder = %dir.display(), versions, "FidelityFX: the host's upscaler serves the title's");
            let _ = HOST.set(host);
        }
        Err(why) => tracing::warn!(
            folder = %dir.display(),
            "FidelityFX: {why}; the title's own DLLs run"
        ),
    }
}

/// Whether the title's FidelityFX calls are answered here: by the host's
/// FidelityFX, or by the probe ([`SWITCH`]).
pub(crate) fn serving() -> bool {
    HOST.get().is_some() || own() != Own::Off
}

/// The probe's `ffxCreateContext`: a context of its own, and what the title
/// asked for.
fn probe_create(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    if context.is_null() || desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a chain of descriptions.
    let kind = unsafe { (*desc).kind };
    if kind != CREATE_UPSCALE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX probe: a context of another effect than the upscaler was refused"
        );
        return NO_PROVIDER;
    }
    // SAFETY: an upscaler description, by its type.
    let upscale = unsafe { desc.cast::<CreateUpscale>().read() };
    tracing::info!(
        flags = format_args!("{:#x}", upscale.flags),
        hdr = upscale.flags & 1 != 0,
        display_size_motion_vectors = upscale.flags & 2 != 0,
        jittered_motion_vectors = upscale.flags & 4 != 0,
        depth_inverted = upscale.flags & 8 != 0,
        depth_infinite = upscale.flags & 0x10 != 0,
        auto_exposure = upscale.flags & 0x20 != 0,
        dynamic_resolution = upscale.flags & 0x40 != 0,
        max_render = format_args!("{}x{}", upscale.max_render[0], upscale.max_render[1]),
        max_output = format_args!("{}x{}", upscale.max_output[0], upscale.max_output[1]),
        chain = ?chain(desc),
        "FidelityFX probe: the title made an upscaler context"
    );
    static MADE: AtomicU64 = AtomicU64::new(0);
    let probe = Box::new(Probe {
        flags: upscale.flags,
        max_render: upscale.max_render,
        max_output: upscale.max_output,
        number: MADE.fetch_add(1, Ordering::Relaxed) as u32 + 1,
        dispatches: AtomicU64::new(0),
    });
    // SAFETY: the title's slot for its context.
    unsafe { context.write(Box::into_raw(probe).cast()) };
    OK
}

/// The probe's `ffxDestroyContext`.
fn probe_destroy(context: *mut *mut c_void) -> u32 {
    if context.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title's slot, holding what `probe_create` wrote.
    let probe = unsafe { context.read() }.cast::<Probe>();
    if probe.is_null() {
        return PARAMETER;
    }
    // SAFETY: made by `probe_create`; the title destroys it once.
    let probe = unsafe { Box::from_raw(probe) };
    // SAFETY: the title's slot.
    unsafe { context.write(null_mut()) };
    tracing::info!(
        flags = format_args!("{:#x}", probe.flags),
        max_render = format_args!("{}x{}", probe.max_render[0], probe.max_render[1]),
        max_output = format_args!("{}x{}", probe.max_output[0], probe.max_output[1]),
        dispatches = probe.dispatches.load(Ordering::Relaxed),
        "FidelityFX probe: the title destroyed its upscaler context"
    );
    OK
}

/// The probe's `ffxQuery`: the jitter sequence as FSR gives it, no memory
/// used; any other query is refused and named.
fn probe_query(desc: *mut Header) -> u32 {
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    match kind {
        JITTER_PHASE_COUNT => {
            // SAFETY: a phase count query, by its type.
            let q = unsafe { desc.cast::<PhaseCount>().read() };
            if q.render_width == 0 || q.out.is_null() {
                return PARAMETER;
            }
            let count = phase_count(q.render_width, q.display_width);
            once!(
                info,
                render_width = q.render_width,
                display_width = q.display_width,
                count,
                "FidelityFX probe: first jitter phase count asked"
            );
            // SAFETY: the title's out pointer.
            unsafe { q.out.write(count) };
            OK
        }
        JITTER_OFFSET => {
            // SAFETY: a jitter offset query, by its type.
            let q = unsafe { desc.cast::<JitterOffset>().read() };
            if q.count <= 0 || q.x.is_null() || q.y.is_null() {
                return PARAMETER;
            }
            static PROBE: OnceLock<bool> = OnceLock::new();
            let probe = *PROBE.get_or_init(|| {
                std::env::var("VICTORY_LAMP_PHASE").is_ok_and(|v| v == "1")
                    && std::env::var("VICTORY_METAL_BLINK_METER").is_ok_and(|v| v == "2")
            });
            let [x, y] = jitter(phase_index(q.index, q.count, probe), q.count);
            once!(
                info,
                index = q.index,
                count = q.count,
                x,
                y,
                "FidelityFX probe: first jitter offset asked"
            );
            // SAFETY: the title's out pointers.
            unsafe {
                q.x.write(x);
                q.y.write(y);
            }
            OK
        }
        MEMORY_USAGE => {
            // SAFETY: a memory query, by its type.
            let q = unsafe { desc.cast::<MemoryUsage>().read() };
            if q.out.is_null() {
                return PARAMETER;
            }
            // SAFETY: the title's out pointer.
            unsafe { q.out.write_unaligned([0, 0]) };
            OK
        }
        other => {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    kind = format_args!("{other:#x}"),
                    chain = ?chain(desc),
                    "FidelityFX probe: a query of a kind not answered"
                );
            }
            UNKNOWN_TYPE
        }
    }
}

/// The probe's `ffxDispatch`: the upscaling is logged, not run.
fn probe_dispatch_call(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    if context.is_null() || desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    if kind != DISPATCH_UPSCALE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX probe: a dispatch of another kind than an upscaling was refused"
        );
        return UNKNOWN_TYPE;
    }
    // SAFETY: the title's slot, holding what `probe_create` wrote.
    let Some(probe) = (unsafe { context.read().cast::<Probe>().as_ref() }) else {
        return PARAMETER;
    };
    // SAFETY: an upscaling, by its type.
    let dispatch = unsafe { desc.cast::<DispatchUpscale>().read() };
    probe_dispatch(probe, &dispatch);
    if own() == Own::MetalFx {
        return metal_dispatch(probe, &dispatch);
    }
    OK
}

fn load(dir: &Path) -> Result<(Host, String), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    // The search flags below want a full path.
    let path = std::path::absolute(dir.join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} there"));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Its own folder and System32 only, never the current folder.
    let search = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
    // SAFETY: a NUL-terminated path to the user's FidelityFX build.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), search) };
    if module.is_null() {
        return Err(format!(
            "{DLL} did not load ({})",
            std::io::Error::last_os_error()
        ));
    }
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    let device = victory_gpu::external::host_device().ok_or("there is no host GPU")?;
    // SAFETY: the API's exports, with its signatures.
    let host = unsafe {
        Host {
            create: std::mem::transmute::<*const c_void, Create>(find(c"ffxCreateContext")?),
            destroy: std::mem::transmute::<*const c_void, Destroy>(find(c"ffxDestroyContext")?),
            configure: std::mem::transmute::<*const c_void, Call>(find(c"ffxConfigure")?),
            query: std::mem::transmute::<*const c_void, Call>(find(c"ffxQuery")?),
            dispatch: std::mem::transmute::<*const c_void, Call>(find(c"ffxDispatch")?),
            device,
        }
    };
    let versions = versions(&host)?;
    Ok((host, versions))
}

/// The upscaler versions the host DLL offers for the host GPU, by name; an
/// error if none.
fn versions(host: &Host) -> Result<String, String> {
    let mut count = 0u64;
    let mut query = GetVersions {
        header: Header {
            kind: GET_VERSIONS,
            next: null_mut(),
        },
        create_kind: CREATE_UPSCALE,
        device: host.device.as_raw(),
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a version query naming the host device.
    let code = unsafe { (host.query)(null_mut(), &mut query.header) };
    if code != OK || count == 0 {
        return Err(format!(
            "it offers no upscaler for the host GPU (code {code})"
        ));
    }
    let mut names = vec![null::<c_char>(); count as usize];
    query.names = names.as_mut_ptr();
    // SAFETY: as above, with room for `count` names.
    unsafe { (host.query)(null_mut(), &mut query.header) };
    Ok(names
        .iter()
        .filter(|n| !n.is_null())
        // SAFETY: NUL-terminated names the DLL keeps.
        .map(|&n| unsafe { CStr::from_ptr(n) }.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", "))
}

/// Puts the host backend after the title's upscaler description, in place
/// of the console's backend that follows it (where the title puts it);
/// anywhere else the console's is left for the host DLL to ignore, ours
/// coming first.
fn link(upscale: &mut CreateUpscale, backend: &mut Backend) {
    let after = upscale.header.next;
    // SAFETY: the title's chain.
    backend.header.next = match unsafe { after.as_ref() } {
        Some(h) if h.kind == CONSOLE_BACKEND => h.next,
        _ => after,
    };
    backend.header.kind = HOST_BACKEND;
    upscale.header.next = &raw mut backend.header;
}

/// A FidelityFX resource state as the host resource state it means (as the
/// PC backend reads it); `None` for generic read and indirect arguments,
/// which a host texture cannot be in.
fn host_state(state: u32) -> Option<u32> {
    Some(match state {
        0x1 | 0x80 => 0,  // common, present
        0x2 => 0x8,       // unordered access
        0x4 => 0x40,      // compute read
        0x8 => 0x80,      // pixel read
        0xc => 0xc0,      // both
        0x10 => 0x800,    // copy source
        0x20 => 0x400,    // copy destination
        0x100 => 0x4,     // render target
        0x200 => 0x10,    // depth write
        _ => return None, // generic read, indirect arguments
    })
}

extern "C" fn ffxCreateContext(
    context: *mut *mut c_void,
    desc: *mut Header,
    memory: *const c_void,
) -> u32 {
    let Some(host) = HOST.get() else {
        return if probing() { probe_create(context, desc) } else { NO_PROVIDER };
    };
    if context.is_null() || desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a chain of descriptions.
    let kind = unsafe { (*desc).kind };
    if kind != CREATE_UPSCALE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX: only the upscaler runs on the host; another effect was refused"
        );
        return NO_PROVIDER;
    }
    // SAFETY: an upscaler description, by its type.
    let mut upscale = unsafe { desc.cast::<CreateUpscale>().read() };
    let mut backend = Backend {
        header: Header {
            kind: HOST_BACKEND,
            next: null_mut(),
        },
        device: host.device.as_raw(),
    };
    link(&mut upscale, &mut backend);
    // SAFETY: a PC chain; the title's later descriptions live for the call.
    let code = unsafe { (host.create)(context, &mut upscale.header, memory) };
    if code != OK {
        tracing::error!(code, render = ?upscale.max_render, output = ?upscale.max_output, flags = format_args!("{:#x}", upscale.flags), "FidelityFX: the host refused the title's upscaler");
        return code;
    }
    let mut version = ProviderVersion {
        header: Header {
            kind: GET_PROVIDER_VERSION,
            next: null_mut(),
        },
        id: 0,
        name: null(),
    };
    // SAFETY: a provider query on the context just made.
    unsafe { (host.query)(context, &mut version.header) };
    // SAFETY: a NUL-terminated name the DLL keeps, if any.
    let name = (!version.name.is_null())
        .then(|| unsafe { CStr::from_ptr(version.name) }.to_string_lossy());
    tracing::info!(
        provider = name.as_deref().unwrap_or("?"),
        id = format_args!("{:#x}", version.id),
        render = ?upscale.max_render,
        output = ?upscale.max_output,
        flags = format_args!("{:#x}", upscale.flags),
        "FidelityFX: upscaler context on the host"
    );
    OK
}

extern "C" fn ffxDestroyContext(context: *mut *mut c_void, memory: *const c_void) -> u32 {
    let Some(host) = HOST.get() else {
        return if probing() { probe_destroy(context) } else { NO_PROVIDER };
    };
    // SAFETY: the title passes its context.
    unsafe { (host.destroy)(context, memory) }
}

/// Settings (key-value pairs, debug messages) name nothing console-specific.
extern "C" fn ffxConfigure(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        if !probing() {
            return NO_PROVIDER;
        }
        once!(info, chain = ?chain(desc), "FidelityFX probe: first setting (taken, not kept)");
        return OK;
    };
    // SAFETY: the title passes its context and descriptions.
    unsafe { (host.configure)(context, desc) }
}

extern "C" fn ffxQuery(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return if probing() { probe_query(desc) } else { NO_PROVIDER };
    };
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    // These carry the console device.
    if kind == GET_VERSIONS || kind == MEMORY_USAGE_WITH_DEVICE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX: a query naming a device was refused"
        );
        return PARAMETER;
    }
    // SAFETY: as above.
    unsafe { (host.query)(context, desc) }
}

extern "C" fn ffxDispatch(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return if probing() { probe_dispatch_call(context, desc) } else { NO_PROVIDER };
    };
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    if kind != DISPATCH_UPSCALE {
        once!(
            warn,
            kind = format_args!("{kind:#x}"),
            "FidelityFX: only upscaling runs on the host; a dispatch was refused"
        );
        return UNKNOWN_TYPE;
    }
    // SAFETY: an upscaling, by its type.
    let mut dispatch = unsafe { desc.cast::<DispatchUpscale>().read() };
    let list = dispatch.list.cast::<Object>().cast_const();
    // Alive for the call (the list holds them too).
    let mut textures = Vec::new();
    for r in dispatch
        .resources
        .iter_mut()
        .filter(|r| !r.resource.is_null())
    {
        let wanted = host_state(r.state);
        let texture = wanted.and_then(|w| {
            victory_gpu::external::host_texture(list, r.resource.cast::<Object>(), w)
                .filter(|&(_, state)| state == w)
        });
        let Some((texture, _)) = texture else {
            once!(
                warn,
                state = r.state,
                "FidelityFX: a resource has no host texture in its state; the upscaling did not run"
            );
            return PARAMETER;
        };
        r.resource = texture.as_raw();
        textures.push(texture);
    }
    once!(info, formats = ?textures.iter().map(|t| {
        // SAFETY: a live texture.
        unsafe { t.GetDesc() }.Format.0
    }).collect::<Vec<_>>(), "FidelityFX: first upscaling, host formats of its textures");
    victory_gpu::external::record(list, |host_list| {
        dispatch.list = host_list.as_raw();
        // SAFETY: the PC dispatch on host objects; the context is the host's.
        unsafe { (host.dispatch)(context, &raw mut dispatch.header) }
    })
    .unwrap_or(PARAMETER)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxConfigure),
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxDispatch),
            hle_export!(ffxQuery),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(kind: u64, next: *mut Header) -> Header {
        Header { kind, next }
    }

    /// The title's chain: upscaler, console backend, version.
    #[test]
    fn the_console_backend_becomes_the_hosts() {
        let mut version = header(0x1_000b, null_mut());
        let mut console = Backend {
            header: header(CONSOLE_BACKEND, &raw mut version),
            device: 0x1234 as *mut c_void,
        };
        let mut upscale = CreateUpscale {
            header: header(CREATE_UPSCALE, &raw mut console.header),
            flags: 0x29,
            max_render: [1280, 720],
            max_output: [1920, 1080],
            message: 0,
        };
        let mut backend = Backend {
            header: header(0, null_mut()),
            device: 0x5678 as *mut c_void,
        };
        link(&mut upscale, &mut backend);
        assert_eq!(upscale.header.next, &raw mut backend.header);
        assert_eq!(backend.header.kind, HOST_BACKEND);
        assert_eq!(backend.header.next, &raw mut version);
        assert_eq!(backend.device, 0x5678 as *mut c_void);
        // Without a console backend right after it, ours goes in front.
        let mut upscale = CreateUpscale {
            header: header(CREATE_UPSCALE, &raw mut version),
            ..upscale
        };
        link(&mut upscale, &mut backend);
        assert_eq!(backend.header.next, &raw mut version);
    }

    /// Without the PC build the title's own DLL serves its imports.
    #[test]
    fn without_the_dll_the_titles_own_runs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).err().unwrap().contains(DLL));
        assert!(!serving());
        let symbol = victory_pe::ImportSymbol::Name {
            hint: 0,
            name: "ffxCreateContext".into(),
        };
        let resolver = crate::HleResolver::new(crate::HostPolicy::none());
        assert_eq!(
            resolver.classify("amd_fidelityfx_loader_xbox.dll", &symbol),
            None
        );
    }

    #[test]
    fn the_probes_switch_takes_probe_alone() {
        for off in [None, Some(""), Some("0"), Some("off"), Some(" off ")] {
            assert_eq!(own_of(off), Ok(Own::Off), "{off:?}");
        }
        assert_eq!(own_of(Some("probe")), Ok(Own::Probe));
        assert_eq!(own_of(Some(" probe\n")), Ok(Own::Probe));
        assert_eq!(own_of(Some("metalfx")), Ok(Own::MetalFx));
        assert_eq!(own_of(Some("1")), Err("1".into()));
        assert_eq!(own_of(Some("dlss")), Err("dlss".into()));
    }

    #[test]
    fn the_upscalers_tuning_has_its_defaults_and_bounds() {
        assert_eq!(sharpen_of(None), 0.2);
        assert_eq!(sharpen_of(Some("0")), 0.0);
        assert_eq!(sharpen_of(Some(" 0.5 ")), 0.5);
        assert_eq!(sharpen_of(Some("3")), 1.0);
        assert_eq!(sharpen_of(Some("-1")), 0.0);
        assert_eq!(sharpen_of(Some("nan")), 0.2);
        assert_eq!(sharpen_of(Some("much")), 0.2);
        assert_eq!(jitter_signs_of(None), [1.0, 1.0]);
        assert_eq!(jitter_signs_of(Some("-1,-1")), [-1.0, -1.0]);
        assert_eq!(jitter_signs_of(Some(" 1 , -1 ")), [1.0, -1.0]);
        assert_eq!(jitter_signs_of(Some("-1")), [1.0, 1.0]);
        assert_eq!(jitter_signs_of(Some("inf,1")), [1.0, 1.0]);
    }

    /// The Metal library's constants: the context's flags as its bits, the
    /// dispatch's sizes and values, the values no upscaler can use replaced.
    #[test]
    fn the_metal_upscalers_constants_come_from_the_context_and_the_dispatch() {
        let probe = Probe {
            flags: 0x29,
            max_render: [1280, 720],
            max_output: [1920, 1080],
            number: 3,
            dispatches: AtomicU64::new(0),
        };
        let texture = Resource {
            resource: 0x1000 as *mut c_void,
            description: [1, 10, 1280, 720, 1, 1, 0, 0],
            state: 0x4,
        };
        let none = Resource {
            resource: null_mut(),
            description: [0; 8],
            state: 0,
        };
        let mut rest = [0u32; 18];
        rest[0] = 0.25f32.to_bits();
        rest[1] = (-0.125f32).to_bits();
        rest[2] = 1280.0f32.to_bits();
        rest[4..8].copy_from_slice(&[1280, 720, 1920, 1080]);
        rest[10] = 96.0f32.to_bits();
        rest[11] = f32::NAN.to_bits();
        rest[12] = 1;
        rest[13] = 10000.0f32.to_bits();
        rest[14] = 0.15f32.to_bits();
        rest[15] = 0.66f32.to_bits();
        let mut dispatch = DispatchUpscale {
            header: header(DISPATCH_UPSCALE, null_mut()),
            list: null_mut(),
            resources: [texture, texture, texture, texture, none, none, texture],
            rest,
        };
        let c = metal_constants(&probe, &dispatch, 0.2, [1.0, -1.0]);
        assert_eq!(c[..4], [1280, 720, 1920, 1080]);
        assert_eq!([c[4], c[5]].map(f32::from_bits), [0.25, 0.125]);
        // A scale of 0 is 1.
        assert_eq!([c[6], c[7]].map(f32::from_bits), [1280.0, 1.0]);
        // HDR, depth inverted, exposure by the upscaler (the context's flag), reset.
        assert_eq!(c[8], 1 | 2 | 4 | 8);
        assert_eq!(f32::from_bits(c[9]), 1.0);
        assert_eq!(f32::from_bits(c[10]), 0.2);
        assert_eq!(c[11..16], [3, 1280, 720, 1920, 1080]);
        // The camera's planes, field of view and the frame's time, as given.
        assert_eq!([c[16], c[17], c[18], c[19]].map(f32::from_bits), [10000.0, 0.15, 0.66, 96.0]);

        // Without the context's flag the exposure texture is used, if named.
        let probe = Probe { flags: 0x2, ..probe };
        dispatch.rest[11] = 0.5f32.to_bits();
        dispatch.rest[12] = 0;
        let c = metal_constants(&probe, &dispatch, 0.0, [1.0, 1.0]);
        assert_eq!(c[8], 16);
        assert_eq!(f32::from_bits(c[9]), 0.5);
        dispatch.resources[3] = none;
        assert_eq!(metal_constants(&probe, &dispatch, 0.0, [1.0, 1.0])[8], 4 | 16);
    }

    #[test]
    fn phase_probe_keeps_every_sample_once_and_separates_parity() {
        for n in 1..=64 {
            let mut indices: Vec<_> = (0..n).map(|i| phase_index(i, n, true)).collect();
            indices.sort_unstable();
            assert_eq!(indices, (0..n).collect::<Vec<_>>());
            for i in -n..n {
                assert_eq!(phase_index(i, n, false), i);
                assert_eq!(phase_index(i + n, n, true), phase_index(i, n, true));
            }
        }
        for parity in 0..2 {
            let positive = (parity..18).step_by(2)
                .filter(|i| jitter(phase_index(*i, 18, true), 18)[0] >= 0.0)
                .count();
            assert_eq!(positive, 5 - parity as usize);
        }
    }

    /// 1280x720 into 1920x1080 (the Series S profile): 8 * 1.5^2 phases,
    /// each offset within half a pixel, the sequence repeating.
    #[test]
    fn the_jitter_sequence_is_fsrs() {
        assert_eq!(phase_count(1280, 1920), 18);
        assert_eq!(phase_count(1920, 1920), 8);
        assert_eq!(phase_count(960, 1920), 32);
        assert_eq!(halton(1, 2), 0.5);
        assert_eq!(halton(2, 2), 0.25);
        assert_eq!(halton(3, 2), 0.75);
        assert!((halton(1, 3) - 1.0 / 3.0).abs() < 1e-6);
        assert_eq!(jitter(0, 18), [0.0, halton(1, 3) - 0.5]);
        assert_eq!(jitter(18, 18), jitter(0, 18));
        assert_eq!(jitter(-1, 18), jitter(17, 18));
        for i in 0..18 {
            let [x, y] = jitter(i, 18);
            assert!(x.abs() <= 0.5 && y.abs() <= 0.5, "{i}: {x} {y}");
        }
    }

    /// The probe's calls on a chain as the title passes it: a context is
    /// written and freed, the queries are answered, an upscaling is counted.
    #[test]
    fn the_probe_answers_the_titles_calls() {
        let mut console = Backend {
            header: header(CONSOLE_BACKEND, null_mut()),
            device: 0x1234 as *mut c_void,
        };
        let mut upscale = CreateUpscale {
            header: header(CREATE_UPSCALE, &raw mut console.header),
            flags: 0x29,
            max_render: [1280, 720],
            max_output: [1920, 1080],
            message: 0,
        };
        assert_eq!(chain(&raw const upscale.header), ["0x10000", "0x1000002"]);
        let mut context = null_mut();
        assert_eq!(probe_create(&mut context, &raw mut upscale.header), OK);
        assert!(!context.is_null());
        assert_eq!(probe_create(null_mut(), &raw mut upscale.header), PARAMETER);
        let mut other = header(0x2_0000, null_mut());
        assert_eq!(probe_create(&mut null_mut(), &mut other), NO_PROVIDER);

        let mut count = 0i32;
        let mut phases = PhaseCount {
            header: header(JITTER_PHASE_COUNT, null_mut()),
            render_width: 1280,
            display_width: 1920,
            out: &mut count,
        };
        assert_eq!(probe_query(&raw mut phases.header), OK);
        assert_eq!(count, 18);
        let (mut x, mut y) = (9.0f32, 9.0f32);
        let mut offset = JitterOffset {
            header: header(JITTER_OFFSET, null_mut()),
            index: 3,
            count,
            x: &mut x,
            y: &mut y,
        };
        assert_eq!(probe_query(&raw mut offset.header), OK);
        assert_eq!([x, y], jitter(3, 18));
        let mut used = [7u64; 2];
        let mut memory = MemoryUsage {
            header: header(MEMORY_USAGE, null_mut()),
            out: &mut used,
        };
        assert_eq!(probe_query(&raw mut memory.header), OK);
        assert_eq!(used, [0, 0]);
        let mut versions = header(GET_VERSIONS, null_mut());
        assert_eq!(probe_query(&mut versions), UNKNOWN_TYPE);

        let texture = |format, width, height, state| Resource {
            resource: 0x1000 as *mut c_void,
            description: [1, format, width, height, 1, 1, 0, 0],
            state,
        };
        let none = Resource {
            resource: null_mut(),
            description: [0; 8],
            state: 0,
        };
        let mut rest = [0u32; 18];
        rest[2] = 1280.0f32.to_bits();
        rest[3] = 720.0f32.to_bits();
        rest[4..8].copy_from_slice(&[1280, 720, 1920, 1080]);
        let mut dispatch = DispatchUpscale {
            header: header(DISPATCH_UPSCALE, null_mut()),
            list: 0x2000 as *mut c_void,
            resources: [
                texture(10, 1280, 720, 0x4),
                texture(40, 1280, 720, 0x4),
                texture(34, 1280, 720, 0x4),
                none,
                none,
                none,
                texture(10, 1920, 1080, 0x2),
            ],
            rest,
        };
        let text = asked(&dispatch);
        assert!(text.starts_with("colour: type 1 format 10 1280x720x1 mips 1 flags 0x0 usage 0x0 state 0x4; "), "{text}");
        assert!(text.contains("exposure: none; reactive: none; transparency: none; output: type 1 format 10 1920x1080x1"), "{text}");
        assert!(text.contains("render 1280x720 upscale 1920x1080 motion-vector scale 1280 720 "), "{text}");
        assert_eq!(probe_dispatch_call(&mut context, &raw mut dispatch.header), OK);
        assert_eq!(probe_dispatch_call(&mut context, &raw mut dispatch.header), OK);
        // SAFETY: the context `probe_create` wrote.
        assert_eq!(unsafe { &*context.cast::<Probe>() }.dispatches.load(Ordering::Relaxed), 2);
        assert_eq!(probe_dispatch_call(&mut context, &mut other), UNKNOWN_TYPE);

        assert_eq!(probe_destroy(&mut context), OK);
        assert!(context.is_null());
        assert_eq!(probe_destroy(&mut context), PARAMETER);
    }

    #[test]
    fn resource_states_read_as_the_pc_backend_reads_them() {
        assert_eq!(host_state(0xc), Some(0xc0));
        assert_eq!(host_state(0x2), Some(0x8));
        assert_eq!(host_state(0x200), Some(0x10));
        assert_eq!(host_state(0x14), None);
    }
}
