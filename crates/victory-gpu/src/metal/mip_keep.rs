//! mac: which textures `VICTORY_METAL_TEX_MIP_DROP` leaves whole for the
//! screen, the copies into a level it left out, and a census of what it
//! cuts (log only).
//!
//! A cut texture's finest level is the title's level `n`. The world mostly
//! samples coarser levels, but loading-screen art and the UI are drawn 1:1
//! and sample level 0: with `n = 2` they come out at a quarter of their
//! resolution a side. Textures with 4 levels or fewer are not cut at all
//! (`mip_drop` keeps 4), so the blurred art is art with a whole mip chain.
//!
//! - `VICTORY_METAL_TEX_MIP_KEEP_SCREEN=1` (off by default): a texture whose
//!   sides are not both powers of two (1920x1080, 1280x720), or whose format
//!   is not block-compressed (RGBA8, sRGB or not), keeps every level. The
//!   world's large textures are BC and powers of two. Rule D: one with its
//!   whole mip chain down to 1x1 (levels = floor(log2(max side)) + 1) keeps
//!   every level too: the loading screen's five layers of art and the UI
//!   atlas have it, the world's chains end at 4x4 (1024: 9 levels, 2048: 10;
//!   0-3 shapes of the world have it, census of runs n1_B/n1_TD 15.12,
//!   report_timur_mipcensus.md). Rule E: in the loading phase, the textures
//!   made while those it would cut made so far in that phase come to less
//!   than `VICTORY_METAL_TEX_MIP_KEEP_FIRST_MIB` (64 by default, 0 off; MiB
//!   with every level) keep every level too: the first screen's art is a
//!   material set of 1024² with 9 levels, shaped as the world's, made in the
//!   first batch (19 textures, about 20 MiB, frames 73-92, then nothing till
//!   frame ~685; report_timur_arts.md). Decided when the
//!   texture is made, from its description: nothing made is rebound. (Making
//!   a texture whole later, at its first draw into a screen-sized pass, would
//!   need its descriptor slots rewritten to the new texture, and the promote
//!   path that does that copies between textures of one shape, which a cut
//!   and a whole texture are not; and the CPU sees only the first slot of a
//!   table a draw reads.)
//! - `VICTORY_METAL_TEX_MIP_COPY_REMADE=1` (off by default): a GPU copy that
//!   names a level a texture left out goes to (or from) the texture made
//!   again with every level, instead of being dropped.
//! - The census, with `VICTORY_METAL_TEX_MIP_CENSUS=1` or either switch above
//!   (and `MIP_DROP` set): an info line at most every 5 s with the textures
//!   cut and kept whole, by reason and by phase, those with a whole chain
//!   among them (whatever became of them), and one line for each new
//!   shape (with how its resource was made: heap kind and flags, committed,
//!   placed or at a title address, its flags and alignment, to find what
//!   marks a later loading screen's art), and one line for each new
//!   shape (size, format, levels, reason, phase). The phase is the frame's:
//!   `loading` until the first frame of the world (a frame of
//!   [`WORLD_DRAWS`] draws or more: the loading screen draws 4-16 a frame,
//!   the world 1,800, run z_t1_M2 15.12), `world` after it, `light` for a
//!   later frame of fewer draws (a menu, the map, a loading screen again).
//!   One run through the loading screen says what the art is, and whether
//!   the rule above or one by phase would keep it.
//!
//! Plain std; the census takes one lock per texture of 1024 texels or more.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Draws in a frame from which it is the world's, not a loading screen's.
pub(crate) const WORLD_DRAWS: u64 = 200;

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1")
}

/// `VICTORY_METAL_TEX_MIP_KEEP_SCREEN=1`.
pub(crate) fn keep_screen() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    #[cfg(test)]
    if let Some(on) = TEST_KEEP.with(|c| c.get()) {
        return on;
    }
    *ON.get_or_init(|| env_on("VICTORY_METAL_TEX_MIP_KEEP_SCREEN"))
}

