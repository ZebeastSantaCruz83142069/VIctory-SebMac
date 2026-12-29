//! `VICTORY_FIRST_ACTIVE_LANE` (`lower::first_active`): compute programs of
//! 32-lane console waves, translated with and without it and run by a whole
//! thread group on the lane-by-lane interpreter (`bitcode::simt`). After
//! WinMac 7303f0d9's tests, GPL-3.0-or-later.

use super::bitcode::simt;
use super::halves_local_tests::{PROLOGUE, S_ENDPGM, V16_IS_32_TIMES_V0, native, store};
use super::lower;
use crate::{io, ir, resource, structure};

/// What each of `threads` threads stores where the program runs `narrow`,
/// reads the first lane's thread id and turns every lane on again; and the
/// DXIL.
fn first_lane(narrow: &[u32], threads: u32, first_active: bool) -> (Vec<u32>, Vec<u8>) {
    let mut w = PROLOGUE.to_vec();
    w.push(V16_IS_32_TIMES_V0);
    w.extend(narrow);
    w.extend([
        0x7E18_0500, // v_readfirstlane_b32 s12, v0
        0xBEFE_03C1, // s_mov_b32 exec_lo, -1
        0x7E0A_020C, // v_mov_b32 v5, s12
    ]);
    w.extend(store(5, 0));
    w.push(S_ENDPGM);
    let mut native = native(&w, threads, 0);
    native.wave64 = false;
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, &native).expect("io::raise");
    simt::arm(true);
    let made = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
        view_marks: false,
        atomic_locks: false,
        atomic_lock_rounds: false,
        atomic_umax: false,
        bias_as_gradients: false,
        narrow_waves: false,
        halves_local: Default::default(),
        mac: lower::Mac { first_active, ..Default::default() },
        host_wave32: true,
    })
    .expect("translated");
    let ran = simt::take(&made.dxil);
    simt::arm(false);
    let ran = ran.expect("the program was run");
    let events = ran.forward.expect("ran");
    let mut out = vec![None; threads as usize];
    // `rawBufferStore(140, handle, index, element offset, value, ...)`
    for (name, args) in &events {
        assert!(name.starts_with("rawBufferStore"), "{name}");
        assert!(out[(args[2] / 32) as usize].replace(args[4] as u32).is_none(), "two stores at {}", args[2]);
    }
    (out.into_iter().map(|x| x.expect("stored")).collect(), made.dxil)
}

/// Lanes 0 to 4 turned off with no branch: the console reads lane 5, and so
/// does the translation with the switch; without it every lane gets lane 0's
/// value, a lane the program had turned off.
#[test]
fn a_first_lane_read_under_a_narrowed_exec_is_of_the_first_lane_still_on() {
    let from_5 = [0x7DA2_0084]; // v_cmpx_lt_u32 4, v0
    assert_eq!(first_lane(&from_5, 32, true).0, [5; 32]);
    assert_eq!(first_lane(&from_5, 32, false).0, [0; 32]);
}

/// Each wave has its own first lane: in the second of two every lane is on.
#[test]
fn each_wave_reads_its_own_first_lane() {
    let from_5 = [0x7DA2_0084]; // v_cmpx_lt_u32 4, v0
    let want: Vec<u32> = (0..64).map(|t| if t < 32 { 5 } else { 32 }).collect();
    assert_eq!(first_lane(&from_5, 64, true).0, want);
}

/// With no lane left on it reads what it did without the switch, and with
/// none turned off the translation is the same bytes.
#[test]
fn a_first_lane_read_with_no_lane_or_every_lane_on_is_as_without_the_switch() {
    let none = [0x7DA2_00C0]; // v_cmpx_lt_u32 64, v0
    assert_eq!(first_lane(&none, 32, true).0, first_lane(&none, 32, false).0);
    assert!(first_lane(&[], 32, true) == first_lane(&[], 32, false), "the same bytes");
}
