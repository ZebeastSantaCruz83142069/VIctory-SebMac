//! A number's class asked by one integer compare (`lower::class_bits`,
//! `Options::class_bits`): the compare says what the class masks say for the
//! operands' bits, and the translation tests show which instructions take it
//! and that every other translation is the one without the switch, byte for
//! byte. What Metal makes of it is `victory-gpu`'s test
//! (`classes_by_bits_are_the_classes`).

use super::bitcode::pred;
use super::fast_math_tests::lowered;
use super::lower::Mac;
use super::lower::class_bits::{TAKEN, form};
use super::test_programs::CLASS_MASKS;
use crate::gfx10;

/// The class of the number of bits `x`, as the console numbers them.
fn class(x: u32, f16: bool) -> u32 {
    let (sign, infinity, quiet, normal) = if f16 { (0x8000, 0x7C00, 0x7E00, 0x0400) } else { (0x8000_0000, 0x7F80_0000, 0x7FC0_0000, 0x0080_0000) };
    let (negative, size) = (x & sign != 0, x & (sign - 1));
    if size > infinity {
        return u32::from(size >= quiet);
    }
    let positive = if size == infinity {
        9
    } else if size >= normal {
        8
    } else if size > 0 {
        7
    } else {
        6
    };
    if negative { 11 - positive } else { positive }
}

/// What the compare of [`form`] says of the number of bits `x`.
fn answer((p, with): (u8, u32), x: u32, f16: bool) -> bool {
    let size = x & if f16 { 0x7FFF } else { 0x7FFF_FFFF };
    match p {
        pred::EQ => size == with,
        pred::IUGT => size > with,
        pred::IUGE => size >= with,
        pred::IULT => size < with,
        other => panic!("predicate {other}"),
    }
}

#[test]
fn the_compare_is_the_class_of_every_half() {
    let mut known = Vec::new();
    for mask in 0..0x400 {
        let Some(short) = form(mask, true) else { continue };
        known.push(mask);
        for x in 0..=0xFFFF {
            assert_eq!(answer(short, x, true), mask >> class(x, true) & 1 != 0, "mask {mask:#x} of {x:#06x}");
        }
    }
    known.sort_unstable();
    let mut want = CLASS_MASKS;
    want.sort_unstable();
    assert_eq!(known, want);
}

/// The ends of every class, and numbers between them.
#[test]
fn the_compare_is_the_class_of_a_float() {
    let ends = [0u32, 1, 0x007F_FFFF, 0x0080_0000, 0x3F80_0000, 0x7F7F_FFFF, 0x7F80_0000, 0x7F80_0001, 0x7FBF_FFFF, 0x7FC0_0000, 0x7FFF_FFFF];
    let spread = (0..=u32::MAX).step_by(4_099);
    for x in ends.into_iter().flat_map(|x| [x, x | 0x8000_0000]).chain(spread) {
        for mask in CLASS_MASKS {
            let short = form(mask, false).expect("known");
            assert_eq!(answer(short, x, false), mask >> class(x, false) & 1 != 0, "mask {mask:#x} of {x:#010x}");
        }
    }
}

/// Bits of a mask past the ten classes say nothing.
#[test]
fn a_mask_is_its_low_ten_bits() {
    for f16 in [false, true] {
        for mask in CLASS_MASKS {
            assert_eq!(form(mask | 0xFFFF_FC00, f16), form(mask, f16));
        }
        assert!([0, 0x001, 0x002, 0x004, 0x200, 0x3FF, 0x0F0].iter().all(|&m| form(m, f16).is_none()));
    }
}

fn on() -> Mac {
    Mac { class_bits: true, ..Mac::default() }
}

/// VOP3 `v_cmp_class` (`op`) vcc_lo, v1, `mask`, and v0 = its bit; `more`: the
/// modifiers of the first word and of the second.
fn asks(op: u32, mask: u32, more: [u32; 2]) -> Vec<u32> {
    vec![0xD400_006A | op << 16 | more[0], 0x101 | 255 << 9 | more[1], mask, STORE_VCC[0], STORE_VCC[1]]
}

