//! mac: `VICTORY_METAL_SMALL_PASSES=1` (off by default): short passes of the
//! title's that draw one triangle over a whole small target, run as a compute
//! kernel of the bridge's (`Stream::small_pass`). Such a pass between two
//! compute encoders costs the GPU an idle on either side of it; the kernel
//! goes in the encoder that is open.
//!
//! The programs are a list ([`PROGRAMS`]), by the pixel program and the vertex
//! program with it. Two have a kernel: the ones that sum pairs of samples along
//! x and along y at a level they give themselves. The other four are only said.
//! A draw is taken if the kernel gives all of what the pass would
//! (`Recording::small_pass_fits`): one triangle over the whole of one small colour target, no
//! blending, every channel the target keeps written, no depth. Any other goes the usual way and
//! is counted by why.
//!
//! The two measured 240x135 R16F blurs must read a whole, disjoint
//! R16F texture at that exact size. Resampling a bright edge can expose
//! rounding differences between interpolated and computed coordinates.
//! Reject those draws before changing a target, in both comparison halves.
//!
//! What a shader writes is not a target alone any more: a texture made without
//! shader write (`VICTORY_METAL_RT_LAZY_USAGE`) is made again with it, for the
//! rest of the run. With `VICTORY_METAL_AB=small_passes` that holds in both
//! halves, so the halves do not show what it costs: compare whole runs for it.
//!
//! Log mode records eligible passes without replacing them. Both modes
//! report reasons for falling back to the original draw every five seconds.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::root::Visibility;
use victory_shader::native::RootType;

use super::{ClearWhy, Recording, attachment};
use crate::metal::format;
use crate::metal::texture::kind;
use crate::object::This;
use crate::pipeline::metal::MetalPipeline;

/// A program of the list.
struct Program {
    pixel: &'static str,
    vertex: &'static str,
    /// The bridge's kernel for it.
    kernel: Option<u64>,
    /// Where its texture's slot is: the user data word and the bytes from it.
    source: (u32, u32),
}

const fn program(pixel: &'static str, vertex: &'static str, kernel: Option<u64>, source: (u32, u32)) -> Program {
    Program { pixel, vertex, kernel, source }
}

const PROGRAMS: [Program; 6] = [
    program("a5a79f925460d149", "bb17060a3ca7b24d", Some(0), (8, 32)),
    program("b084b0f94910ed53", "bb17060a3ca7b24d", Some(1), (8, 32)),
    program("98bd9f9ae5f9c7e3", "2fa687db9a9f04fd", None, (9, 32)),
    program("5460ce5f3b925eee", "c5310733d58458c8", None, (9, 0)),
    program("dfa53500ff122e4e", "506b9f66f23c9c0a", None, (8, 96)),
    program("488bc9fa457323b5", "296d62427f26f69f", None, (8, 0)),
];

/// A target of this many texels or more is left to its pass.
const LARGE: u64 = 1920 * 1080;
/// What a pipeline of these programs is in the list, from 1; 0: not in it.
pub(crate) fn of(pixel: &str, vertex: &str) -> u8 {
    PROGRAMS.iter().position(|p| p.pixel == pixel && p.vertex == vertex).map_or(0, |at| at as u8 + 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    Log,
    On,
    /// On in every other 64 frames (`VICTORY_METAL_AB=small_passes`).
    Halves,
}

fn mode_of(value: Option<&str>, ab: Option<&str>) -> Mode {
    match (value.map(str::trim), ab.map(str::trim)) {
        (Some("1"), Some("small_passes")) => Mode::Halves,
        (Some("1"), _) => Mode::On,
        (Some("log"), _) => Mode::Log,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let ab = std::env::var("VICTORY_METAL_AB").ok();
        let mode = mode_of(std::env::var("VICTORY_METAL_SMALL_PASSES").ok().as_deref(), ab.as_deref());
        if mode != Mode::Off {
            tracing::info!(?mode, "VICTORY_METAL_SMALL_PASSES: short passes over a whole small target as compute kernels (the \"small passes\" line every 5 s)");
        }
        if !matches!(mode, Mode::Halves) && ab.is_some_and(|ab| ab.trim() == "small_passes") {
            tracing::warn!("VICTORY_METAL_AB=small_passes does nothing: its switch (VICTORY_METAL_SMALL_PASSES=1) is off");
        }
        mode
    })
}

/// Whether draws are looked at here (one load without the switch).
pub(super) fn on() -> bool {
    mode() != Mode::Off
}

const NO_WRITE: &str = "a target no shader can write";
/// The targets that could not be made again with shader write, by
/// [`unwritable_key`]: refused at once from then on.
static UNWRITABLE: Mutex<BTreeSet<(usize, u64, u32, u32)>> = Mutex::new(BTreeSet::new());

fn unwritable_key(t: &crate::metal::texture::MetalTexture) -> (usize, u64, u32, u32) {
    (t.memory, t.format, t.width, t.height)
}

/// Whether the bridge has its kernel: made at the first call.
fn ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(|| {
        let made = crate::metal::metal().is_some_and(|m| m.small_pass_ready());
        if !made {
            tracing::warn!("VICTORY_METAL_SMALL_PASSES: the bridge did not make its kernel: every small pass stays a pass");
        }
        made
    })
}

/// Has the kernel made with the first pipeline of the list's that needs it, by
/// the thread that makes the pipeline: not at its first draw.
pub(crate) fn prepare(small: u8) {
    if on() && small != 0 && PROGRAMS[usize::from(small) - 1].kernel.is_some() {
        ready();
    }
}