/// `VICTORY_METAL_TEX_MIP_KEEP_FIRST_MIB` (rule E, with KEEP_SCREEN): MiB, 64 unset, 0 off.
pub(crate) fn keep_first_mib() -> u64 {
    static MIB: OnceLock<u64> = OnceLock::new();
    #[cfg(test)]
    if let Some(mib) = TEST_FIRST_MIB.with(|c| c.get()) {
        return mib;
    }
    *MIB.get_or_init(|| {
        std::env::var("VICTORY_METAL_TEX_MIP_KEEP_FIRST_MIB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64)
    })
}

/// `VICTORY_METAL_TEX_MIP_COPY_REMADE=1`.
pub(crate) fn copy_remade() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("VICTORY_METAL_TEX_MIP_COPY_REMADE"))
}

/// Whether the census is kept.
pub(crate) fn census() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("VICTORY_METAL_TEX_MIP_CENSUS") || env_on("VICTORY_METAL_TEX_MIP_KEEP_SCREEN") || copy_remade())
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_KEEP: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(crate) static TEST_FIRST_MIB: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// The title resource whose texture this thread makes ([`making`]).
    static MAKING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// This thread makes the texture of title resource `resource` while this lives.
pub(crate) struct Making(usize);

pub(crate) fn making(resource: crate::object::This) -> Making {
    Making(MAKING.with(|m| m.replace(resource as usize)))
}

impl Drop for Making {
    fn drop(&mut self) {
        MAKING.with(|m| m.set(self.0));
    }
}

/// How the resource of the texture this thread makes was made
/// (`crate::resource::made_how`), with the census on.
pub(crate) fn how() -> Option<(u32, u32, char, u32, u64)> {
    let r = MAKING.with(|m| m.get());
    (r != 0).then(|| crate::resource::made_how(r as crate::object::This)).flatten()
}

/// Why a texture `MIP_DROP` would cut keeps every level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Keep {
    /// A side not a power of two.
    NotPow2,
    /// A format that is not block-compressed.
    Uncompressed,
    /// Rule D: the whole mip chain, down to 1x1.
    FullChain,
    /// Rule E: among the first MiB made in the loading phase.
    First,
}

impl Keep {
    fn name(self) -> &'static str {
        match self {
            Keep::NotPow2 => "not_pow2",
            Keep::Uncompressed => "uncompressed",
            Keep::FullChain => "full_chain",
            Keep::First => "first",
        }
    }
}

/// Whether `mips` levels are the whole chain of a `width` x `height`
/// texture, down to 1x1.
pub(crate) fn full_chain(width: u64, height: u32, mips: u32) -> bool {
    let side = width.max(u64::from(height)).max(1);
    mips == side.ilog2() + 1
}

/// The screen rule: why a texture of `width` x `height` in Metal format
/// `compressed` (block-compressed or not) with `mips` levels is kept whole,
/// none if it is cut. Rule A (a side not a power of two, a plain format)
/// first, then rule D (the whole chain).
pub(crate) fn screen_rule(width: u64, height: u32, compressed: bool, mips: u32) -> Option<Keep> {
    if !width.is_power_of_two() || !height.is_power_of_two() {
        Some(Keep::NotPow2)
    } else if !compressed {
        Some(Keep::Uncompressed)
    } else if full_chain(width, height, mips) {
        Some(Keep::FullChain)
    } else {
        None
    }
}

/// The frame's phase (see the module's notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    Loading,
    World,
    Light,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Loading => "loading",
            Phase::World => "world",
            Phase::Light => "light",
        }
    }
}

/// The phase from the draws counted so far, looked at when a texture is
/// made: the draws a frame since the last look.
#[derive(Default)]
pub(crate) struct PhaseTrack {
    frame: u64,
    draws: u64,
    world: bool,
    now: Option<Phase>,
}

