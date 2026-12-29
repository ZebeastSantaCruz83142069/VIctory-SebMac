//! Which of the Mac line's newer switches changed a translation.
//!
//! A switch that is on says nothing of the programs it finds nothing in. Each
//! notes here where it does something, and [`of`] tells of a translation this
//! thread made which did. The notes are the attempt's: a program may be
//! translated in several forms before one is kept (`super::walk`,
//! `super::lockstep`), so they are kept by what each attempt gave (its DXIL's
//! own hash), not as "the last one's".

use std::cell::{Cell, RefCell};

pub(super) const NUMBER_CHAINS: u32 = 1;
pub(super) const OWN_LAMPS: u32 = 2;
pub(super) const GUARD_CHAINS: u32 = 4;
pub(super) const CLASS_BITS: u32 = 8;
pub(super) const F16_NEAREST: u32 = 16;
pub(super) const FLOAT_LOOSE: u32 = 32;

pub(super) const LOW_OR: u32 = 64;
pub(super) const TYPED_FUSE: u32 = 128;
pub(super) const LDS_BOUNDS: u32 = 256;
pub(super) const SRV_GVN: u32 = 512;
pub(super) const FENCED_COUNTS: u32 = 1024;
pub(super) const ROOT_POWERS: u32 = 2048;
pub(super) const FIRST_CASCADE: u32 = 4096;
pub(super) const LAST_STEP: u32 = 8192;
pub(super) const MARKS_ONCE: u32 = 16384;
pub(super) const BARRIER_PAIRS: u32 = 32768;
pub(super) const FAST_FLOATS: u32 = 1 << 16;
pub(super) const LEGACY_ZERO: u32 = 1 << 17;
pub(super) const NORM_PRODUCTS: u32 = 1 << 18;
pub(super) const GUARDED_WORK: u32 = 1 << 19;
pub(super) const DECIDED_SELECTS: u32 = 1 << 20;
pub(super) const JOINT_GUARDS: u32 = 1 << 21;
pub(super) const NATIVE_CONSTANTS: u32 = 1 << 22;
/// (The last bit there is: `read_mark` counts in the eight above.)
pub(super) const TYPED_INTEGER: u32 = 1 << 23;

/// The switches by their bits, lowest first.
pub const NAMES: [&str; 24] = [
    "VICTORY_NUMBER_CHAINS",
    "VICTORY_OWN_LAMPS",
    "VICTORY_GUARD_CHAINS",
    "VICTORY_CLASS_BITS",
    "VICTORY_F16_NEAREST",
    "VICTORY_FLOAT_LOOSE",
    "VICTORY_LOW_OR",
    "VICTORY_TYPED_FUSE",
    "VICTORY_LDS_BOUNDS",
    "VICTORY_SRV_GVN",
    "VICTORY_FAR_TREES_FENCE",
    "VICTORY_ROOT_POWERS",
    "VICTORY_FIRST_CASCADE",
    "VICTORY_LAST_STEP",
    "VICTORY_MEMORY_MARKS_ONCE",
    "VICTORY_BARRIER_PAIRS",
    "VICTORY_DXIL_FAST_MATH",
    "VICTORY_LEGACY_ZERO",
    "VICTORY_NORM_PRODUCTS",
    "VICTORY_GUARDED_WORK",
    "VICTORY_DECIDED_SELECTS",
    "VICTORY_JOINT_GUARDS",
    "VICTORY_METAL_CONSTANTS",
    "VICTORY_TYPED_INTEGER",
];

/// Translations remembered: more than one program's forms.
const KEPT: usize = 32;

thread_local! {
    static NOW: Cell<u32> = const { Cell::new(0) };
    /// The switches that gave the program up in this attempt.
    static LEFT: Cell<u32> = const { Cell::new(0) };
    static MADE: RefCell<Vec<([u8; 16], u32, u32)>> = const { RefCell::new(Vec::new()) };
}

/// An attempt begins.
pub(super) fn begin() {
    NOW.set(0);
    LEFT.set(0);
}

