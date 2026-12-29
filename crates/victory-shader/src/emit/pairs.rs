//! Mac (`Options::lane_pairs`, `VICTORY_LANE_PAIRS`): a console wave64
//! compute program with two console lanes to a thread, on a host whose waves
//! have 32 lanes.
//!
//! The usual form for such a host is two halves ([`super::lower`]'s `halves`):
//! each console wave runs as two host waves, and every value the wave has in
//! common (a count of lanes, "does any lane still need this?", the wave's
//! least and greatest) goes through group memory behind group barriers, which
//! the whole thread group must reach, so that code only some lanes need is
//! walked by all of them ([`super::walk`]). The title's two dearest programs,
//! the sun's tiled shadows (`922e1d0ee1e19a85`, `be6ce5d849d51127`), have 53
//! and 57 such barriers and 18 and 19 such regions.
//!
//! Here each thread carries the console lanes `n` and `n + 32`, so one host
//! wave is one whole console wave: what the wave has in common is asked of
//! the wave (`simd_any`, a sum, a ballot), a branch is taken by its 64 lanes
//! as on the console, and nothing crosses between host waves. The group has
//! half the threads. The arithmetic of each lane is done twice in a row, what
//! is the same in every lane once instead of once a half.
//!
//! How: [`super::lockstep::whole_program`] gives the program with every branch
//! taken by the whole wave, the lowering makes it for waves of 64 lanes as for
//! a host that has them, and [`super::bitcode::pairs`] rewrites the module. The
//! idea and that pass are vodka-macos's (mathiash98/vodka-macos 1fb9306,
//! GPL-3.0; there from skuza-oss/vodka 0.7.2, with megafist-dragon's local
//! shadows and @frizzynero's paired versions, Whiskey v0.1.1).
//!
//! The same values as the console's wave gives. A thread holds twice the
//! registers, so a program near the limit can spill more: to be measured, a
//! program at a time.

use std::cell::Cell;

use super::*;
use crate::native::StageIo;

thread_local! {
    /// [`lane_pairs_made`].
    static MADE: Cell<Option<Result<(), &'static str>>> = const { Cell::new(None) };
}

/// Mac: what became of [`Options::lane_pairs`] in the translation this thread
/// made last: `None`, not asked for; else whether the program runs in lane
/// pairs, or why it keeps its other form.
pub fn lane_pairs_made() -> Option<Result<(), &'static str>> {
    MADE.get()
}

/// Before a translation: nothing asked for yet.
pub(super) fn begin() {
    MADE.set(None);
}

/// `input`'s program in lane pairs, where that is asked for and can be made.
pub(super) fn paired(input: &EmitInput<'_>, options: Options) -> Option<HostShader> {
    if !(options.lane_pairs && options.host_wave32 && !options.mesh_pull) {
        return None;
    }
    let made = make(input, options);
    MADE.set(Some(made.as_ref().map(|_| ()).map_err(|&why| why)));
    made.ok()
}

fn make(input: &EmitInput<'_>, options: Options) -> Result<HostShader, &'static str> {
    let native = input.native;
    let StageIo::Cs(cs) = &native.io else {
        return Err("not a compute program");
    };
    if !native.wave64 {
        return Err("not a program of 64-lane waves");
    }
    let threads: u32 = cs.threads.iter().product();
    if threads == 0 || !threads.is_multiple_of(64) {
        return Err("a group that is not whole 64-lane waves");
    }
    if threads > 64 && cs.lds_bytes() > 0 {
        return Err("group memory in a group of several waves");
    }
    let (st, res, mut plan) =
        lockstep::whole_program(input, cs, threads, None).ok_or("a branch the wave's lanes do not decide together")?;
    plan.pairs = true;
    let form = EmitInput {
        c: input.c,
        native,
        p: input.p,
        st: &st,
        io: input.io,
        res: &res,
    };
    // As for a host that runs waves of 64 lanes: no half has to ask the other.
    let whole = Options {
        host_wave32: false,
        narrow_waves: false,
        halves_local: false,
        halves_shared_lds: false,
        halves_exchange: false,
        halves_walk: false,
        halves_across: false,
        halves_whole_wave: false,
        halves_group_skip: false,
        halves_order: false,
        lds_order: false,
        lds_rounds: false,
        ..options
    };
    emit_form_with(&form, whole, None, Some(&plan)).map_err(|e| match e {
        ShaderError::Unsupported { what, .. } => what,
        _ => "the lowering failed",
    })
}
