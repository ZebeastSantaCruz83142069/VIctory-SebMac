//! mac: `VICTORY_WIRE_OVERLAY=1` (off by default): overhead wires drawn again at the output's size and put over the
//! picture behind the temporal upscale. From WinMac (GPL-3.0-or-later, which names earlier GPL-3.0-or-later projects as
//! its source): 0e60f97, d58509e1, 07e5f471 and 219b658d (by sahib453), 624fbad2, 165692b1 and af8e61b8 (by 2vv22mchg6-star),
//! fitted to this bridge.
//!
//! The title draws power lines and similar thin geometry with conservative rasterization, which lights
//! every pixel a triangle touches. Apple GPUs have none, so at the render size a wire thinner than a
//! pixel loses most of its pixels, and the upscaler is left with a thin, broken line (strokes in the sky
//! along the wires).
//!
//! Such draws (opaque scene geometry with conservative rasterization: `pipeline::metal::scene_wire`) are kept until
//! their render pass ends ([`Capture`]): the title's vertex or mesh program and its arguments, with the library's
//! coverage fragment program in place of the title's. Right behind that pass, in the same list, they are drawn
//! ([`cover`]) into two targets of the upscaler's output size: how much of a sample the wire covers (`R16Float`) and the
//! nearest wire's depth (`R32Float`). Not later: a kept draw names title memory and descriptors, which the title may fill
//! with something else once its own pass is done (WinMac drew them behind the upscale at first, as we did, and got large
//! dark shapes in wrong places).
//!
//! WinMac draws each wire nine times, a ninth of the weight at nine places of the pixel. Here the targets have
//! [`SAMPLES`] samples a pixel, at four heights and four sides of it, and a wire is drawn once: the mesh programs run
//! once too, and they are what the draws cost. `VICTORY_WIRE_OVERLAY_SAMPLES=8` or `16` draws them twice or four times,
//! between those places.
//!
//! The draws' arguments carry the upscaler's jitter, which the title only tells with the upscale, later in the frame.
//! Taken out of the finished coverage, by a shift between pixels, it makes a wire sharp in one frame and smeared over two
//! pixels in another. So the draws are moved against the frame's jitter: the one its upscale was recorded with, or before
//! that the one expected, as they repeat ([`Upscales`]). The title records a frame on several threads, its upscale at times
//! before its wires, so which upscale comes next is only sure at the submission: draws moved by another jitter are put
//! right there ([`submitted`]).
//!
//! Behind each upscale stands a command (`K_WIRE_RESOLVE`, tools/macos/metal-bridge.sh) that takes out what jitter is
//! left, drops what is behind the scene depth and darkens the output toward the wire colour by the rest, in a tone-mapped
//! space, so a sub-pixel wire against bright sky stays a smooth line once the title tone-maps. Which pass is a frame's
//! first, and so clears the targets, and whether there is anything to put over the output, the bridge knows as it
//! encodes, in the order the GPU runs the commands: lists may be recorded side by side.
//!
//! The title's own wires, broken lines the upscaler makes dark beads of that trail as the camera moves, are then left out
//! of the scene. A draw leaves it only when all that shows it otherwise is there: its pipeline into the targets, the
//! targets, the bridge's kernels, and an upscale of that very view in the last frames. Else it stays as the title has it.
//!
//! Switches (read once):
//! - `VICTORY_WIRE_OVERLAY=1`: on.
//! - `VICTORY_WIRE_OVERLAY_ONCE=0`: the title's own wires stay in the scene as well.
//! - `VICTORY_WIRE_OVERLAY_SAMPLES=4|8|16`: places of a pixel looked at, four a draw (4).
//! - `VICTORY_WIRE_OVERLAY_STEADY=0`: draws the wires with the jitter in them and shifts the coverage by all of it.
//! - `VICTORY_WIRE_OVERLAY_OPACITY`: how strongly the title's own opacity of a wire counts (4: a wire it draws in a
//!   quarter of its pixels or more is drawn in full, one it fades out is not drawn; 0: not at all).
//! - `VICTORY_WIRE_OVERLAY_DARK`: a wire is at most this part as bright as what is behind it (0.2; 0: the colour alone,
//!   which is no darker than a sky at dawn or by night).
//! - `VICTORY_WIRE_OVERLAY_COLOR=r,g,b` (or one value): linear colour wires darken toward (0.05).
//! - `VICTORY_WIRE_OVERLAY_GAIN`: coverage multiplier (0.85).
//! - `VICTORY_WIRE_OVERLAY_BIAS`: relative depth tolerance (0.01).
//! - `VICTORY_WIRE_OVERLAY_FADE=<metres>`: fades wires out toward this distance (250, and 140 with `_ONCE=0`; 0: none;
//!   reversed depth only).
//! - `VICTORY_WIRE_OVERLAY_JITTER=1|-1|0`: takes the upscaler's jitter out (1), adds it (-1) or leaves it (0).
//!
//! A line after the frame summary counts the pipelines taken for wires and the draws; the bridge says every 600 upscales
//! how many of them had their jitter foretold. The former also counts the pictures whose wires were moved by another
//! jitter than their upscale's: those alone are still shifted between pixels, a frame of smeared wires each.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::format::mtl;
use super::stream::{Attachment, RenderStage, Stream, WireMark, WireResolve};
use super::{Handle, Object, TextureArgs};
use crate::pipeline::metal::Raster;

/// The samples a pixel of the targets has: Metal's usual places for four are at four heights and four sides of it.
pub(crate) const SAMPLES: u32 = 4;

pub(crate) struct Config {
    on: bool,
    color: [f32; 3],
    gain: f32,
    bias: f32,
    fade: f32,
    jitter: f32,
    opacity: f32,
    dark: f32,
    steady: bool,
    once: bool,
    /// Where each draw of a wire is, in output pixels from its place.
    places: Vec<f32>,
}