/// What a draw is here: no small pass, one left a pass that a kernel could
/// stand for, or a kernel (recorded already).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Small {
    No,
    Pass,
    Kernel,
}

/// What the kernel of a draw is recorded with: the bridge's kernel, the pixel
/// program's place among the stages and its static samplers, the target.
struct Fit {
    heap: u64,
    user: u32,
    which: u64,
    stage: usize,
    samplers: u64,
    resource: This,
    target: crate::metal::stream::Attachment,
    texture: std::sync::Arc<crate::metal::texture::MetalTexture>,
    size: (u32, u32),
    format: u64,
}

/// Keep the title view pinned while the draw's arguments are resolved.
struct Source {
    _pin: crate::descriptor::ViewPin,
    heap: &'static crate::descriptor::metal::MetalHeap,
    slot: u64,
    index: u32,
    key: u64,
    id: u64,
}

impl Source {
    fn settled(&self) -> bool {
        !self.heap.needs_mirror(self.index, self.slot)
            && self.heap.settled_view(self.index, self.key) == Some(self.id)
    }
}

/// What decides whether a kernel gives what the draw would.
#[derive(Clone, Debug)]
struct Asked {
    vertices: u32,
    instances: u32,
    first: u32,
    topology: u32,
    /// The first target's blend word (`crate::metal::blend_word`).
    blend: u64,
    cull: u64,
    fill: u64,
    /// The pipeline tests depth or stencil, or a depth target is bound.
    depth: bool,
    /// The colour targets bound, and whether the first is one of them.
    targets: (usize, bool),
    viewports: Vec<[f32; 6]>,
    scissors: Vec<[u32; 4]>,
}

/// Those of `all` that hold.
fn that_hold(all: &[(bool, &'static str)]) -> Vec<&'static str> {
    all.iter().filter(|(holds, _)| *holds).map(|(_, why)| *why).collect()
}

/// Why the draw stays a pass, by its state alone: every reason.
fn state_refusals(a: &Asked) -> Vec<&'static str> {
    that_hold(&[
        // (D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST.)
        ((a.vertices, a.instances, a.first, a.topology) != (3, 1, 0, 4), "not one triangle"),
        (a.targets != (1, true), "not one colour target"),
        (a.blend & 1 != 0, "blending"),
        (a.depth, "a depth target"),
        (a.cull != 0 || a.fill != 0, "culling or lines"),
    ])
}

/// Whether the blend word leaves out a channel that a target of `format` keeps:
/// the kernel writes them all. (The title's two programs write
/// red, green and blue, into R16F: that is all of it. Into a format with alpha
/// it is not: the pass leaves the alpha that is there.)
fn leaves_channels(blend: u64, format: u64) -> bool {
    let kept = format::channels(format);
    blend >> 27 & kept != kept
}

/// Why the draw stays a pass, by its target's size (of the level drawn to):
/// every reason.
fn area_refusals(a: &Asked, (w, h): (u32, u32)) -> Vec<&'static str> {
    let whole_view = matches!(a.viewports[..], [[x, y, vw, vh, ..]] if (x, y, vw, vh) == (0.0, 0.0, w as f32, h as f32));
    let whole_cut = matches!(a.scissors[..], [[0, 0, sw, sh]] if sw >= w && sh >= h);
    that_hold(&[
        (u64::from(w) * u64::from(h) >= LARGE, "a large target"),
        (!whole_view, "a viewport of a part"),
        (!whole_cut, "a scissor of a part"),
    ])
}

/// Whether the converter reads 2D textures as arrays of one (its own flags, or
/// a mask with bit 9): the kernels read them as they are.
fn arrays() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let flags = std::env::var("VICTORY_METAL_MSC_FLAGS").ok();
        flags.and_then(|v| u64::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok()).is_none_or(|f| f & 0x200 != 0)
    })
}