const F32: u32 = 0x88;
const F16: u32 = 0x8F;
/// `v_cndmask_b32 v0, 0, 1, vcc_lo` (VOP3).
const STORE_VCC: [u32; 2] = [0xD501_0000, 0x80 | 0x81 << 9 | 0x6A << 18];
/// `v_mov_b32 v5, mask`, before [`FROM_V5`] or [`CMPX_FROM_V5`].
const MASK_TO_V5: u32 = 0x7E0A_02FF;
/// `v_cmp_class_f32 vcc_lo, v1, v5`; `v_cmpx_class_f32 v1, v5`; and
/// `v_cmp_class_f32 vcc_lo, v1, v2`, whose mask is a root constant.
const FROM_V5: u32 = 0x7D10_0B01;
const CMPX_FROM_V5: u32 = 0x7D30_0B01;
const FROM_V2: u32 = 0x7D10_0501;

#[test]
fn the_test_programs_are_what_their_comments_say() {
    let text = |words: &[u32]| {
        let code: Vec<u8> = words.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = gfx10::decode(&code).expect("decodes");
        insts[..insts.len() - 1].iter().map(|i| i.name().expect("a name")).collect::<Vec<_>>()
    };
    assert_eq!(text(&asks(F32, 0x204, [0; 2])), ["v_cmp_class_f32", "v_cndmask_b32"]);
    assert_eq!(text(&asks(F16, 0x204, [0; 2])), ["v_cmp_class_f16", "v_cndmask_b32"]);
    assert_eq!(text(&[MASK_TO_V5, 0x204, FROM_V5]), ["v_mov_b32", "v_cmp_class_f32"]);
    assert_eq!(text(&[CMPX_FROM_V5]), ["v_cmpx_class_f32"]);
    assert_eq!(text(&[FROM_V2]), ["v_cmp_class_f32"]);
}

/// The known masks, as a literal, from a register that holds a constant and
/// in the form that narrows EXEC, of floats and halves, with abs and neg: all
/// shorter by the class worked out.
#[test]
fn a_known_mask_takes_fewer_instructions() {
    let store = STORE_VCC;
    for mask in CLASS_MASKS {
        for (what, body) in [
            ("f32", asks(F32, mask, [0; 2])),
            ("f32 of -|v1|", asks(F32, mask, [1 << 8, 1 << 29])),
            ("f16", asks(F16, mask, [0; 2])),
            ("f16 of the high half, negated", asks(F16, mask, [1 << 11, 1 << 29])),
            ("a mask from a register", vec![MASK_TO_V5, mask, FROM_V5, store[0], store[1]]),
            // v0 = v3 where the class is asked for.
            ("cmpx", vec![MASK_TO_V5, mask, 0x7E00_0304, CMPX_FROM_V5, 0x7E00_0303]),
        ] {
            let [off, short] = [Mac::default(), on()].map(|mac| lowered(&body, mac).shape.instructions);
            assert!(short + 15 <= off, "{what}, mask {mask:#x}: {off} -> {short}");
        }
    }
}

/// The GPU tests' program asks every one of its 65 questions in the short
/// form with the switch (`v_cmpx` ones too), and none without it.
#[test]
fn the_gpu_tests_program_takes_the_short_form_everywhere() {
    for (class_bits, want) in [(false, 0), (true, 13 * CLASS_MASKS.len() as u32)] {
        TAKEN.set(0);
        super::test_programs::classes(super::Options { class_bits, ..Default::default() }).expect("translated");
        assert_eq!(TAKEN.get(), want);
    }
}

/// Masks that tell the signs or the NaNs apart, masks that are no constant
/// and other compares translate as without the switch.
#[test]
fn every_other_compare_translates_as_without_the_switch() {
    let store = STORE_VCC;
    let mut bodies: Vec<(String, Vec<u32>)> = [0u32, 0x001, 0x002, 0x004, 0x200, 0x0F0, 0x3FF, 0x205]
        .into_iter()
        .flat_map(|mask| [F32, F16].map(|op| (format!("mask {mask:#x}, op {op:#x}"), asks(op, mask, [0; 2]))))
        .collect();
    bodies.push(("a mask from a root constant".into(), vec![FROM_V2, store[0], store[1]]));
    // v_cmp_lt_f32 vcc_lo, v1, v2.
    bodies.push(("another compare".into(), vec![0x7C02_0501, store[0], store[1]]));
    for (what, body) in bodies {
        assert!(lowered(&body, on()).dxil == lowered(&body, Mac::default()).dxil, "{what}");
    }
}