/// The switches' values, `of` giving one by its name without `VICTORY_WIRE_OVERLAY`.
fn config_of(of: impl Fn(&str) -> Option<String>) -> Config {
    let number = |name: &str| of(name).and_then(|v| v.trim().parse::<f32>().ok()).filter(|f| f.is_finite());
    let unless_0 = |name: &str| of(name).is_none_or(|v| v.trim() != "0");
    let color = of("_COLOR").and_then(|v| {
        let parts: Vec<f32> = v.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|x| x.is_finite())).collect::<Option<_>>()?;
        match parts.as_slice() {
            [g] => Some([*g; 3]),
            [r, g, b] => Some([*r, *g, *b]),
            _ => None,
        }
    });
    let once = unless_0("_ONCE");
    Config {
        on: of("").is_some_and(|v| v.trim() == "1"),
        color: color.map_or([0.05; 3], |c| c.map(|x| x.max(0.0))),
        gain: number("_GAIN").map_or(0.85, |g| g.max(0.0)),
        bias: number("_BIAS").map_or(0.01, |b| b.clamp(0.0, 1.0)),
        fade: number("_FADE").map_or(if once { 250.0 } else { 140.0 }, |f| f.max(0.0)),
        jitter: number("_JITTER").map_or(1.0, |j| j.clamp(-1.0, 1.0)),
        opacity: number("_OPACITY").map_or(4.0, |o| o.max(0.0)),
        dark: number("_DARK").map_or(0.2, |d| d.clamp(0.0, 1.0)),
        steady: unless_0("_STEADY"),
        once,
        places: places(number("_SAMPLES").unwrap_or(0.0) as u32),
    }
}

pub(crate) fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let c = config_of(|name| std::env::var(format!("VICTORY_WIRE_OVERLAY{name}")).ok());
        if c.on {
            tracing::info!(
                color = ?c.color,
                draws = c.places.len() as u64,
                samples = c.places.len() as u64 * u64::from(SAMPLES),
                gain = c.gain,
                bias = c.bias,
                fade = c.fade,
                jitter = c.jitter,
                opacity = c.opacity,
                dark = c.dark,
                steady = c.steady,
                once = c.once,
                "VICTORY_WIRE_OVERLAY=1: wires drawn at the output's size and put over the upscaled picture (the \"wire overlay\" line counts them)"
            );
        }
        c
    })
}

/// How far right and down of its place, in output pixels, each draw of a wire is, for so many samples in all. A pixel's
/// four are a quarter apart in height, so the draws are that quarter's parts apart, about its middle.
fn places(samples: u32) -> Vec<f32> {
    let draws = match samples {
        0..=4 => 1,
        5..=8 => 2,
        _ => 4,
    };
    (0..draws).map(|i| (2 * i + 1) as f32 / (8 * draws) as f32 - 0.125).collect()
}

/// Whether `VICTORY_WIRE_OVERLAY` is on for this run.
pub(crate) fn on() -> bool {
    config().on
}

/// Whether the title's own draw of a wire kept is left out of the scene (`VICTORY_WIRE_OVERLAY_ONCE`).
pub(crate) fn once() -> bool {
    config().once
}

/// The view the last upscale took in and what it made of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub(crate) input: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) reversed: bool,
    pub(crate) near: f32,
}

impl View {
    pub(crate) fn from_upscale(c: &[u32; 20]) -> Self {
        let reversed = c[8] & 2 != 0;
        let [first, second] = [c[16], c[17]].map(f32::from_bits);
        // FidelityFX forwards the camera planes as supplied. Reversed depth
        // can put the far plane first. The fragment fade uses near / z, so
        // using that far distance would erase even wires beside the camera.
        let near = if !reversed {
            first
        } else if first.is_nan() || second.is_nan() {
            f32::NAN // Reject this view in over(), leaving the scene draw intact.
        } else if second.is_finite() && second > 0.0 && (first == 0.0 || second < first) {
            second
        } else {
            first
        };
        Self { input: [c[0], c[1]], output: [c[2], c[3]], reversed, near }
    }
}

/// A wire's draw kept until its render pass ends.
pub(crate) struct Capture {
    /// The view it was taken for ([`takes`]).
    pub(crate) view: View,
    /// The pipeline's variant with the coverage fragment program.
    pub(crate) pipeline: Handle,
    pub(crate) raster: Raster,
    pub(crate) viewports: Vec<[f32; 6]>,
    /// The title's non-fragment arguments and the draw.
    pub(crate) stream: Stream,
}

/// The most draws kept in one render pass; those past it stay in the scene.
const MOST: usize = 8192;

/// An upscale can be recorded before this frame's first wire. Creating
/// targets at that draw cannot insert a resolve into an earlier recording.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WireView {
    Prepare(View),
    Ready(View),
}

impl WireView {
    /// Only one matching draw needs to allocate the pair. Until a later
    /// upscale records its resolve, every draw stays in the scene.
    fn candidate(last: &mut Option<Self>, matches_view: impl FnOnce(&View) -> bool) -> Option<Self> {
        let state = (*last)?;
        let (Self::Prepare(view) | Self::Ready(view)) = state;
        if !matches_view(&view) {
            return None;
        }
        if matches!(state, Self::Prepare(_)) {
            *last = None;
        }
        Some(state)
    }
}

/// The last upscale's view and whether it has recorded a resolve.
static LAST: Mutex<Option<WireView>> = Mutex::new(None);
static AGE: AtomicU32 = AtomicU32::new(u32::MAX);
/// The presents so far.
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// Draws of wire pipelines: kept, of them indirect ones, not kept (another view, or no upscale to go over), and the
/// passes those kept were drawn in: since the last line.
static KEPT: AtomicU64 = AtomicU64::new(0);
static INDIRECT: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
static PASSES: AtomicU64 = AtomicU64::new(0);

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// At a present.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
    AGE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |a| Some(a.saturating_add(1))).ok();
}