/// Draws left passes for a set of reasons: in the frames without kernels (half
/// A, `=log`) and in those with them.
type Refused = BTreeMap<(usize, Vec<&'static str>), [u64; 2]>;

static TAKEN: [AtomicU64; PROGRAMS.len()] = [const { AtomicU64::new(0) }; PROGRAMS.len()];
/// The draws of the frames without kernels that nothing known beforehand
/// speaks against.
static FITTING: [AtomicU64; PROGRAMS.len()] = [const { AtomicU64::new(0) }; PROGRAMS.len()];
/// The texels written by kernels.
static TEXELS: AtomicU64 = AtomicU64::new(0);
static REFUSED: Mutex<Refused> = Mutex::new(BTreeMap::new());
/// The title's textures a kernel has written, and those of them made again
/// with shader write for it.
static TARGETS: Mutex<BTreeMap<usize, bool>> = Mutex::new(BTreeMap::new());

fn refuse(at: usize, why: Vec<&'static str>, kernels: bool) {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).entry((at, why)).or_default()[usize::from(kernels)] += 1;
}

fn text(frames: f64, [taken, fitting]: [[u64; PROGRAMS.len()]; 2], texels: u64, refused: &Refused, targets: (usize, usize)) -> String {
    let short = |at: usize| &PROGRAMS[at].pixel[..4];
    let a_frame = |n: u64| n as f64 / frames.max(1.0);
    let list = |said: Vec<String>| if said.is_empty() { "-".to_owned() } else { said.join(", ") };
    let each = |of: [u64; PROGRAMS.len()]| list(of.iter().enumerate().filter(|(_, n)| **n != 0).map(|(at, &n)| format!("{} {:.2}", short(at), a_frame(n))).collect());
    let (kernels, fitting) = (each(taken), each(fitting));
    let passes = list(refused.iter().map(|((at, why), &[a, b])| format!("{} {:.2} + {:.2} ({})", short(*at), a_frame(a), a_frame(b), why.join("; "))).collect());
    format!(
        "small passes a frame (VICTORY_METAL_SMALL_PASSES): as kernels {:.2} [{kernels}], {:.0} texels; passes in the frames without kernels that one fits [{fitting}]; \
         left passes, in the frames without kernels + in those with them [{passes}]; targets so far {}, made again with shader write {}",
        a_frame(taken.iter().sum()),
        a_frame(texels),
        targets.0,
        targets.1,
    )
}

/// The line for every frame summary, over its `frames` frames; `None` without
/// the switch.
pub(crate) fn line(frames: f64) -> Option<String> {
    if !on() {
        return None;
    }
    let refused = std::mem::take(&mut *REFUSED.lock().unwrap_or_else(|e| e.into_inner()));
    let targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    let targets = (targets.len(), targets.values().filter(|again| **again).count());
    let taken = [&TAKEN, &FITTING].map(|of| std::array::from_fn(|i| of[i].swap(0, Ordering::Relaxed)));
    Some(text(frames, taken, TEXELS.swap(0, Ordering::Relaxed), &refused, targets))
}

/// The title uses 32-byte descriptor slots. The bridge then reads three
/// consecutive packed entries (weights, texture, constants). Check the
/// logical heap span as well as the converter's own view limit. This
/// rejects references to pair slots or extra padding in the MSC heap.
fn table_fits(user: u32, start: u64, end: u64, step: u64) -> bool {
    step == 32
        && user.is_multiple_of(32)
        && user.checked_add(64).is_some()
        && u64::from(user) + 96 <= end.saturating_sub(start)
        && (user >> 5) + 3 <= victory_shader::emit::HEAP_VIEWS
}

/// Measured with both converter flags on the direct and kernel paths.
/// Other sizes, formats, levels and array slices stay with the draw.
const TESTED_SIZE: (u32, u32) = (240, 135);

fn tested_texture(t: &crate::metal::texture::MetalTexture) -> bool {
    t.kind == kind::TWO
        && t.format == format::mtl::R16_FLOAT
        && (t.width, t.height) == TESTED_SIZE
        && (t.samples, t.depth_or_layers, t.mips, t.drop) == (1, 1, 1, 0)
        && t.handle != 0
        && t.resource_id != 0
}

/// No reinterpretation, component substitution, minimum LOD, or narrower
/// slice. An all-levels descriptor is still one level on a tested texture.
fn tested_view(desc: Option<[u32; 10]>) -> bool {
    desc.is_none_or(|d| {
        (d[0] == 0 || crate::resource::pc_format(d[0]) == 54)
            && d[1] == 4
            && matches!(d[2], 0 | 0x1688)
            && d[4] == 0
            && matches!(d[5], 0 | 1 | u32::MAX)
            && d[6] == 0
            && d[7] == 0
    })
}

fn distinct(a: This, b: This) -> bool {
    let (Some((lo, hi)), Some((start, end))) = (crate::resource::texture_span(a), crate::resource::texture_span(b)) else {
        return false;
    };
    lo != 0 && start != 0 && lo < hi && start < end && (hi <= start || end <= lo)
}

impl Recording {
    /// Records a direct draw of the title's as a kernel, if it is one of the
    /// list's and the kernel gives what its pass would; else nothing is
    /// recorded, the draw goes the usual way.
    pub(super) fn small_pass(&mut self, vertices: u32, instances: u32, first: u32) -> Small {
        let Some(p) = crate::pipeline::metal_pipeline(self.pipeline as This).filter(|p| p.raster.small != 0) else {
            return Small::No;
        };
        let at = usize::from(p.raster.small) - 1;
        let asked = Asked {
            vertices,
            instances,
            first,
            topology: self.topology,
            blend: p.raster.blend,
            cull: p.raster.cull,
            fill: p.raster.fill,
            depth: p.depth != 0 || self.depth.is_some(),
            targets: (self.colors.iter().flatten().count(), self.colors.first().is_some_and(Option::is_some)),
            viewports: self.viewports.clone(),
            scissors: self.scissors.clone(),
        };
        let kernel = match mode() {
            Mode::Off => return Small::No,
            Mode::Log => false,
            Mode::Halves => crate::frame::half_b(crate::frame::current()),
            Mode::On => true,
        };
        if !kernel {
            return match self.small_pass_fits(p, at, &asked) {
                Ok(_) => {
                    FITTING[at].fetch_add(1, Ordering::Relaxed);
                    Small::Pass
                }
                Err(why) => {
                    refuse(at, why, false);
                    Small::No
                }
            };
        }
        match self.small_pass_as_kernel(p, at, &asked) {
            Ok(texels) => {
                TAKEN[at].fetch_add(1, Ordering::Relaxed);
                TEXELS.fetch_add(texels, Ordering::Relaxed);
                Small::Kernel
            }
            Err(why) => {
                refuse(at, why, true);
                Small::No
            }
        }
    }

    /// Whether a kernel gives what the draw would, as far as is known before
    /// anything is made for it (nothing is changed); else why the draw stays a
    /// pass, every reason (those of a target only where there is one). In both halves the same draws are looked at by this.
    fn small_pass_fits(&self, p: &MetalPipeline, at: usize, asked: &Asked) -> Result<(Fit, Source), Vec<&'static str>> {
        let fit = self.small_pass_target(p, at, asked)?;
        if fit.size != TESTED_SIZE || fit.format != format::mtl::R16_FLOAT
            || (fit.target.level, fit.target.slice) != (0, 0) || !tested_texture(&fit.texture)
        {
            return Err(vec!["outside the verified 240x135 R16F target"]);
        }
        let (start, _, step, heap) = self.heap_spans[0].ok_or_else(|| vec!["no view heap"])?;
        let slot = start.checked_add(u64::from(fit.user))
            .and_then(|root| self.lighting_slot(root, u64::from(PROGRAMS[at].source.1)))
            .ok_or_else(|| vec!["its view table is incomplete"])?;
        // table_fits and lighting_slot established this as a whole, aligned heap slot.
        let index = u32::try_from((slot - start) / step).map_err(|_| vec!["its view table is incomplete"])?;
        let (pin, key) = crate::descriptor::view_and_key(slot).ok_or_else(|| vec!["no live source view"])?;
        let &crate::descriptor::View::Shader(source, desc) = &*pin else {
            return Err(vec!["not a texture SRV"]);
        };
        let source = source as This;
        if source.is_null() || !tested_view(desc) || !distinct(source, fit.resource) {
            return Err(vec!["nonstandard or overlapping source view"]);
        }
        let Some(t) = crate::metal::texture::texture(source).filter(|t| {
            tested_texture(t) && t.handle != fit.texture.handle && t.resource_id != fit.texture.resource_id
        }) else {
            return Err(vec!["outside the verified 240x135 R16F source"]);
        };
        Ok((fit, Source { _pin: pin, heap, slot, index, key, id: t.resource_id }))
    }

    fn small_pass_target(&self, p: &MetalPipeline, at: usize, asked: &Asked) -> Result<Fit, Vec<&'static str>> {
        let which = PROGRAMS[at].kernel.ok_or_else(|| vec!["no kernel for it"])?;
        let stage = p.stages.iter().position(|(_, v)| *v == Visibility::Pixel);
        let samplers = stage.and_then(|stage| p.static_samplers.get(stage).copied()).filter(|&s| s != 0);
        let record = self.colors.first().copied().flatten();
        let target = record.and_then(|r| attachment(&r, false));
        let mut why = state_refusals(asked);
        why.extend(that_hold(&[
            (arrays(), "textures are read as arrays"),
            (!ready(), "the kernel was not made"),
            (stage.is_none(), "no pixel program"),
            (samplers.is_none(), "no static sampler"),
            (target.is_none(), "its target cannot be drawn to"),
        ]));
        if let Some((_, t, size, slices, view_format)) = &target {
            why.extend(area_refusals(asked, *size));
            let unwritable = || UNWRITABLE.lock().unwrap_or_else(|e| e.into_inner()).contains(&unwritable_key(t));
            why.extend(that_hold(&[
                (!matches!(t.kind, kind::TWO | kind::TWO_ARRAY) || *slices != 1 || t.samples > 1 || t.wide_r8(), "not a plain 2D target"),
                (!format::shader_writable(*view_format), "a format no shader writes"),
                (!leaves_channels(asked.blend, *view_format)
                    && !matches!(*view_format, format::mtl::R16_FLOAT | format::mtl::RG11B10_FLOAT | format::mtl::RGBA8_UNORM | format::mtl::RGBA16_FLOAT),
                    "untested format"),
                (leaves_channels(asked.blend, *view_format), "some channels only"),
                (!t.shader_write_possible() || unwritable(), NO_WRITE),
            ]));
        }
        match (stage, samplers, record, target) {
            (Some(stage), Some(samplers), Some(record), Some((target, texture, size, _, format))) if why.is_empty() => {
                let (start, end, step, heap) = self.heap_spans[0].ok_or_else(|| vec!["no view heap"])?;
                let user = self.small_pass_word(p, stage, PROGRAMS[at].source.0).ok_or_else(|| vec!["its user data is not set"])?;
                if heap.handle() == 0 || !table_fits(user, start, end, step) {
                    return Err(vec!["its view table is incomplete"]);
                }
                Ok(Fit { heap: heap.handle(), user, which, stage, samplers, resource: record.resource, target, texture, size, format })
            }
            _ => Err(why),
        }
    }

    /// The kernel in place of the pass: the texels it writes, or why the draw
    /// stays a pass (then nothing of the list's is changed that its pass does
    /// not do too).
    fn small_pass_as_kernel(&mut self, p: &'static MetalPipeline, at: usize, asked: &Asked) -> Result<u64, Vec<&'static str>> {
        // Keep the exact source view alive while resolving the arguments.
        let (fit, source) = self.small_pass_fits(p, at, asked)?;
        self.small_pass_args(p, fit.stage)?;
        // A different generation can name another image of the same size.
        // Never promote the target or consume its clears for a stale or
        // still deferred mirror. The draw will bind its own arguments.
        if !source.settled() {
            self.pending_twin_uses.clear();
            return Err(vec!["source changed or mirror pending"]);
        }
        self.encode_small_pass(fit)
    }

    fn small_pass_args(&mut self, p: &'static MetalPipeline, stage: usize) -> Result<(), Vec<&'static str>> {
        // The pixel stage's arguments are made as for the draw, for what goes with that: the slots its tables
        // read brought up to date, the depth textures and the copies back noted. The kernel takes none of the bytes.
        self.pending_twin_uses.clear();
        let (mut args, mut fixes) = (std::mem::take(&mut self.arg_buf), std::mem::take(&mut self.arg_fixes));
        let made = self.arguments_into(p, stage, false, &mut args, &mut fixes);
        (self.arg_buf, self.arg_fixes) = (args, fixes);
        if !made {
            return Err(vec!["its arguments are not whole"]);
        }
        Ok(())
    }

    fn encode_small_pass(&mut self, fit: Fit) -> Result<u64, Vec<&'static str>> {
        let Fit { heap, user, which, samplers, resource, target: a, texture: t, size, format: view_format, .. } = fit;
        // A target that cannot be made again is not asked again.
        let (was, key) = (t.handle, unwritable_key(&t));
        let t = crate::metal::texture::with_shader_write(t);
        let view = (t.usage & 2 != 0).then(|| t.view((view_format, kind::TWO, u32::from(a.level), 1, u32::from(a.slice), 1, 0))).flatten();
        let Some(view) = view.filter(|v| v.handle != 0) else {
            UNWRITABLE.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
            return Err(vec![NO_WRITE]);
        };
        self.apply_pending_twin_uses();
        // A clear of the target that waits for this pass is of nothing left to see; the others go before it.
        let own = |c: &super::PendingClear| !c.depth && c.a.texture == a.texture && (c.a.level, c.a.slice, c.slice_count) == (a.level, a.slice, 1);
        if let Some(i) = self.pending_clears.iter().position(own) {
            self.pending_clears.remove(i);
        }
        self.flush_pending_clears(ClearWhy::Dispatch);
        self.end_pass();
        // As a pass's target is noted ([`Recording::pass`]).
        t.written.store(crate::frame::current(), Ordering::Relaxed);
        crate::metal::texture::note_target(&t);
        self.note_texback(resource);
        self.current.stream.small_pass(which, heap, samplers, user, view.handle, size);
        let again = t.handle != was;
        *TARGETS.lock().unwrap_or_else(|e| e.into_inner()).entry(resource as usize).or_default() |= again;
        self.current.keep.push(t);
        Ok(u64::from(size.0) * u64::from(size.1))
    }

    /// The pixel program's user data word `index`, if it is one of a table's or
    /// a constant's (not a root view's).
    fn small_pass_word(&self, p: &MetalPipeline, stage: usize, index: u32) -> Option<u32> {
        let translated = p.stages[stage].0.translated()?;
        let data = translated.host.user_data.iter().find(|d| d.index == index)?;
        match (self.roots[0].get(usize::from(data.slot))?, data.root) {
            (super::Root::Table(handle), RootType::Table) => {
                let (start, 0) = self.heap_of(*handle)? else { return None };
                u32::try_from(handle.checked_sub(start)?).ok()
            }
            (super::Root::Constants(words), RootType::Constants) => words.get(data.dword as usize).copied(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resampled_or_reinterpreted_source_does_not_qualify() {
        let plain = [54, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
        assert!(tested_view(None));
        assert!(tested_view(Some(plain)));
        for (at, different) in [(0, 28), (1, 5), (2, 0x1000), (4, 1), (5, 2), (6, 1), (7, 1)] {
            let mut desc = plain;
            desc[at] = different;
            assert!(!tested_view(Some(desc)), "word {at}");
        }
    }

    #[test]
    fn the_kernel_needs_three_aligned_entries_of_one_table() {
        let fits = |user| table_fits(user, 0x1000, 0x1100, 32);
        assert!(fits(0) && fits(5 * 32));
        assert!(!fits(1) && !fits(6 * 32) && !fits(u32::MAX - 31));
        assert!(!table_fits(0, 8, 5, 32));
        assert!(!table_fits(0, 0, 256, 16));
        assert!(!table_fits((victory_shader::emit::HEAP_VIEWS - 2) * 32, 0, u64::MAX, 32));
    }

    #[test]
    fn the_switch_its_log_and_its_halves() {
        for (value, ab, want) in [
            (None, Some("small_passes"), Mode::Off),
            (Some("0"), None, Mode::Off),
            (Some("yes"), None, Mode::Off),
            (Some(" 1 "), None, Mode::On),
            (Some("1"), Some("sync_ahead"), Mode::On),
            (Some("1"), Some(" small_passes "), Mode::Halves),
            (Some("log"), Some("small_passes"), Mode::Log),
        ] {
            assert_eq!(mode_of(value, ab), want, "{value:?} {ab:?}");
        }
    }

    #[test]
    fn a_program_is_known_by_its_pixel_and_its_vertex_program() {
        assert_eq!(of("a5a79f925460d149", "bb17060a3ca7b24d"), 1);
        assert_eq!(of("488bc9fa457323b5", "296d62427f26f69f"), 6);
        assert_eq!(of("a5a79f925460d149", "296d62427f26f69f"), 0, "another triangle: its coordinates are not known");
        assert_eq!(of("", ""), 0);
    }

    #[test]
    fn only_a_whole_plain_small_target_is_taken() {
        let word = |on, mask| crate::metal::blend_word(on, [1, 0, 0], [1, 0, 0], mask);
        let plain = Asked {
            vertices: 3,
            instances: 1,
            first: 0,
            topology: 4,
            blend: word(false, 15),
            cull: 0,
            fill: 0,
            depth: false,
            targets: (1, true),
            viewports: vec![[0.0, 0.0, 240.0, 135.0, 0.0, 1.0]],
            scissors: vec![[0, 0, 16384, 16384]],
        };
        let size = (240, 135);
        assert_eq!((state_refusals(&plain), area_refusals(&plain, size)), (vec![], vec![]));
        let state = |change: &dyn Fn(&mut Asked)| {
            let mut a = plain.clone();
            change(&mut a);
            state_refusals(&a)
        };
        assert_eq!(state(&|a| a.vertices = 6), ["not one triangle"]);
        assert_eq!(state(&|a| a.instances = 2), ["not one triangle"]);
        assert_eq!(state(&|a| a.topology = 5), ["not one triangle"]);
        assert_eq!(state(&|a| a.blend = word(true, 15)), ["blending"]);
        assert_eq!(state(&|a| a.depth = true), ["a depth target"]);
        assert_eq!(state(&|a| a.cull = 2), ["culling or lines"]);
        assert_eq!(state(&|a| a.targets = (2, true)), ["not one colour target"]);
        assert_eq!(state(&|a| a.targets = (1, false)), ["not one colour target"]);
        let area = |change: &dyn Fn(&mut Asked), size| {
            let mut a = plain.clone();
            change(&mut a);
            area_refusals(&a, size)
        };
        assert_eq!(area(&|a| a.viewports[0][2] = 239.0, size), ["a viewport of a part"]);
        assert_eq!(area(&|a| a.viewports[0][1] = 0.5, size), ["a viewport of a part"]);
        assert_eq!(area(&|a| a.viewports.clear(), size), ["a viewport of a part"]);
        assert_eq!(area(&|a| a.viewports.push(a.viewports[0]), size), ["a viewport of a part"]);
        assert_eq!(area(&|a| a.scissors.push(a.scissors[0]), size), ["a scissor of a part"]);
        assert_eq!(area(&|a| a.scissors = vec![[0, 0, 240, 134]], size), ["a scissor of a part"]);
        assert_eq!(area(&|a| a.scissors.clear(), size), ["a scissor of a part"]);
        assert_eq!(area(&|a| a.viewports = vec![[0.0, 0.0, 1920.0, 1080.0, 0.0, 1.0]], (1920, 1080)), ["a large target"]);
    }

    #[test]
    fn the_channels_written_are_all_the_target_keeps() {
        use format::mtl::*;
        // The blend word the log of a run has for a5a7, b084 and dfa5: red, green and blue.
        const RGB: u64 = 0x7000_4002;
        assert_eq!(RGB, crate::metal::blend_word(false, [1, 0, 0], [1, 0, 0], 14));
        for format in [R16_FLOAT, RG16_FLOAT, RG11B10_FLOAT] {
            assert!(!leaves_channels(RGB, format), "{format}");
        }
        for format in [RGB10A2_UNORM, RGBA8_UNORM, RGBA16_FLOAT] {
            assert!(leaves_channels(RGB, format), "{format}: its alpha is kept");
            assert!(!leaves_channels(RGB | 1 << 27, format), "{format}");
        }
        assert!(leaves_channels(RGB & !(8 << 27), R16_FLOAT), "no red");
    }

    /// The kernel recorded in a list, onto the GPU: its target, made without
    /// shader write, is made again with it; the clear of the target that waits
    /// is dropped, another target's goes before the kernel, and so does the
    /// barrier put off behind both; a pass to the target behind the kernel
    /// keeps its texels. A draw that stays a pass changes nothing of the list.
    /// The weights and constants are null, so the kernel writes black.
    ///
    /// Once with a target of RGBA8, and then both programs with the state, the
    /// view, the format and the size that the log of a run has for them
    /// with a described view. RGB10A2 stays a pass when alpha is masked.
    #[test]
    fn a_kernel_goes_behind_what_waits_in_the_list() {
        let all = crate::metal::blend_word(false, [1, 0, 0], [1, 0, 0], 15);
        kernel_in_a_list(0, 28, (64, 64), all, false);
        kernel_in_a_list(0, 54, (240, 135), 0x7000_4002, true);
        kernel_in_a_list(1, 54, (240, 135), 0x7000_4002, true);
    }

    /// `at` of [`PROGRAMS`] into a target of DXGI's `dxgi` with the blend word `blend`; `viewed`: by a described view.
    fn kernel_in_a_list(at: usize, dxgi: u32, size: (u32, u32), blend: u64, viewed: bool) {
        use super::super::{Root, RtvRecord, plan};
        use crate::metal::stream::Kind;
        use victory_shader::HwStage;
        use victory_shader::emit::{HostShader, UserData};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let name = "a_kernel_goes_behind_what_waits_in_the_list";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge (VICTORY_METAL_DLL, WINEDLLPATH)");
            return;
        };
        if arrays() {
            println!("SKIPPED {name}: the converter reads 2D textures as arrays (VICTORY_METAL_MSC_FLAGS=0x487 does not)");
            return;
        }
        const STEP: u64 = 32;
        // SAFETY: a fresh allocation of ours, zeros; kept for the run, as the twin that reads it.
        let records = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(records, 0);
        let twin: &'static crate::descriptor::metal::MetalHeap = Box::leak(Box::new(crate::descriptor::metal::MetalHeap::new(false, 8).expect("a view heap")));
        // The pixel program's word 8 is the first root constant; its static sampler (without a bias) in memory of the test's.
        let host = HostShader {
            stage: HwStage::Ps,
            dxil: Vec::new(),
            user_data: vec![UserData { index: 8, slot: 0, root: RootType::Constants, dword: 0 }],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_srv_bytes: Vec::new(),
            memory: false,
            memory_writes: false,
            view_addresses: false,
            heap: false,
            heap_writes: false,
            view_marks: false,
            host_reads: Default::default(),
        };
        let layout = crate::pipeline::layout::layout(&[(&host, Visibility::Pixel)], true, true);
        let shader = crate::pipeline::Shader::for_test("pixel", crate::pipeline::Translated { host, used: Vec::new(), format: false });
        let table = m.new_buffer(4096).expect("the samplers' table");
        let sampler = m
            .sampler(crate::metal::SamplerArgs { lod_max: u64::from(1000f32.to_bits()), normalized: 1, ..Default::default() })
            .expect("sampler");
        // SAFETY: the buffer's first 24 bytes; the GPU has not seen it.
        unsafe { (table.cpu as *mut [u64; 3]).write([sampler.resource_id, 0, 0]) };
        let p: &'static MetalPipeline = Box::leak(Box::new(MetalPipeline {
            compute: false,
            mesh: false,
            handle: 0,
            threads: [1; 3],
            depth: 0,
            wire: None,
            raster: crate::pipeline::metal::Raster { small: at as u8 + 1, blend, ..Default::default() },
            layout,
            stages: vec![(shader, Visibility::Pixel)],
            plans: plan::unplanned(1),
            geometry: None,
            grid_plain: 0,
            rect_vertex: None,
            barrier_after: false,
            vertex_slots: 0,
            rect_inputs: Vec::new(),
            static_samplers: vec![table.gpu],
        }));
        let (target, other) = (crate::resource::test_target(size.0.into(), size.1, dxgi), crate::resource::test_target(64, 64, 28));
        let record = |resource, dxgi| if viewed { RtvRecord::level(resource, dxgi, 0) } else { RtvRecord::whole(resource) };
        let made = crate::metal::texture::lazily(|| crate::metal::texture::texture(target)).expect("target");
        assert_eq!(made.usage & 2, 0, "{name}: made with shader write");
        let mut r = Recording { past_barrier_test: Some(true), past_pass: Some(true), topology: 4, ..Recording::default() };
        r.heap_spans[0] = Some((records, records + 8 * STEP, STEP, twin));
        r.roots[0] = vec![Root::Constants(vec![32])];
        r.colors = vec![Some(record(target, dxgi))];
        r.clear_target(&RtvRecord::whole(other), [0.0, 0.0, 1.0, 1.0], &[]);
        r.clear_target(&record(target, dxgi), [1.0, 0.0, 0.0, 1.0], &[]);
        r.barrier_recorded(true, true, &[], Vec::new());
        let asked = Asked {
            vertices: 3,
            instances: 1,
            first: 0,
            topology: 4,
            blend,
            cull: 0,
            fill: 0,
            depth: false,
            targets: (1, true),
            viewports: vec![[0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0]],
            scissors: vec![[0, 0, size.0, size.1]],
        };
        for user in [1, 6 * 32, u32::MAX - 31] {
            r.roots[0] = vec![Root::Constants(vec![user])];
            assert_eq!(r.small_pass_as_kernel(p, at, &asked), Err(vec!["its view table is incomplete"]));
            assert_eq!((r.current.stream.kinds().len(), r.pending_clears.len()), (0, 2), "{name}: malformed table");
        }
        r.roots[0] = vec![Root::Constants(vec![32])];
        let refused = [Asked { blend: blend | 1, ..asked.clone() }, Asked { scissors: vec![[0, 0, size.0, size.1 - 1]], ..asked.clone() }];
        for (asked, why) in refused.iter().zip(["blending", "a scissor of a part"]) {
            assert_eq!(r.small_pass_as_kernel(p, at, asked), Err(vec![why]));
            assert_eq!((r.current.stream.kinds().len(), r.pending_clears.len()), (0, 2), "{name}: {why}");
        }
        if viewed {
            // The same words where the target has alpha: it is to stay as it is.
            let with_alpha = crate::resource::test_target(size.0.into(), size.1, 24);
            crate::metal::texture::lazily(|| crate::metal::texture::texture(with_alpha)).expect("target");
            r.colors = vec![Some(record(with_alpha, 24))];
            assert_eq!(r.small_pass_as_kernel(p, at, &asked), Err(vec!["some channels only"]));
            let two = Asked { blend: blend | 1, scissors: Vec::new(), ..asked.clone() };
            assert_eq!(r.small_pass_as_kernel(p, at, &two), Err(vec!["blending", "a scissor of a part", "some channels only"]), "every reason");
            assert_eq!((r.current.stream.kinds().len(), r.pending_clears.len()), (0, 2), "{name}: RGB10A2");
            r.colors = vec![Some(record(target, dxgi))];
        }
        let expected = Ok(u64::from(size.0) * u64::from(size.1));
        if dxgi == 54 {
            let slot = records + 2 * STEP;
            let source = crate::resource::test_target(size.0.into(), size.1, dxgi);
            let smaller = crate::resource::test_target(127, 127, dxgi);
            assert_eq!(r.small_pass_as_kernel(p, at, &asked), Err(vec!["no live source view"]));
            for (input, why) in [(target, "nonstandard or overlapping source view"), (smaller, "outside the verified 240x135 R16F source")] {
                crate::descriptor::create_srv(std::ptr::null(), input, std::ptr::null(), slot);
                assert_eq!(r.small_pass_as_kernel(p, at, &asked), Err(vec![why]));
                assert_eq!((r.current.stream.kinds().len(), r.pending_clears.len()), (0, 2));
                assert_eq!(crate::metal::texture::texture(target).expect("target").handle, made.handle);
            }
            let desc = [54, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
            crate::descriptor::create_srv(std::ptr::null(), source, &desc, slot);
            twin.mirror(2, slot);
            let (_, verified) = r.small_pass_fits(p, at, &asked).expect("source");
            let replaced = crate::resource::test_target(size.0.into(), size.1, dxgi);
            crate::descriptor::create_srv(std::ptr::null(), replaced, &desc, slot);
            // A new title view, but the mirror still points at the old blur.
            assert_eq!(r.small_pass_as_kernel(p, at, &asked), Err(vec!["source changed or mirror pending"]));
            assert_eq!((r.current.stream.kinds().len(), r.pending_clears.len()), (0, 2));
            assert_eq!(crate::metal::texture::texture(target).expect("target").handle, made.handle);
            twin.mirror(2, slot);
            assert!(!verified.settled(), "the former generation no longer qualifies");
            assert_eq!(r.small_pass_as_kernel(p, at, &asked), expected);
        } else {
            // The selector must leave RGBA8 alone. Exercise the raw encoder as
            // well to retain the multichannel clear and ordering readback.
            assert_eq!(r.small_pass_as_kernel(p, at, &asked), Err(vec!["outside the verified 240x135 R16F target"]));
            assert_eq!((r.current.stream.kinds().len(), r.pending_clears.len()), (0, 2));
            let fit = r.small_pass_target(p, at, &asked).expect("plain target");
            r.small_pass_args(p, fit.stage).expect("arguments");
            assert_eq!(r.encode_small_pass(fit), expected);
        }
        assert!(r.pending_clears.is_empty());
        let again = crate::metal::texture::texture(target).expect("target");
        assert!(again.usage & 2 != 0 && again.handle != made.handle, "{name}: not made again with shader write");
        assert!(r.pass());
        r.end_pass();
        let letters: String = r
            .current
            .stream
            .kinds()
            .iter()
            .filter_map(|&k| [(Kind::Pass, 'P'), (Kind::EndPass, 'E'), (Kind::Barrier, 'B'), (Kind::SmallPass, 'K')].iter().find(|(kind, _)| *kind as u64 == k).map(|(_, l)| *l))
            .collect();
        assert_eq!(letters, "PEBKPE", "{name}: the other target's clear, the barrier, the kernel, the pass");
        let passes = r.current.stream.operands(Kind::Pass);
        let other_texture = crate::metal::texture::texture(other).expect("target").handle;
        assert_eq!((passes[0][0], passes[1][0]), (other_texture, again.handle), "{name}: the passes' targets");
        assert_eq!(r.current.stream.operands(Kind::SmallPass)[0][0], at as u64, "{name}: along x or along y");
        r.current.stream.barrier();
        let out = [(); 2].map(|_| m.new_buffer(1 << 17).expect("readback"));
        let (black, blue) = if dxgi == 28 { (&[0u8, 0, 0, 255][..], [0u8, 0, 255, 255]) } else { (&[0u8, 0][..], [0, 0, 255, 255]) };
        let read = [(again.handle, size, black), (other_texture, (64, 64), &blue[..])];
        for ((texture, (w, h), texel), out) in read.iter().zip(&out) {
            let row = (u64::from(*w) * texel.len() as u64).next_multiple_of(256);
            r.current.stream.download(*texture, 0, 0, [0, 0, 0], [*w, *h, 1], out.handle, 0, row, row * u64::from(*h));
        }
        let serial = m.submit(&mut r.current.stream).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "{name}: the GPU did not finish");
        assert_eq!(m.errors(), 0, "{name}: GPU errors");
        for ((_, (w, h), texel), out) in read.iter().zip(&out) {
            let bytes = *w as usize * texel.len();
            let row = bytes.next_multiple_of(256);
            // SAFETY: the GPU finished; `h` rows of `row` bytes, 68 KiB at most.
            let px = unsafe { std::slice::from_raw_parts(out.cpu as *const u8, row * *h as usize) };
            assert!(px.chunks(row).all(|line| line[..bytes].chunks_exact(texel.len()).all(|p| p == *texel)), "{name}: {:?} for {texel:?}", &px[..4]);
        }
        for h in out.iter().map(|b| b.handle).chain([table.handle, sampler.handle]) {
            m.release(h);
        }
    }

    #[test]
    fn the_line_says_what_was_taken_and_why_the_rest_was_not() {
        let refused = BTreeMap::from([((4, vec!["no kernel for it"]), [3, 4]), ((0, vec!["blending", "a depth target"]), [2, 0])]);
        let said = text(2.0, [[4, 4, 0, 0, 0, 0], [2, 0, 0, 0, 0, 0]], 8 * 240 * 135, &refused, (2, 1));
        assert!(said.contains("as kernels 4.00 [a5a7 2.00, b084 2.00], 129600 texels"), "{said}");
        assert!(said.contains("that one fits [a5a7 1.00]; left passes"), "{said}");
        assert!(said.contains("[a5a7 1.00 + 0.00 (blending; a depth target), dfa5 1.50 + 2.00 (no kernel for it)]; targets so far 2, made again with shader write 1"), "{said}");
        assert!(text(0.0, [[0; 6]; 2], 0, &BTreeMap::new(), (0, 0)).contains("as kernels 0.00 [-]"));
    }
}