impl PhaseTrack {
    /// The phase at frame `frame`, `draws` draws recorded so far in all.
    pub(crate) fn at(&mut self, frame: u64, draws: u64) -> Phase {
        if frame > self.frame {
            let per = draws.saturating_sub(self.draws) / (frame - self.frame);
            let heavy = per >= WORLD_DRAWS;
            self.world |= heavy;
            self.now = Some(match (self.world, heavy) {
                (false, _) => Phase::Loading,
                (true, true) => Phase::World,
                (true, false) => Phase::Light,
            });
            self.frame = frame;
            self.draws = draws;
        }
        self.now.unwrap_or(Phase::Loading)
    }
}

#[cfg(windows)]
fn draws_so_far() -> u64 {
    crate::list::title_draws()
}
#[cfg(not(windows))]
fn draws_so_far() -> u64 {
    0
}

/// What became of a texture `MIP_DROP` would cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Fate {
    Cut,
    Kept(Keep),
    /// Kept for a copy that named a left-out level (`KEEP_MIPS`).
    Copied,
}

impl Fate {
    fn name(self) -> &'static str {
        match self {
            Fate::Cut => "cut",
            Fate::Kept(k) => k.name(),
            Fate::Copied => "copied",
        }
    }
    fn index(self) -> usize {
        match self {
            Fate::Cut => 0,
            Fate::Kept(Keep::NotPow2) => 1,
            Fate::Kept(Keep::Uncompressed) => 2,
            Fate::Copied => 3,
            Fate::Kept(Keep::FullChain) => 4,
            Fate::Kept(Keep::First) => 5,
        }
    }
}

/// One texture for the census.
pub(crate) struct Made {
    pub(crate) memory: usize,
    pub(crate) width: u64,
    pub(crate) height: u32,
    /// The host (DXGI) format.
    pub(crate) format: u32,
    pub(crate) mips: u32,
    /// The levels it leaves out (0 for one kept whole).
    pub(crate) drop: u32,
    /// The levels it would leave out, kept or not.
    pub(crate) would: u32,
    /// Its bytes with every level.
    pub(crate) bytes: u64,
    pub(crate) fate: Fate,
    /// How its resource was made ([`how`]).
    pub(crate) how: Option<(u32, u32, char, u32, u64)>,
}

#[derive(Default)]
struct Census {
    phase: PhaseTrack,
    /// Per fate and phase: textures and bytes (with every level) since the
    /// last line; the last row, those with a whole chain, whatever their fate.
    n: [[u64; 3]; ROWS],
    bytes: [[u64; 3]; ROWS],
    /// The same since the start.
    total_n: [[u64; 3]; ROWS],
    total_bytes: [[u64; 3]; ROWS],
    shapes: BTreeSet<(u64, u32, u32, u32, Fate, Phase, Option<(u32, u32, char, u32, u64)>)>,
    last: Option<Instant>,
    /// Bytes (with every level) of the textures `MIP_DROP` would cut made in the loading phase (rule E).
    loading_bytes: u64,
}

impl Census {
    /// Rule E for a texture of `bytes` made in `phase`, with a limit of
    /// `mib`: kept if those made before it in the loading phase come to less.
    fn first(&mut self, phase: Phase, bytes: u64, mib: u64) -> bool {
        if phase != Phase::Loading {
            return false;
        }
        let before = self.loading_bytes;
        self.loading_bytes += bytes;
        before < mib << 20
    }
}

/// Rule E (`VICTORY_METAL_TEX_MIP_KEEP_FIRST_MIB`) for a texture of `bytes`
/// (with every level) `MIP_DROP` would cut, made now; counted whatever
/// becomes of it.
pub(crate) fn first(bytes: u64) -> bool {
    let mib = keep_first_mib();
    if mib == 0 {
        return false;
    }
    let (frame, draws) = (crate::frame::current(), draws_so_far());
    let mut guard = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let c = guard.get_or_insert_with(Census::default);
    let phase = c.phase.at(frame, draws);
    c.first(phase, bytes, mib)
}