/// The view a wire's draw at `viewports` in a render pass of `layers` layers goes over: an upscale of
/// it stood in the last frames, and the targets are made. `None`: the draw stays as the title has it. Counted.
pub(crate) fn takes(viewports: &[[f32; 6]], scissors: &[[u32; 4]], layers: u32, wires: &[Capture], indirect: bool) -> Option<View> {
    let candidate = WireView::candidate(&mut lock(&LAST), |v| {
        AGE.load(Ordering::Relaxed) <= 1
            && wires.len() < MOST
            && layers == 1
            && of_the_view(viewports, v.input)
            && whole_scissor(scissors, v.input)
            // A size or projection change recorded on another thread cannot
            // make us drop a draw from both the scene and the overlay.
            && wires.first().is_none_or(|first| first.view == *v)
    });
    // The LAST lock is released before touching TARGETS or creating textures.
    let view = match candidate {
        Some(WireView::Ready(v)) => Some(v),
        Some(WireView::Prepare(v)) => {
            let _ = targets(v.output);
            None
        }
        None => None,
    };
    match view {
        Some(_) => {
            KEPT.fetch_add(1, Ordering::Relaxed);
            INDIRECT.fetch_add(u64::from(indirect), Ordering::Relaxed);
        }
        None => {
            LEFT.fetch_add(1, Ordering::Relaxed);
        }
    }
    view
}

/// Whether the viewport is the upscale's whole input, at the corner of its targets (from the top, or turned over from the
/// bottom). What makes a wire's draw is its pipeline, whatever pass it is in: one of a reflection or a probe of the
/// surroundings would land on the screen where no wire is.
fn of_the_view(viewports: &[[f32; 6]], input: [u32; 2]) -> bool {
    let [w, h] = input.map(|n| n as f32);
    let near = |a: f32, b: f32| (a - b).abs() < 0.5;
    matches!(viewports, [v] if v.iter().all(|n| n.is_finite())
        && near(v[0], 0.0) && near(v[2], w)
        && ((near(v[1], 0.0) && near(v[3], h)) || (near(v[1], h) && near(v[3], -h))))
}

/// Replay uses a full output scissor. A clipped or multi-viewport draw
/// must keep the original scissor in its scene pass.
fn whole_scissor(scissors: &[[u32; 4]], [w, h]: [u32; 2]) -> bool {
    scissors.is_empty() || matches!(scissors, [[0, 0, sw, sh]] if *sw >= w && *sh >= h)
}

// Recorded and queued lists can still name these handles. Keep up to two
// complete sets for the whole run, reusing them across output-size changes.
// A third size retains its ordinary scene draw without an extra allocation.
type Targets = ([u32; 2], Object, Object);
static TARGETS: Mutex<Vec<Targets>> = Mutex::new(Vec::new());

/// The coverage and the wires' depth for an output's size, made when first asked for ([`takes`]: before a draw leaves
/// the scene).
fn targets(size: [u32; 2]) -> Option<(Object, Object)> {
    let mut t = lock(&TARGETS);
    if let Some(&(_, cover, depth)) = t.iter().find(|q| q.0 == size) {
        return Some((cover, depth));
    }
    if t.len() >= 2 {
        return None;
    }
    let m = super::metal()?;
    let made = m.texture(target(mtl::R16_FLOAT, size)).and_then(|c| match m.texture(target(mtl::R32_FLOAT, size)) {
        Some(d) => Some((c, d)),
        None => {
            m.release(c.handle);
            None
        }
    });
    let Some((cover, depth)) = made else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(?size, "VICTORY_WIRE_OVERLAY: no textures for the wires: they stay in the scene");
        }
        return None;
    };
    t.push((size, cover, depth));
    Some((cover, depth))
}

/// One of the two targets.
pub(crate) fn target(format: u64, [w, h]: [u32; 2]) -> TextureArgs {
    TextureArgs {
        kind: 4, // MTLTextureType2DMultisample
        format,
        width: u64::from(w),
        height: u64::from(h),
        depth: 1,
        layers: 1,
        levels: 1,
        samples: u64::from(SAMPLES),
        usage: 1 | 4, // shader read, render target
        storage: 2,   // private
        ..Default::default()
    }
}

/// The upscales' jitters in the order they were recorded, the last [`Jitters::KEPT`]. They repeat (the title's after 16
/// frames, by WinMac's log), so the next one is known before the title tells it.
struct Jitters(Vec<[f32; 2]>);

impl Jitters {
    const KEPT: usize = 160;

    fn push(&mut self, j: [f32; 2]) {
        if self.0.len() == Self::KEPT {
            self.0.remove(0);
        }
        self.0.push(j);
    }

    /// The jitter after the last one: the shortest period that held for its own length, and at least eight frames, goes on.
    /// Where none did (the sequence was broken off and began at another place): what came after the last one before.
    fn next(&self) -> Option<[f32; 2]> {
        let (j, n) = (&self.0, self.0.len());
        let period = (1..=n / 2).find(|&p| n >= p + p.max(8) && (n - p.max(8)..n).all(|i| same(j[i], j[i - p])));
        period.map(|p| j[n - p]).or_else(|| (1..n).rev().find(|&i| same(j[i - 1], j[n - 1])).map(|i| j[i]))
    }
}

fn same(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4
}

/// The upscales recorded and how many of them went to the GPU. They go in the order they are recorded in, but the frame's
/// wires, recorded on another thread, may come before their upscale or after it.
struct Upscales {
    jitters: Jitters,
    /// The number of the last one recorded (the first is 1), and of the last one submitted.
    recorded: u64,
    submitted: u64,
    /// The jitter the frame's first pass of wires went to the GPU with (`None` in it: none was known), and the presents
    /// before that: its later passes go with the same, as they are added to one coverage.
    frame: Option<(Option<[f32; 2]>, u64)>,
    counts: Counts,
}