/// `switch` did something in this attempt.
pub(super) fn note(switch: u32) {
    NOW.set(NOW.get() | switch);
}

/// `switch` left the program as it was in this attempt: there was more in it
/// to look through than the switch may take.
pub(super) fn gave_up(switch: u32) {
    LEFT.set(LEFT.get() | switch);
}

/// The attempt gave `dxil`.
pub(super) fn made(dxil: &[u8]) {
    let Some(name) = name(dxil) else { return };
    MADE.with_borrow_mut(|made| {
        made.retain(|m| m.0 != name);
        if made.len() == KEPT {
            made.remove(0);
        }
        made.push((name, NOW.get(), LEFT.get()));
    });
}

/// The switches (bits, [`NAMES`]) that did something in `dxil`, one of the
/// last translations this thread made; 0 for any other.
pub fn of(dxil: &[u8]) -> u32 {
    let Some(name) = name(dxil) else { return 0 };
    MADE.with_borrow(|made| made.iter().find(|m| m.0 == name).map_or(0, |m| m.1)) & ((1 << NAMES.len()) - 1)
}

/// The switches (bits, [`NAMES`]) that were asked for `dxil`, one of the last
/// translations this thread made, and left the program as it was, for the
/// work it would have taken ([`gave_up`]); 0 for any other.
pub fn given_up(dxil: &[u8]) -> u32 {
    let Some(name) = name(dxil) else { return 0 };
    MADE.with_borrow(|made| made.iter().find(|m| m.0 == name).map_or(0, |m| m.2)) & ((1 << NAMES.len()) - 1)
}

/// For the tool that counts them (`super::both_forms_tests`): a read of title
/// memory that marks its page when no copy holds it was lowered. Kept beside
/// the notes, up to 255.
#[cfg(test)]
pub(super) fn read_mark() {
    if NOW.get() >> 24 != 255 {
        NOW.set(NOW.get() + (1 << 24));
    }
}

/// How many such reads `dxil` has.
#[cfg(test)]
pub(super) fn read_marks(dxil: &[u8]) -> u32 {
    let Some(name) = name(dxil) else { return 0 };
    MADE.with_borrow(|made| made.iter().find(|m| m.0 == name).map_or(0, |m| m.1 >> 24))
}

/// The hash in a DXIL container's head.
fn name(dxil: &[u8]) -> Option<[u8; 16]> {
    dxil.get(4..20)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each form keeps its own notes, whichever was made last.
    #[test]
    fn a_translation_has_its_own_attempts_notes() {
        let dxil = |n: u8| [n; 24];
        begin();
        note(OWN_LAMPS);
        note(CLASS_BITS);
        read_mark();
        read_mark();
        made(&dxil(1));
        begin();
        made(&dxil(2));
        begin();
        note(GUARD_CHAINS);
        assert_eq!([1, 2, 3].map(|n| of(&dxil(n))), [OWN_LAMPS | CLASS_BITS, 0, 0]);
        assert_eq!([1, 2, 3].map(|n| read_marks(&dxil(n))), [2, 0, 0]);
        // Made again, the later notes count.
        made(&dxil(1));
        assert_eq!(of(&dxil(1)), GUARD_CHAINS);
        // The oldest go.
        for n in 100..100 + KEPT as u8 {
            made(&dxil(n));
        }
        assert_eq!(of(&dxil(1)), 0);
        assert_eq!(of(&[]), 0);
        assert_eq!(NAMES.len() as u32, TYPED_INTEGER.trailing_zeros() + 1);
    }

    /// What gave a program up is kept with the attempt's translation as well,
    /// apart from what did something.
    #[test]
    fn a_translation_has_what_gave_it_up() {
        let dxil = |n: u8| [n; 24];
        begin();
        gave_up(LAST_STEP);
        note(LOW_OR);
        made(&dxil(1));
        begin();
        made(&dxil(2));
        assert_eq!([1, 2, 3].map(|n| (of(&dxil(n)), given_up(&dxil(n)))), [(LOW_OR, LAST_STEP), (0, 0), (0, 0)]);
    }
}