/// The census's rows: the six fates, then the whole chains.
const ROWS: usize = 7;
const ROW_NAMES: [&str; ROWS] = ["cut", "not_pow2", "uncompressed", "copied", "full_chain", "first", "whole chains of all"];

static CENSUS: Mutex<Option<Census>> = Mutex::new(None);
/// Copies sent to a texture made again with every level, so far
/// (`VICTORY_METAL_TEX_MIP_COPY_REMADE=1`).
static COPIES_REMADE: AtomicU64 = AtomicU64::new(0);
/// Copies dropped for a left-out level, so far.
static COPIES_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Shapes listed one per line, at most.
const SHAPES: usize = 256;

/// A copy that named a left-out level went to the texture made again (or was dropped).
pub(crate) fn note_copy(remade: bool) {
    let counter = if remade { &COPIES_REMADE } else { &COPIES_DROPPED };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Counts a texture `MIP_DROP` would cut (with the census on).
pub(crate) fn note(made: Made) {
    let frame = crate::frame::current();
    let draws = draws_so_far();
    let mut guard = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let c = guard.get_or_insert_with(Census::default);
    let phase = c.phase.at(frame, draws);
    let (f, p) = (made.fate.index(), phase as usize);
    c.n[f][p] += 1;
    c.bytes[f][p] += made.bytes;
    c.total_n[f][p] += 1;
    c.total_bytes[f][p] += made.bytes;
    if full_chain(made.width, made.height, made.mips) {
        c.n[ROWS - 1][p] += 1;
        c.bytes[ROWS - 1][p] += made.bytes;
        c.total_n[ROWS - 1][p] += 1;
        c.total_bytes[ROWS - 1][p] += made.bytes;
    }
    if c.shapes.len() < SHAPES && c.shapes.insert((made.width, made.height, made.format, made.mips, made.fate, phase, made.how)) {
        let (heap_kind, heap_flags, backing, flags, alignment) = made.how.unwrap_or((0, 0, '-', 0, 0));
        tracing::info!(
            memory = format_args!("{:#x}", made.memory),
            width = made.width,
            height = made.height,
            format = made.format,
            mips = made.mips,
            drop = made.drop,
            would = made.would,
            mib = made.bytes as f64 / 1048576.0,
            fate = made.fate.name(),
            phase = phase.name(),
            heap_kind,
            heap_flags = format_args!("{heap_flags:#x}"),
            backing = format_args!("{backing}"),
            flags = format_args!("{flags:#x}"),
            alignment,
            frame,
            "metal: mip census: a new shape"
        );
    }
    let now = Instant::now();
    let due = c.last.is_none_or(|l| now.duration_since(l).as_secs() >= 5);
    if due {
        c.last = Some(now);
        let line = |n: &[[u64; 3]; ROWS], b: &[[u64; 3]; ROWS]| {
            let mut s = String::new();
            for (i, fate) in ROW_NAMES.iter().enumerate() {
                use std::fmt::Write;
                let mib = |p: usize| b[i][p] as f64 / 1048576.0;
                let _ = write!(s, "{fate} {}/{}/{} ({:.0}/{:.0}/{:.0} MiB) ", n[i][0], n[i][1], n[i][2], mib(0), mib(1), mib(2));
            }
            s
        };
        let window = line(&c.n, &c.bytes);
        let total = line(&c.total_n, &c.total_bytes);
        c.n = Default::default();
        c.bytes = Default::default();
        tracing::info!(
            phase = phase.name(),
            frame,
            copies_remade = COPIES_REMADE.load(Ordering::Relaxed),
            copies_dropped = COPIES_DROPPED.load(Ordering::Relaxed),
            "metal: mip census (since the last line; textures loading/world/light, bytes with every level): {window}| since the start: {total}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_rule_keeps_art_sizes_and_plain_formats_and_cuts_the_world() {
        // The world: BC, powers of two, square or not, its chain ending at 4x4.
        assert_eq!(screen_rule(1024, 1024, true, 9), None);
        assert_eq!(screen_rule(2048, 1024, true, 10), None);
        assert_eq!(screen_rule(4096, 4096, true, 11), None);
        // Screens and art: not powers of two.
        assert_eq!(screen_rule(1920, 1080, true, 11), Some(Keep::NotPow2));
        assert_eq!(screen_rule(1920, 1080, false, 11), Some(Keep::NotPow2));
        assert_eq!(screen_rule(1280, 720, true, 1), Some(Keep::NotPow2));
        assert_eq!(screen_rule(1024, 1536, true, 11), Some(Keep::NotPow2));
        // Plain formats (RGBA8 and the like) at powers of two.
        assert_eq!(screen_rule(2048, 2048, false, 10), Some(Keep::Uncompressed));
        // Rule D: the whole chain down to 1x1, BC at powers of two.
        assert_eq!(screen_rule(2048, 2048, true, 12), Some(Keep::FullChain));
        assert_eq!(screen_rule(2048, 2048, true, 10), None);
        assert_eq!(screen_rule(1024, 1024, true, 11), Some(Keep::FullChain));
        assert_eq!(screen_rule(2048, 512, true, 12), Some(Keep::FullChain), "by the longer side");
        assert_eq!(screen_rule(2048, 512, true, 10), None);
    }

    #[test]
    fn a_whole_chain_goes_down_to_one_texel_on_the_longer_side() {
        assert!(full_chain(2048, 2048, 12));
        assert!(!full_chain(2048, 2048, 11));
        assert!(!full_chain(2048, 2048, 10));
        assert!(full_chain(1024, 512, 11));
        assert!(full_chain(1, 1, 1));
    }

    #[test]
    fn the_phase_is_loading_until_a_world_frame_then_world_or_light() {
        let mut t = PhaseTrack::default();
        // The loading screen: 4-16 draws a frame (z_t1_M2 15.12).
        assert_eq!(t.at(137, 137 * 4), Phase::Loading);
        assert_eq!(t.at(400, 400 * 16), Phase::Loading);
        // A second texture in the same frame: the same phase.
        assert_eq!(t.at(400, 400 * 16 + 5000), Phase::Loading);
        // The world: 1,800 a frame.
        let d = 400 * 16 + 5000;
        assert_eq!(t.at(410, d + 10 * 1800), Phase::World);
        // A menu later: few draws, after the world.
        let d = d + 10 * 1800;
        assert_eq!(t.at(450, d + 40 * 10), Phase::Light);
        // And the world again.
        let d = d + 40 * 10;
        assert_eq!(t.at(451, d + 1800), Phase::World);
    }

    #[test]
    fn rule_e_keeps_what_the_loading_phase_makes_until_the_limit_and_nothing_after() {
        let mut c = Census::default();
        let mib = |n: u64| n << 20;
        // 19 textures of 1 MiB under a limit of 20: all kept.
        assert!((0..19).all(|_| c.first(Phase::Loading, mib(1), 20)));
        // The one that crosses the limit is kept (less before it), not the next.
        assert!(c.first(Phase::Loading, mib(4), 20));
        assert!(!c.first(Phase::Loading, mib(1), 20));
        // The world's and a later loading screen's (light) never.
        let mut c = Census::default();
        assert!(!c.first(Phase::World, mib(1), 64));
        assert!(!c.first(Phase::Light, mib(1), 64));
        assert!(c.first(Phase::Loading, mib(1), 64));
        // A limit of 0: nothing.
        assert!(!Census::default().first(Phase::Loading, 1, 0));
    }

    #[test]
    fn no_frame_seen_is_loading() {
        let mut t = PhaseTrack::default();
        assert_eq!(t.at(0, 0), Phase::Loading);
    }
}