/// Since the last line: pictures with wires, of them those whose first pass went to the GPU before their upscale was
/// recorded, those whose wires were moved by another jitter than theirs, and the passes put right at the submission.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Counts {
    pictures: u64,
    early: u64,
    wrong: u64,
    put_right: u64,
}

impl Upscales {
    const fn new() -> Self {
        Self { jitters: Jitters(Vec::new()), recorded: 0, submitted: 0, frame: None, counts: Counts { pictures: 0, early: 0, wrong: 0, put_right: 0 } }
    }

    /// An upscale of `jitter` is recorded; its number.
    fn record(&mut self, jitter: [f32; 2]) -> u64 {
        self.jitters.push(jitter);
        self.recorded += 1;
        self.recorded
    }

    /// The jitter of the next upscale to be submitted: its own if it is recorded, else the one expected.
    fn coming(&self) -> Option<[f32; 2]> {
        match usize::try_from(self.recorded.checked_sub(self.submitted)?).ok()? {
            0 => self.jitters.next(),
            n => self.jitters.0.len().checked_sub(n).map(|at| self.jitters.0[at]),
        }
    }

    /// A list with `marks` goes to the GPU after `presents` presents: which of its passes of wires are to be moved
    /// otherwise than they were recorded, and by how much.
    fn submit(&mut self, marks: &[WireMark], presents: u64, cfg: &Config) -> Vec<(usize, [f32; 2])> {
        let mut to = Vec::new();
        for (i, mark) in marks.iter().enumerate() {
            match mark {
                WireMark::Pass { view, moved, .. } => {
                    // The bridge starts new coverage on each present, even if an
                    // earlier upscale was cancelled or the scene changed.
                    let settled = self.frame.filter(|f| f.1 == presents);
                    let (jitter, _) = settled.unwrap_or_else(|| {
                        self.counts.early += u64::from(self.recorded == self.submitted);
                        (self.coming().filter(|_| cfg.steady), presents)
                    });
                    self.frame = settled.or(Some((jitter, presents)));
                    let now = jitter.map_or([0.0; 2], |j| in_the_output(j, view, cfg));
                    if now != *moved {
                        self.counts.put_right += 1;
                        to.push((i, now));
                    }
                }
                // A rejected jitter closes this view without entering the predictor.
                WireMark::Upscale { number: 0, .. } => self.frame = None,
                &WireMark::Upscale { number, jitter } => {
                    self.submitted = self.submitted.max(number);
                    if let Some((with, _)) = self.frame.take().filter(|f| f.1 == presents) {
                        self.counts.pictures += 1;
                        self.counts.wrong += u64::from(!with.is_some_and(|w| same(w, jitter)));
                    }
                }
            }
        }
        to
    }
}

static UPSCALES: Mutex<Upscales> = Mutex::new(Upscales::new());

/// `s` goes to the GPU, behind all that went before it: which of its passes of wires are to be moved otherwise than they
/// were recorded, and by how much ([`Stream::move_wires`]).
pub(crate) fn submitted(s: &Stream) -> Vec<(usize, [f32; 2])> {
    let marks = s.wire_marks();
    if marks.is_empty() {
        return Vec::new();
    }
    lock(&UPSCALES).submit(marks, PRESENTS.load(Ordering::Relaxed), config())
}

/// The jitter `j` (input pixels) in output pixels, as `VICTORY_WIRE_OVERLAY_JITTER` has it.
fn in_the_output(j: [f32; 2], v: &View, cfg: &Config) -> [f32; 2] {
    std::array::from_fn(|k| cfg.jitter * j[k] * v.output[k] as f32 / v.input[k].max(1) as f32)
}

