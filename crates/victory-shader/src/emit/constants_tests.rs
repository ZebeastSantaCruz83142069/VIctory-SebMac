//! `Options::native_constants` (`VICTORY_METAL_CONSTANTS`): constants of a table or
//! the resource heap at a fixed offset are read as a constant buffer's, by the
//! rows a root constant buffer's always were (`Lower::constant_rows`), and
//! nothing else changes.
//!
//! The switch and most of these cases are from a patch sent to the project on
//! 26 December 2026 ("mac: VICTORY_METAL_CONSTANTS=1", ZverDVD-contributor).

use super::Options;
use super::halves_local_tests::{PROLOGUE, S_ENDPGM, V16_IS_32_TIMES_V0, native, store, vop1};
use crate::native::{NativeProgram, ResourceType, RootParam, RootType, UsedResource};
use crate::{io, ir, resource, structure};

/// `s_load_dwordx4 s[44:47], s[<base>:<base + 1>], <offset>`.
const fn load_v(base: u32, offset: u32) -> [u32; 2] {
    [0xF408_0B00 | base >> 1, 0xFA00_0000 | offset]
}

/// `s_buffer_load_dword{x1, x2, x4, x8} s<dst>, s[44:47], <offset>` (`log2`
/// of the count), offset by `soffset` (125: nothing).
const fn constants(dst: u32, log2: u32, offset: u32, soffset: u32) -> [u32; 2] {
    [0xF420_0016 | log2 << 18 | dst << 6, soffset << 25 | offset]
}
const NOTHING: u32 = 125;
/// The bit of a scalar load that reads past the caches.
const GLC: u32 = 1 << 16;
const S_DCACHE_INV: [u32; 2] = [0xF480_0000, 0xFA00_0000];

/// Each lane stores s12 to s19, made by `reads` from the view at `descriptor`.
fn program(descriptor: &[u32], reads: &[[u32; 2]]) -> NativeProgram {
    let mut w = PROLOGUE.to_vec();
    w.push(V16_IS_32_TIMES_V0);
    w.extend(descriptor);
    w.extend(reads.iter().flatten());
    for k in 0..8u8 {
        w.push(vop1(1, 0x01, u16::from(12 + k)));
        w.extend(store(1, 4 * u32::from(k)));
    }
    w.push(S_ENDPGM);
    // A constant buffer at dword 24 of the table, and the resource heap in a
    // user SGPR of its own (s1).
    let mut n = native(&w, 64, 0);
    n.used.push(UsedResource {
        kind: ResourceType::Cbv,
        root: RootType::Table,
        table_offset_dwords: 24,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 0,
        slot: 0,
    });
    n.layout.push(RootParam {
        root: RootType::ResourceHeap,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 1,
        user_data: 1,
        slot: 1,
    });
    n
}

fn made(native: &NativeProgram, native_constants: bool) -> Vec<u8> {
    let options = Options { host_wave32: true, view_marks: false, wide_loads: true, native_constants, ..Options::default() };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, native).expect("io");
    let none = crate::dxbc::Container { parts: Vec::new() };
    super::emit_with(&none, native, &p, &st, &io, &res, options).expect("translates").dxil
}

/// `s[44:47]` from the table, and from the heap itself (s[6:7] made of s1).
fn table() -> Vec<u32> {
    load_v(4, 0x60).to_vec()
}
fn heap() -> Vec<u32> {
    let mut w = vec![0xBE86_0301, 0xBE87_0380];
    w.extend(load_v(6, 0x460));
    w
}

#[test]
fn fixed_constants_are_a_constant_buffers() {
    for from in [table(), heap()] {
        for reads in [
            vec![constants(12, 3, 0x34, NOTHING)],
            vec![constants(12, 2, 0x10, NOTHING), constants(16, 2, 0x28, NOTHING)],
            (0..8).map(|k| constants(12 + k, 0, 0x100 - 12 * k, NOTHING)).collect(),
            // The last that a constant view shows.
            vec![constants(12, 3, 0xFFE0, NOTHING)],
        ] {
            let n = program(&from, &reads);
            assert_ne!(made(&n, false), made(&n, true));
        }
    }
}

/// What the program works out, reads past the caches, reads again after it
/// emptied one, or reads past what a constant view shows, stays as it was.
#[test]
fn other_constants_stay_as_they_were() {
    let mut coherent = constants(12, 3, 0, NOTHING);
    coherent[0] |= GLC;
    for (what, reads) in [
        ("an offset of its own", vec![constants(12, 3, 0, 1)]),
        ("past the view", vec![constants(12, 3, 0xFFF0, NOTHING)]),
        ("coherent", vec![coherent]),
        ("read again", vec![constants(12, 2, 0, NOTHING), S_DCACHE_INV, constants(16, 2, 0x10, NOTHING)]),
    ] {
        let n = program(&table(), &reads);
        assert!(made(&n, false) == made(&n, true), "{what}");
    }
}
