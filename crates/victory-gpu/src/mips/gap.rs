//! mac: levels that did not arrive are read again (`VICTORY_MIP_GAP_REPAIR=1`, off by default; from larp 09574128 and
//! 35829100, GPL-3.0-or-later, changed).
//!
//! A growth whose reads did not bring every piece of its levels (a read that failed, no staging memory, a piece whole in no
//! read) leaves the title counting those levels as resident all the same: its next growth reads only the levels above them,
//! and a later read might never contain the missing data. The local
//! renderer already retains complete textures when a finer upload fails.
//! A queued retry can also fill the gap from levels it actually received.
//!
//! With the switch:
//! - such a change does not take the place of a complete coarser texture: the handle goes on showing that one;
//! - the next [`super::set_levels`] works out what the handle will hold once its open changes are complete ([`chain_after`]).
//!   Where that is short of the levels the title counts as held, the change is opened over the missing levels too and the
//!   front end is told where they end: it starts its reads there, with the title's own reads of a growth from that level;
//! - a drop reads nothing: one to levels the texture shown holds ends the shortfall, one that stays finer leaves it shown;
//! - a description detiled only from a read of its whole image (a volume, a thick or multisampled layout) is asked again
//!   only by a growth to level 0, whose reads are then that image;
//! - a handle asked again [`AGAIN_TRIES`] times in vain is left as it is until it shows what the title counts: reads that
//!   disagree with the layout fail every time.
//!
//! Counted since the start and said in the periodic lines when a count moved ([`line`]).

use std::sync::OnceLock;

use super::*;

/// Whether levels that did not arrive are asked again; read once.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_MIP_GAP_REPAIR").is_ok_and(|v| v.trim() == "1"))
}

/// How often a handle's missing levels are asked again and do not arrive before it is left as it is.
pub(super) const AGAIN_TRIES: u8 = 2;

/// The handles left short of levels since the start: those a completed change found short; of them, those a later change
/// filled (by its reads or with a texture of the store) and those a drop to the levels shown ended; the changes that asked
/// for missing levels again; of these, those that did not bring them; the handles short now.
pub(super) const FOUND: usize = 0;
pub(super) const FILLED: usize = 1;
pub(super) const DROPPED: usize = 2;
pub(super) const AGAIN: usize = 3;
pub(super) const AGAIN_FAILED: usize = 4;
pub(super) const NOW: usize = 5;
pub(super) const SHORTS: usize = 6;
pub(super) type Counts = [AtomicU64; SHORTS];
pub(super) static SHORT: Counts = [const { AtomicU64::new(0) }; SHORTS];

/// What a handle's record keeps for this.
pub(super) struct Gap {
    /// The switch, as it was when the handle was handed out.
    pub(super) on: bool,
    /// First level requested by the title. The local target may rebase to a
    /// coarser retained texture independently after a failed upload.
    pub(super) requested: u32,
    /// The last change completed left the texture shown without levels it was to hold.
    pub(super) short: bool,
    /// The changes that asked for them again since and did not bring them either.
    pub(super) again_failed: u8,
}

impl Gap {
    pub(super) fn new() -> Gap {
        Gap { on: on(), requested: 0, short: false, again_failed: 0 }
    }
}

/// How many (level, slice) pieces of the levels `new` of `layout` are not in `done`.
pub(super) fn missing(layout: &victory_formats::texture::Layout, new: (u32, u32), done: &BTreeSet<(u32, u32)>) -> usize {
    let slices = if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    (new.0..new.1.min(layout.desc.mips)).flat_map(|level| (0..slices).map(move |slice| (level, slice))).filter(|p| !done.contains(p)).count()
}

/// The first title level from which the texture `r` shows holds every piece of its levels; none: it shows no such texture
/// (none, one with pieces missing, one Metal did not make).
pub(super) fn held_from(r: &Record) -> Option<u32> {
    r.shown.as_ref().filter(|(_, _, hosted)| r.shown_whole && !hosted.unmade()).map(|(first, ..)| *first)
}

/// The first title level from which `r` shows a whole texture once its open changes are complete, as far as can be told
/// now; none: no whole texture. A change that reads is counted on unless a read of it is lost already or its reads left
/// pieces out, and only where the levels it keeps are in the texture before it: else that texture stays, as
/// [`super::complete`] leaves it. So it does behind a texture Metal did not make.
fn chain_after(r: &Record) -> Option<u32> {
    r.changes.iter().fold(held_from(r), |held, c| {
        let (Some(shape), Some(hosted)) = (&c.shape, &c.hosted) else { return held };
        if hosted.unmade() {
            return held;
        }
        if !c.answered() && c.issued && c.open == 0 && missing(shape.layout(), c.new, &c.done) != 0 {
            return held;
        }
        let keeps = c.new.1 < shape.layout().desc.mips;
        let whole = c.answered() || (!c.lost && (!keeps || held.is_some_and(|held| held <= c.new.1)));
        if whole { Some(c.first) } else { held }
    })
}