fn put_f32(b: &mut [u8], at: usize, v: f32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// The coverage fragment program's arguments (`struct WireArgs` in the bridge): the near plane, the fade, a draw's
/// weight, the title's opacity's, the flags (1: reversed depth).
fn fragment_args(v: &View, cfg: &Config) -> [u8; 32] {
    let mut a = [0u8; 32];
    put_f32(&mut a, 0, v.near);
    put_f32(&mut a, 4, if v.reversed && v.near > 0.0 { cfg.fade } else { 0.0 });
    put_f32(&mut a, 8, 1.0 / cfg.places.len() as f32);
    put_f32(&mut a, 12, cfg.opacity);
    a[16..20].copy_from_slice(&u32::from(v.reversed).to_le_bytes());
    a
}

/// Draws the wires of the render pass that just ended into the targets, on the same stream.
pub(crate) fn cover(s: &mut Stream, wires: &[Capture]) {
    let Some(first) = wires.first() else { return };
    let Some((cover, depth)) = targets(first.view.output) else { return };
    let cfg = config();
    // (Put right at the submission where the upscale turns out to be another.)
    let foretold = lock(&UPSCALES).coming().filter(|_| cfg.steady);
    let moved = foretold.map_or([0.0; 2], |j| in_the_output(j, &first.view, cfg));
    record(s, [cover.handle, depth.handle], &first.view, moved, wires, cfg);
    PASSES.fetch_add(1, Ordering::Relaxed);
}

/// [`cover`] into `on` (the coverage and the wires' depth), the draws moved by `moved` output pixels against the jitter.
pub(crate) fn record(s: &mut Stream, on: [Handle; 2], view: &View, moved: [f32; 2], wires: &[Capture], cfg: &Config) {
    let [ow, oh] = view.output;
    let scale: [f32; 2] = std::array::from_fn(|k| view.output[k] as f32 / view.input[k].max(1) as f32);
    let args = fragment_args(view, cfg);
    // (Cleared where they are the frame's first: the bridge knows, `pass_of_wires`.)
    let on = on.map(|texture| (Attachment { texture, load: 1, ..Default::default() }, [0.0; 4]));
    s.barrier();
    s.pass(&on, None, None, (ow, oh), SAMPLES, 1);
    s.pass_of_wires(*view, moved);
    let mut current = None;
    let mut vps = Vec::with_capacity(1);
    // (All of one pass are of one view, but for an upscale of another size recorded beside it.)
    for w in wires.iter().filter(|w| w.view == *view) {
        if current != Some(w.pipeline) {
            s.render_pipeline(w.pipeline, 0);
            s.args(RenderStage::Fragment, (0, 0), &args);
            s.scissors(&[[0, 0, ow, oh]]);
            current = Some(w.pipeline);
        }
        let r = w.raster;
        s.raster(r.cull, r.winding, r.fill, [0.0; 3], r.clip);
        for &at in &cfg.places {
            vps.clear();
            vps.extend(w.viewports.iter().map(|v| {
                [v[0] * scale[0] + at - moved[0], v[1] * scale[1] + at - moved[1], v[2] * scale[0], v[3] * scale[1], v[4], v[5]]
            }));
            s.wire_viewports(&vps);
            s.append(&w.stream);
        }
    }
    s.end_pass();
}

/// An upscale as the title asked for it: the view, its jitter (input pixels) and the scene depth's resource id (0: none
/// a program can read).
#[derive(Clone, Copy)]
pub(crate) struct Upscale {
    pub(crate) view: View,
    pub(crate) jitter: [f32; 2],
    pub(crate) depth_resource_id: u64,
}

/// Leave draws in the scene until another usable upscale supplies its view.
pub(crate) fn missing_upscale() {
    *lock(&LAST) = None;
}

/// Behind an upscale just recorded on `s` into `dst` of `format` (`readable`: a program may read and write it): this
/// frame's wires over it, if there are any when it is encoded.
pub(crate) fn over(s: &mut Stream, dst: Handle, format: u64, readable: bool, u: &Upscale) {
    if !on() {
        return;
    }
    let finite = u.jitter.iter().all(|v| v.is_finite()) && u.view.near.is_finite();
    if finite {
        let number = lock(&UPSCALES).record(u.jitter);
        s.upscale_of_wires(number, u.jitter);
    } else {
        // Real upscale numbers start at one. Also end the jitter association
        // on the CPU when the bridge discards this view's coverage.
        s.upscale_of_wires(0, [0.0; 2]);
    }
    // (The formats the bridge's kernels write; with another one, or without them, the wires must stay in the scene. They
    // are made at the first upscale, not at the first wire.)
    static KERNELS: OnceLock<bool> = OnceLock::new();
    let fits = finite
        && readable
        && dst != 0
        && u.depth_resource_id != 0
        && !u.view.input.contains(&0)
        && !u.view.output.contains(&0)
        && matches!(format, mtl::RGBA16_FLOAT | mtl::RGBA32_FLOAT | mtl::R32_UINT)
        && *KERNELS.get_or_init(|| super::metal().is_some_and(|m| m.wires_ready()));
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        if fits {
            tracing::info!(view = ?u.view, "VICTORY_WIRE_OVERLAY: the first upscale the wires can go over");
        } else {
            tracing::warn!(format, readable, depth = u.depth_resource_id != 0, kernels = ?KERNELS.get(), "VICTORY_WIRE_OVERLAY: the wires cannot go over the upscale's output: they stay in the scene");
        }
    }
    // Publish a suppressible view only after recording its resolve. The
    // targets are retained for the run, so a ready pair stays available.
    let from = if fits {
        lock(&TARGETS).iter().find(|t| t.0 == u.view.output).map(|(_, cover, depth)| [cover.handle, depth.handle])
    } else {
        None
    };
    let state = finish_upscale(s, from, fits.then_some(dst), u, config());
    *lock(&LAST) = state;
    if state.is_some() {
        AGE.store(0, Ordering::Relaxed);
    }
}

/// Multiple upscales can precede one present. Each consumes the coverage
/// before it, including a view with no suitable output or no targets yet.
fn finish_upscale(s: &mut Stream, from: Option<[Handle; 2]>, dst: Option<Handle>, u: &Upscale, cfg: &Config) -> Option<WireView> {
    if let (Some(from), Some(dst)) = (from, dst) {
        resolve(s, from, dst, u, cfg);
        return Some(WireView::Ready(u.view));
    }
    // The bridge clears its two handles before testing for a destination.
    // This marker has no pointers, barriers or work for a GPU encoder.
    s.wire_resolve(&WireResolve {
        coverage: 0,
        wire_depth: 0,
        dst: 0,
        size: [0; 2],
        gain: 0.0,
        bias: 0.0,
        color: [0.0; 3],
        reversed: false,
        look: [0.0; 2],
        scale: [0.0; 2],
        depth_resource_id: 0,
        dark: 0.0,
    });
    dst.map(|_| WireView::Prepare(u.view))
}

/// The wires in `from` (the coverage and their depth) over `dst`.
pub(crate) fn resolve(s: &mut Stream, from: [Handle; 2], dst: Handle, u: &Upscale, cfg: &Config) {
    let v = &u.view;
    s.barrier();
    s.wire_resolve(&WireResolve {
        coverage: from[0],
        wire_depth: from[1],
        dst,
        size: v.output,
        gain: cfg.gain,
        bias: if v.reversed { 1.0 + cfg.bias } else { cfg.bias * 0.02 },
        color: cfg.color,
        reversed: v.reversed,
        look: in_the_output(u.jitter, v, cfg),
        scale: std::array::from_fn(|k| v.input[k] as f32 / v.output[k].max(1) as f32),
        depth_resource_id: u.depth_resource_id,
        dark: cfg.dark,
    });
    s.barrier();
}

/// The line after the frame summary, `None` without the switch.
pub(crate) fn line(frames: f64) -> Option<String> {
    on().then(|| {
        let counts = [&KEPT, &INDIRECT, &PASSES, &LEFT].map(|c| c.swap(0, Ordering::Relaxed));
        let shifts = std::mem::take(&mut lock(&UPSCALES).counts);
        words(frames.max(1.0), counts, shifts, crate::pipeline::metal::wire_pipelines(), config())
    })
}