/// Where the levels end that a change of `r` to the levels from `first` on brings: at the level the title held before it
/// (`r.gap.requested`; a drop brings none), or at a coarser one where the handle will not hold the levels from there on.
pub(super) fn brought_to(r: &Record, first: u32) -> u32 {
    let before = r.gap.requested;
    if first > before {
        return first;
    }
    let predicted = chain_after(r);
    if predicted.is_some_and(|held| held <= before) {
        return before;
    }
    // (An attempt counts from its opening on: more growths may follow while its reads are on their way.)
    let attempts = usize::from(r.gap.again_failed) + r.changes.iter().filter(|c| c.again).count();
    if attempts >= usize::from(AGAIN_TRIES) {
        return before;
    }
    let Some(full) = mipcard::handle_shape(&r.key, 0) else { return before };
    let layout = full.layout();
    let levels = layout.desc.mips;
    let held = predicted.map_or(levels, |held| held.min(levels));
    if held <= before {
        return before;
    }
    // Detiled only from a read of the whole image ([`super::detile`]): the reads of a growth to level 0 from no level are
    // that image.
    if layout.thick || layout.desc.dimension == victory_formats::texture::Dimension::Tex3d || layout.desc.samples != 1 {
        return if first == 0 { levels } else { before };
    }
    held
}

/// With the switch, a change to the levels from `first` on that cannot take the place of what `r` shows: its texture was not
/// made, or it lacks pieces (`whole`: it has them all) that a complete coarser texture shown does without, or it is a drop
/// (`drop`) to levels the complete texture shown never got.
pub(super) fn stays(r: &Record, first: u32, drop: bool, whole: bool, hosted: &Hosted) -> bool {
    r.gap.on && held_from(r).is_some_and(|held| hosted.unmade() || first < held && (drop || !whole))
}

/// A change of `r` to the levels from `first` on is complete (`brought`: it was to bring levels, by its reads or from the
/// store; `again`: levels the title counted as held among them): whether the texture shown lacks levels from `first` on is
/// kept for the next change, and its turns are counted.
pub(super) fn completed(r: &mut Record, first: u32, brought: bool, again: bool, counts: &Counts) {
    let short = !held_from(r).is_some_and(|held| held <= first);
    match (r.gap.short, short) {
        (false, true) => {
            counts[FOUND].fetch_add(1, Relaxed);
            counts[NOW].fetch_add(1, Relaxed);
        }
        (true, false) => {
            counts[if brought { FILLED } else { DROPPED }].fetch_add(1, Relaxed);
            counts[NOW].fetch_sub(1, Relaxed);
        }
        _ => {}
    }
    if again {
        counts[AGAIN].fetch_add(1, Relaxed);
    }
    if !short {
        r.gap.again_failed = 0;
    } else if again {
        r.gap.again_failed = r.gap.again_failed.saturating_add(1);
        counts[AGAIN_FAILED].fetch_add(1, Relaxed);
    }
    r.gap.short = short;
}

/// `r` is released.
pub(super) fn released(r: &Record) {
    if r.gap.short {
        SHORT[NOW].fetch_sub(1, Relaxed);
    }
}

/// Whether one of `counts` is not what the line said last (`said`, which has them from now on).
pub(super) fn moved(said: &Counts, counts: [u64; SHORTS]) -> bool {
    said.iter().zip(counts).fold(false, |moved, (said, n)| moved | (said.swap(n, Relaxed) != n))
}

/// The switch's line, at the first asking and when a count moved since; none without the switch.
pub(super) fn line() -> Option<String> {
    static SAID: Counts = [const { AtomicU64::new(u64::MAX) }; SHORTS];
    if !on() {
        return None;
    }
    let counts: [u64; SHORTS] = std::array::from_fn(|i| SHORT[i].load(Relaxed));
    moved(&SAID, counts).then(|| text(counts))
}

fn text(counts: [u64; SHORTS]) -> String {
    format!(
        "mip handles (VICTORY_MIP_GAP_REPAIR=1), since the start: textures left without levels their reads were to bring {}; \
         filled later {}, dropped by the title to the levels they showed {}; growths that read missing levels again {}, in \
         vain {}; short of levels now {}",
        counts[FOUND], counts[FILLED], counts[DROPPED], counts[AGAIN], counts[AGAIN_FAILED], counts[NOW],
    )
}