fn words(frames: f64, c: [u64; 4], shifts: Counts, pipelines: [u64; 2], cfg: &Config) -> String {
    let [kept, indirect, passes, left] = c.map(|n| n as f64 / frames);
    format!(
        "wire overlay (VICTORY_WIRE_OVERLAY=1): pipelines of conservative rasterization over the scene's targets {} so far, of them left out {}; \
         wire draws kept {kept:.1} a frame, of them indirect {indirect:.1}, drawn {} time(s) each over the picture in {passes:.1} passes a frame and {} in the scene; \
         not kept (another view, or no upscale to go over) {left:.1} a frame; \
         pictures with wires {}, of them with the wires moved by another jitter than the picture's (a frame of smeared wires each) {}, \
         gone to the GPU before their upscale was recorded {}; passes of wires put right at the submission {}",
        pipelines[0],
        pipelines[1],
        cfg.places.len(),
        if cfg.once { "not" } else { "also" },
        shifts.pictures,
        shifts.wrong,
        shifts.early,
        shifts.put_right,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(values: &'static [(&str, &str)]) -> Config {
        config_of(|name| values.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string()))
    }

    #[test]
    fn the_switches_and_what_they_are_without() {
        let c = set(&[]);
        assert!(!c.on && c.once && c.steady);
        assert_eq!((c.gain, c.bias, c.fade, c.jitter, c.opacity, c.dark, c.color), (0.85, 0.01, 250.0, 1.0, 4.0, 0.2, [0.05; 3]));
        assert_eq!(c.places, [0.0]);
        assert_eq!(set(&[("_COLOR", "NaN,0.1,4")]).color, c.color);
        assert_eq!(set(&[("_COLOR", "0.2,invalid")]).color, c.color);
        let c = set(&[("", "1"), ("_ONCE", "0"), ("_STEADY", "0"), ("_DARK", "7"), ("_COLOR", "0.1, 0.2,-1"), ("_SAMPLES", "8")]);
        assert!(c.on && !c.once && !c.steady);
        assert_eq!((c.fade, c.dark, c.color, c.places.len()), (140.0, 1.0, [0.1, 0.2, 0.0], 2));
    }

    /// The samples of all draws of a wire are at as many heights, evenly apart, and as many sides of the pixel.
    #[test]
    fn the_samples_of_all_draws_share_no_height_and_no_side() {
        // Metal's places for four samples, in sixteenths of a pixel.
        const FOUR: [[f32; 2]; 4] = [[6.0, 2.0], [14.0, 6.0], [2.0, 10.0], [10.0, 14.0]];
        for (asked, draws) in [(0, 1), (1, 1), (4, 1), (8, 2), (9, 4), (16, 4)] {
            let p = places(asked);
            assert_eq!(p.len(), draws, "{asked}");
            assert!(p.iter().sum::<f32>().abs() < 1e-6);
            for axis in 0..2 {
                let mut at: Vec<f32> = p.iter().flat_map(|d| FOUR.map(|s| s[axis] / 16.0 + d)).collect();
                at.sort_by(f32::total_cmp);
                assert!(at[0] > 0.0 && at[at.len() - 1] < 1.0, "{asked}: {at:?}");
                assert!(at.windows(2).all(|w| (w[1] - w[0] - 0.25 / draws as f32).abs() < 1e-6), "{asked}: {at:?}");
            }
        }
    }

    #[test]
    fn a_wire_needs_a_recorded_resolve_before_leaving_the_scene() {
        let view = View { input: [1120, 630], output: [1920, 1080], reversed: true, near: 0.1 };
        let mut last = Some(WireView::Prepare(view));
        assert_eq!(WireView::candidate(&mut last, |_| false), None, "a mirror leaves the request alone");
        assert_eq!(WireView::candidate(&mut last, |_| true), Some(WireView::Prepare(view)));
        assert_eq!(WireView::candidate(&mut last, |_| true), None, "no second allocation or replay without a resolve");
        last = Some(WireView::Ready(view));
        for _ in 0..2 {
            assert_eq!(WireView::candidate(&mut last, |_| true), Some(WireView::Ready(view)));
        }
        let resized = View { output: [2560, 1440], ..view };
        last = Some(WireView::Prepare(resized));
        assert_eq!(WireView::candidate(&mut last, |_| true), Some(WireView::Prepare(resized)));
    }

    #[test]
    fn a_skipped_view_consumes_coverage_before_the_next_upscale() {
        use crate::metal::stream::Kind;
        let cfg = set(&[("", "1")]);
        let main = Upscale { view: VIEW, jitter: [0.25, -0.25], depth_resource_id: 11 };
        let other = Upscale { view: View { input: [640, 360], ..VIEW }, ..main };
        let header = Kind::WireResolve as u64 | (12 << 16);
        for dst in [None, Some(5)] {
            let mut s = Stream::default();
            s.upscale([1, 2, 3, 0, 5], &[1; 80]);
            let before = finish_upscale(&mut s, None, dst, &other, &cfg);
            assert_eq!(before, dst.map(|_| WireView::Prepare(other.view)));
            s.upscale([6, 7, 8, 0, 9], &[2; 80]);
            assert_eq!(finish_upscale(&mut s, Some([20, 21]), Some(9), &main, &cfg), Some(WireView::Ready(VIEW)));
            // Only the two upscales have argument bytes. Sealing patches their
            // pointers, leaving the marker and the following resolve intact.
            assert!(s.resolved(|_, _, _| panic!("unexpected address fixup")).is_none());
            let words = s.sealed();
            assert_eq!(words[8], header);
            assert_eq!(&words[9..20], &[0; 11]);
            assert_eq!(words[20], Kind::Upscale as u64 | (8 << 16));
            assert_ne!(words[6], 0);
            assert_eq!(words[26], words[6] + 80);
            assert_eq!(&words[28..33], &[Stream::BARRIER_WORD, header, 20, 21, 9]);
            assert_eq!(words[39], main.depth_resource_id);
            assert_eq!(&words[41..], &[Stream::BARRIER_WORD]);
        }
        let mut shifts = Upscales::new();
        let marks = [pass(None, &cfg), WireMark::Upscale { number: 0, jitter: [0.0; 2] }];
        assert!(shifts.submit(&marks, 1, &cfg).is_empty());
        assert!(shifts.frame.is_none());
        assert_eq!(shifts.recorded, 0);
        assert_eq!(shifts.counts.pictures, 0);
    }

    #[test]
    fn a_rejected_upscale_closes_jitter_before_the_next_view_in_the_same_present() {
        let cfg = set(&[("", "1")]);
        let mut u = Upscales::new();
        assert!(u.submit(&[pass(None, &cfg)], 7, &cfg).is_empty());
        let mut rejected = Stream::default();
        rejected.missing_upscale(true);
        let mut replay = Stream::default();
        replay.append(&rejected);
        assert!(u.submit(replay.wire_marks(), 7, &cfg).is_empty());
        assert!(u.frame.is_none());
        let jitter = [0.25, -0.5];
        let number = u.record(jitter);
        assert_eq!(number, 1);
        let marks = [pass(None, &cfg), WireMark::Upscale { number, jitter }];
        assert_eq!(u.submit(&marks, 7, &cfg), [(0, in_the_output(jitter, &VIEW, &cfg))]);
        assert_eq!((u.counts.pictures, u.counts.wrong), (1, 0));

        let mut disabled = Stream::default();
        disabled.missing_upscale(false);
        assert!(disabled.wire_marks().is_empty());
    }

    #[test]
    fn only_the_upscaled_view_goes_over_the_picture() {
        let at = |x: f32, y: f32, w: f32, h: f32| [[x, y, w, h, 0.0, 1.0]];
        let input = [1120, 630];
        assert!(of_the_view(&at(0.0, 0.0, 1120.0, 630.0), input));
        assert!(of_the_view(&at(0.0, 630.0, 1120.0, -630.0), input), "turned over");
        assert!(!of_the_view(&at(0.0, 0.0, 512.0, 512.0), input), "a mirror");
        assert!(!of_the_view(&at(0.0, 0.0, 1120.0, 315.0), input));
        assert!(!of_the_view(&at(40.0, 0.0, 1120.0, 630.0), input), "not at the corner");
        assert!(!of_the_view(&[], input));
        let viewport = at(0.0, 0.0, 1120.0, 630.0)[0];
        assert!(!of_the_view(&[viewport, viewport], input));
        let mut invalid = viewport;
        invalid[5] = f32::NAN;
        assert!(!of_the_view(&[invalid], input));
        assert!(whole_scissor(&[], input));
        assert!(whole_scissor(&[[0, 0, 1120, 630]], input));
        assert!(!whole_scissor(&[[0, 0, 1120, 629]], input));
        assert!(!whole_scissor(&[[1, 0, 1120, 630]], input));
    }

    #[test]
    fn the_next_jitter_is_known_once_the_sequence_has_repeated() {
        let halton = |mut i: u32, b: u32| {
            let (mut f, mut r) = (1.0f32, 0.0f32);
            while i > 0 {
                f /= b as f32;
                r += f * (i % b) as f32;
                i /= b;
            }
            r - 0.5
        };
        for period in [1u32, 8, 16, 32, 72] {
            let at = |k: u32| [halton(k % period + 1, 2), halton(k % period + 1, 3)];
            let mut seen = Jitters(Vec::new());
            let known = period + period.max(8);
            for k in 0..3 * period + 40 {
                match seen.next() {
                    Some(j) => assert_eq!(j, at(k), "period {period}, frame {k}"),
                    None => assert!(k < known, "period {period}, frame {k}: not known yet"),
                }
                seen.push(at(k));
            }
            // Another sequence (a new scene begins it again): not known until it has repeated.
            seen.push([0.123, 0.321]);
            assert!(period == 1 || seen.next().is_none(), "period {period}");
            // The same one, but begun again: known from its second frame on.
            for k in 0..if period == 1 { 0 } else { 4 } {
                seen.push(at(k));
                assert_eq!(seen.next(), Some(at(k + 1)), "period {period}, begun again, frame {k}");
            }
        }
    }

    const VIEW: View = View { input: [960, 540], output: [1920, 1080], reversed: true, near: 0.1 };

    /// Marks of a pass of wires moved against `j`.
    fn pass(j: Option<[f32; 2]>, c: &Config) -> WireMark {
        WireMark::Pass { op: 1, view: VIEW, moved: j.map_or([0.0; 2], |j| in_the_output(j, &VIEW, c)), viewports: Vec::new() }
    }

    /// From WinMac 219b658d: whichever of a frame's wires and its upscale is recorded first, the wires go to the GPU moved
    /// by that upscale's jitter, if it is recorded by then.
    #[test]
    fn the_wires_go_by_their_own_upscale_whichever_is_recorded_first() {
        let c = set(&[("", "1")]);
        let at = |k: u64| [(k % 24) as f32 / 24.0 - 0.5, (k * 7 % 24) as f32 / 24.0 - 0.5];
        let mut u = Upscales::new();
        for k in 0..200u64 {
            // Every third frame records its upscale before its wires.
            let early = (k % 3 == 0).then(|| u.record(at(k)));
            let wires = pass(u.coming(), &c);
            let number = early.unwrap_or_else(|| u.record(at(k)));
            // Recorded wholly before the frame before it went, every fifth is moved as that one was.
            let wires = if k % 5 == 0 && k > 0 { pass(Some(at(k - 1)), &c) } else { wires };
            let to = u.submit(&[wires.clone(), WireMark::Upscale { number, jitter: at(k) }], k, &c);
            let WireMark::Pass { moved, .. } = wires else { unreachable!() };
            let moved = to.first().map_or(moved, |t| t.1);
            assert_eq!(moved, in_the_output(at(k), &VIEW, &c), "frame {k}");
        }
        assert_eq!((u.counts.pictures, u.counts.wrong, u.counts.early), (200, 0, 0));
        assert!(u.counts.put_right >= 39);
    }

    /// Wires gone before their upscale was recorded go by the jitter expected; the frame's later passes go with its first,
    /// whatever is known by then; a picture moved by another jitter than its own is counted; and without an upscale the
    /// next frames settle anew.
    #[test]
    fn a_frame_has_one_shift_and_a_wrong_one_is_counted() {
        let c = set(&[("", "1")]);
        let at = |k: u64| [(k % 16) as f32 / 16.0 - 0.5, 0.25];
        let mut u = Upscales::new();
        for k in 0..40 {
            let number = u.record(at(k));
            u.submit(&[WireMark::Upscale { number, jitter: at(k) }], k, &c);
        }
        assert_eq!(u.counts, Counts::default(), "no wires");
        let expected = in_the_output(at(40), &VIEW, &c);
        assert_eq!(u.submit(&[pass(None, &c)], 40, &c), [(0, expected)]);
        // The sequence was broken off: another jitter than the one expected.
        let number = u.record([0.375, -0.5]);
        assert_eq!(u.submit(&[pass(Some([0.375, -0.5]), &c)], 40, &c), [(0, expected)], "one shift in a frame");
        assert!(u.submit(&[WireMark::Upscale { number, jitter: [0.375, -0.5] }], 40, &c).is_empty());
        assert_eq!(u.counts, Counts { pictures: 1, early: 1, wrong: 1, put_right: 2 });
        // Nothing known; and no upscale takes these wires.
        assert!(u.submit(&[pass(None, &c)], 41, &c).is_empty());
        u.record(at(3));
        for frame in [42, 43] {
            assert_eq!(u.submit(&[pass(None, &c)], frame, &c), [(0, in_the_output(at(3), &VIEW, &c))], "a new present starts a new shift");
        }
        assert_eq!(u.submit(&[pass(None, &c)], 44, &c), [(0, in_the_output(at(3), &VIEW, &c))]);
        // With `_STEADY=0` the jitter is left in.
        let c = set(&[("", "1"), ("_STEADY", "0")]);
        let mut u = Upscales::new();
        u.record(at(3));
        assert!(u.submit(&[pass(None, &c)], 0, &c).is_empty());
    }

    #[test]
    fn wire_fade_uses_the_near_plane_in_either_reversed_depth_order() {
        let cfg = set(&[("", "1")]);
        let view = |reversed: bool, a: f32, b: f32| {
            let mut c = [0; 20];
            c[..4].copy_from_slice(&[1280, 720, 1920, 1080]);
            c[8] = if reversed { 1 | 2 | 4 | 8 } else { 1 | 4 | 8 };
            c[16] = a.to_bits();
            c[17] = b.to_bits();
            View::from_upscale(&c)
        };
        let expected = View { input: [1280, 720], output: [1920, 1080], reversed: true, near: 0.15 };
        for other in [10000.0, f32::INFINITY, 0.0] {
            for v in [view(true, other, 0.15), view(true, 0.15, other)] {
                assert_eq!(v, expected);
                let args = fragment_args(&v, &cfg);
                assert_eq!(&args[..4], &0.15f32.to_le_bytes());
                assert_eq!(&args[4..8], &250.0f32.to_le_bytes());
            }
        }
        assert!(view(true, f32::NAN, 0.15).near.is_nan());
        assert!(view(true, 0.15, f32::NAN).near.is_nan());
        assert!(!view(true, f32::INFINITY, 0.0).near.is_finite());
        let forward = view(false, 10000.0, 0.15);
        assert_eq!(forward.near, 10000.0);
        assert_eq!(&fragment_args(&forward, &cfg)[4..8], &[0; 4]);
    }

    /// The fragment program's arguments as the bridge's struct lays them out, and the line.
    #[test]
    fn the_arguments_are_laid_out_as_the_bridge_reads_them() {
        let v = View { input: [1120, 630], output: [1920, 1080], reversed: true, near: 0.1 };
        let c = set(&[("_SAMPLES", "8")]);
        let a = fragment_args(&v, &c);
        let f = |at: usize| f32::from_le_bytes(a[at..at + 4].try_into().unwrap());
        assert_eq!([f(0), f(4), f(8), f(12)], [0.1, 250.0, 0.5, 4.0]);
        assert_eq!(u32::from_le_bytes(a[16..20].try_into().unwrap()), 1);
        let forward = fragment_args(&View { reversed: false, ..v }, &c);
        assert_eq!((&forward[4..8], &forward[16..20]), (&[0u8; 4][..], &[0u8; 4][..]), "no fade without a reversed depth");
        let j = in_the_output([0.25, -0.5], &v, &c);
        assert!((j[0] - 0.25 * 1920.0 / 1120.0).abs() < 1e-6 && (j[1] + 0.5 * 1080.0 / 630.0).abs() < 1e-6);
        let line = words(10.0, [500, 20, 10, 40], Counts { pictures: 9, early: 5, wrong: 2, put_right: 7 }, [3, 1], &c);
        assert!(line.contains("3 so far, of them left out 1; wire draws kept 50.0 a frame, of them indirect 2.0, drawn 2 time(s) each over the picture in 1.0 passes a frame and not in the scene"), "{line}");
        assert!(line.contains("4.0 a frame; pictures with wires 9, of them with the wires moved by another jitter than the picture's (a frame of smeared wires each) 2, "), "{line}");
        assert!(line.ends_with("before their upscale was recorded 5; passes of wires put right at the submission 7"), "{line}");
    }
}
