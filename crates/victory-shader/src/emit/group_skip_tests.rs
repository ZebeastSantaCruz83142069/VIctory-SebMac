//! Group skips (`Options::halves_group_skip`; `walk`, "Group skips"): a
//! skip the walk would leave out is kept as a branch the whole thread group
//! takes together. The translation tests run on any host. With
//! `VICTORY_DXIL_OUT=<folder>` they also write each program, walked and
//! group-skipped, with what the console stores, for a run on the GPU through
//! Metal Shader Converter (`<name>.dxil`, `<name>.desc` as
//! `tools/metal/msc-probes` reads them, `<name>.expect`: one dword a thread).
//!
//! The programs have the shape of the title's ray chain (`922e1d0ee1e19a85`,
//! `be6ce5d849d51127`): inside an `if` only some lanes take, a whole-wave
//! count (`s_or_saveexec_b64 s, -1`), the `if`'s lane count and its first
//! lane's value read with `v_readfirstlane_b32`, so the walk hands them over
//! across the halves with group barriers.

use super::halves_local_tests::{PROLOGUE, S_ENDPGM, V16_IS_32_TIMES_V0, native, sop1, store};
use super::lower::{self, HalvesLocal, Mac};
use super::walk;
use crate::{io, ir, resource, structure};

const EXEC: u8 = 126;
/// `v_mov_b32 v1, 0`.
const V1_IS_0: u32 = 0x7E02_0280;

/// `whole_wave_tests`' body without its last instruction (EXEC back): in
/// the lanes of EXEC (the `if`'s), v1 takes `first * 256 + count`, where
/// `count` is the number of those lanes and `first` the lowest one's thread
/// id, read through whole-wave code.
const CORE: [u32; 9] = [
    sop1(18, 0x25, 193), // s_or_saveexec_b64 s[18:19], -1
    0xD501_0002,
    0x004A_0080,          // v_cndmask_b32 v2, 0, v0, s[18:19]
    sop1(EXEC, 0x04, 18), // s_mov_b64 exec, s[18:19]
    sop1(12, 0x10, 18),   // s_bcnt1_i32_b64 s12, s[18:19]
    0x7E1A_0502,          // v_readfirstlane_b32 s13, v2
    0x8F0D_880D,          // s_lshl_b32 s13, s13, 8
    0x800D_0C0D,          // s_add_u32 s13, s13, s12
    0x7E02_020D,          // v_mov_b32 v1, s13
];

/// Which lanes an `if` keeps: `v_cmpx_lt_u32 exec, k, v0` (thread ids
/// above `k`) or `v_cmpx_gt_u32 exec, k, v0` (below `k`); `k` up to 64.
#[derive(Clone, Copy, Debug)]
pub(super) enum Lanes {
    Above(u32),
    Below(u32),
}

impl Lanes {
    fn word(self) -> u32 {
        match self {
            Lanes::Above(k) => 0x7DA2_0000 | (128 + k),
            Lanes::Below(k) => 0x7DA8_0000 | (128 + k),
        }
    }

    fn holds(self, t: u32) -> bool {
        match self {
            Lanes::Above(k) => t > k,
            Lanes::Below(k) => t < k,
        }
    }
}

/// `s_cbranch_execz` over `n` words.
const fn execz(n: u32) -> u32 {
    0xBF88_0000 | n
}

const fn save(s: u8) -> u32 {
    sop1(s, 0x04, EXEC) // s_mov_b64 s[s:s+1], exec
}

const fn back(s: u8) -> u32 {
    sop1(EXEC, 0x04, s) // s_mov_b64 exec, s[s:s+1]
}

/// Every lane's v1 is 0, then the program's middle, then every lane stores
/// v1 (at its thread id times 32).
fn program(middle: &[u32]) -> Vec<u32> {
    let mut w = PROLOGUE.to_vec();
    w.extend([V16_IS_32_TIMES_V0, V1_IS_0]);
    w.extend(middle);
    w.extend(store(1, 0));
    w.push(S_ENDPGM);
    w
}

/// One `if`: `CORE` in its lanes.
fn one_if(lanes: Lanes) -> Vec<u32> {
    let mut m = vec![save(2), lanes.word(), execz(CORE.len() as u32)];
    m.extend(CORE);
    m.push(back(2));
    program(&m)
}

/// An `if` in an `if`: `CORE` in the lanes of both. Two skips, one inside
/// the other, with the hand-overs' barriers in the inner one.
fn nested(outer: Lanes, inner: Lanes) -> Vec<u32> {
    let inside = 3 + CORE.len() as u32 + 1;
    let mut m = vec![save(2), outer.word(), execz(inside)];
    m.extend([save(6), inner.word(), execz(CORE.len() as u32)]);
    m.extend(CORE);
    m.push(back(6));
    m.push(back(2));
    program(&m)
}

/// [`one_if`] twice round a loop the group goes round together
/// (`s_mov_b32 s20, 0` ... `s_add_u32 s20, s20, 1`, `s_cmp_lt_u32 s20, 2`,
/// `s_cbranch_scc1`): the kept branch is on a cycle. The same values.
fn looped(lanes: Lanes) -> Vec<u32> {
    let mut m = vec![sop1(20, 0x03, 128)];
    let mut body = vec![save(2), lanes.word(), execz(CORE.len() as u32)];
    body.extend(CORE);
    body.push(back(2));
    let n = body.len() as u32;
    m.extend(body);
    m.extend([0x8014_8114, 0xBF0A_8214, 0xBF85_0000 | (0x1_0000 - (n + 3))]);
    program(&m)
}

/// What the console stores for a group of `threads` threads: in each wave
/// of 64, the lanes of `lanes` (and of `inner`, if any) store
/// `first * 256 + count` of them, every other lane 0.
pub(super) fn console(threads: u32, lanes: Lanes, inner: Option<Lanes>) -> Vec<u32> {
    let mut out = vec![0; threads as usize];
    for wave in 0..threads.div_ceil(64) {
        let ids = 64 * wave..(64 * wave + 64).min(threads);
        let kept: Vec<u32> = ids
            .filter(|&t| lanes.holds(t) && inner.is_none_or(|i| i.holds(t)))
            .collect();
        if let Some(&first) = kept.first() {
            for &t in &kept {
                out[t as usize] = first * 256 + kept.len() as u32;
            }
        }
    }
    out
}

fn mac() -> Mac {
    Mac {
        exchange: true,
        walk: true,
        whole_wave: true,
        ..Mac::default()
    }
}

/// The parts of a lowering of `stages` as the walk tests have them, on a
/// host of 32-lane waves.
fn parts<'a>(
    native: &'a crate::native::NativeProgram,
    (p, st, io, res): walk::Stages<'a>,
    reads: bool,
    mac: Mac,
) -> lower::Parts<'a> {
    lower::Parts {
        native,
        p,
        st,
        io,
        res,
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
        halves_local: HalvesLocal { reads, lds: false },
        mac,
        host_wave32: true,
    }
}

/// `words` as a wave64 compute program of one row of `threads`, translated
/// on a host of 32-lane waves as `emit` does with the walk, with group
/// skips or without; and how many branches it kept as group skips.
fn translated(
    words: &[u32],
    threads: u32,
    group_skip: bool,
) -> Result<(lower::Lowered, usize), crate::ShaderError> {
    translated_with(words, threads, group_skip, mac())
}

/// [`translated`] with the Mac line's settings `mac`.
fn translated_with(
    words: &[u32],
    threads: u32,
    group_skip: bool,
    mac: Mac,
) -> Result<(lower::Lowered, usize), crate::ShaderError> {
    let native = native(words, threads, 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, &native).expect("io::raise");
    let lower = |stages: walk::Stages<'_>, reads: bool, plan: Option<&super::lockstep::Plan>| {
        lower::lower_with(&parts(&native, stages, reads, mac), None, plan)
    };
    let start = (&p, &st, &io, &res);
    // Include the same scalar-copy proof as the local translator. The
    // tiled-count case below requires it and checks the failed proof too.
    let copies = std::cell::Cell::new(false);
    let made = walk::open_with(&native, start, true, group_skip, Some(&copies), lower)
        .ok_or(crate::ShaderError::Unsupported { offset: 0, what: "not walked" })?;
    Ok((made, walk::GROUPED.get()))
}

/// The programs, with what the console stores: the `if`'s lanes in both
/// console waves of a group of 128, in the first only (the second wave64
/// has none), in the second only, in neither; nested `if`s; a loop.
pub(super) fn cases() -> Vec<(String, Vec<u32>, Lanes, Option<Lanes>)> {
    let mut all = Vec::new();
    for lanes in [Lanes::Above(29), Lanes::Below(40), Lanes::Above(63), Lanes::Below(0), Lanes::Above(64)] {
        all.push((format!("if_{lanes:?}"), one_if(lanes), lanes, None));
        all.push((format!("loop_{lanes:?}"), looped(lanes), lanes, None));
    }
    for (outer, inner) in [
        (Lanes::Above(29), Lanes::Below(40)),
        (Lanes::Above(63), Lanes::Below(10)),
        (Lanes::Below(40), Lanes::Above(50)),
        (Lanes::Above(10), Lanes::Above(63)),
    ] {
        all.push((format!("nested_{outer:?}_{inner:?}"), nested(outer, inner), outer, Some(inner)));
    }
    all
}

/// The model the GPU run checks against is the console's rule.
#[test]
fn the_console_model_counts_each_wave64_alone() {
    let out = console(128, Lanes::Above(29), None);
    assert_eq!(out[29], 0);
    assert_eq!(out[30], 30 * 256 + 34);
    assert_eq!(out[64], 64 * 256 + 64);
    let out = console(128, Lanes::Below(40), None);
    assert_eq!((out[0], out[39], out[40], out[64]), (40, 40, 0, 0));
    assert!(console(128, Lanes::Below(0), None).iter().all(|&v| v == 0));
    let out = console(128, Lanes::Above(10), Some(Lanes::Above(63)));
    assert_eq!((out[11], out[63], out[64], out[127]), (0, 0, 64 * 256 + 64, 64 * 256 + 64));
}

/// The hand-encoded programs decode to what their comments say.
#[test]
fn the_group_skip_programs_are_what_their_comments_say() {
    let text = |words: &[u32]| {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&code).expect("decodes");
        insts.iter().map(|i| i.text(true)).collect::<Vec<_>>().join("\n")
    };
    let all = text(&nested(Lanes::Above(29), Lanes::Below(40)));
    for want in [
        "s_mov_b64 s[2:3], exec\nv_cmpx_lt_u32 exec, 29, v0\ns_cbranch_execz",
        "s_mov_b64 s[6:7], exec\nv_cmpx_gt_u32 exec, 40, v0\ns_cbranch_execz",
        "s_or_saveexec_b64 s[18:19], -1",
        "v_mov_b32 v1, s13\ns_mov_b64 exec, s[6:7]\ns_mov_b64 exec, s[2:3]",
    ] {
        assert!(all.contains(want), "{want:?} not in:\n{all}");
    }
    let looped = text(&looped(Lanes::Above(29)));
    assert!(looped.contains("s_add_u32 s20, s20, 1\ns_cmp_lt_u32 s20, 2\ns_cbranch_scc1"), "{looped}");
}

/// With the switch every skip the walk opens is kept as a group branch:
/// the program translates without half-local reads, in 32-lane halves,
/// with two group barriers more for each kept branch (its decision) and
/// its hand-overs still made; without it, the walked form as before.
#[test]
fn the_walks_skips_are_kept_as_group_branches() {
    for (name, words, ..) in cases() {
        for threads in [64, 128] {
            let (walked, none) = translated(&words, threads, false).unwrap_or_else(|e| panic!("{name}: walked: {e}"));
            assert_eq!(none, 0, "{name}");
            let (grouped, kept) =
                translated(&words, threads, true).unwrap_or_else(|e| panic!("{name}, {threads}: grouped: {e}"));
            let skips = if name.starts_with("nested") { 2 } else { 1 };
            assert_eq!(kept, skips, "{name}, {threads} threads: kept branches");
            assert_eq!(grouped.wave_size, Some(32), "{name}");
            assert_ne!(grouped.dxil, walked.dxil, "{name}, {threads} threads");
            assert!(grouped.exchanges >= walked.exchanges, "{name}: {} against {}", grouped.exchanges, walked.exchanges);
            assert!(
                grouped.barriers >= walked.barriers + 2 * skips,
                "{name}, {threads} threads: {} barriers against {}",
                grouped.barriers,
                walked.barriers
            );
        }
    }
}

/// The extra store keeps a scalar live across this branch. A temporary
/// clobber and restore can still use the exact lane count inside the if.
/// An actual change must refuse the walk, including its group form.
#[test]
fn scalar_copy_allows_an_exact_tiled_count() {
    let words = |restore| {
        let mut m = vec![
            sop1(8, 0x03, 129), // s8 = 1
            save(2),
            Lanes::Above(29).word(),
            execz(CORE.len() as u32 + 3),
            sop1(9, 0x03, 8),   // s9 = s8
            sop1(8, 0x03, 128), // s8 = 0
        ];
        m.extend(CORE);
        m.extend([
            sop1(8, 0x03, if restore { 9 } else { 128 }),
            back(2),
            0x7E06_0208, // v_mov_b32 v3, s8
        ]);
        m.extend(store(3, 4));
        program(&m)
    };
    for threads in [64, 128] {
        for grouped in [false, true] {
            let (made, kept) = translated(&words(true), threads, grouped).expect("exact count");
            assert_eq!(kept, usize::from(grouped));
            assert_eq!(made.wave_size, Some(32));
            assert!(made.exchanges > 0);
            assert!(translated(&words(false), threads, grouped).is_err());
        }
    }
}

/// Wave 0 would skip the entire region. Wave 1 needs it. Walking both
/// restores s8 exactly, but writes 1 to wave 0's v5[40] even with EXEC
/// empty. A subsequent write of lane 41 does not hide that extra write.
#[test]
fn a_restored_scalar_must_not_expose_a_spill_from_a_skipped_wave() {
    let named = [
        Lanes::Above(40).word(),
        0x7E0A_0280, // v_mov_b32 v5, 0 under a guard excluding lane 40
        0xD760_0007, 0x0001_5105, // v_readlane_b32 s7, v5, 40
        0x7E0A_0207, // v_mov_b32 v5, s7
    ];
    let cases: [(&[u32], bool); 4] = [
        (&[], false),
        (&named, false),
        (&[0xD761_0005, 0x0001_5208], false), // v_writelane_b32 v5, s8, 41
        (&[0x7E0A_0280], true),               // v_mov_b32 v5, 0
    ];
    for (tail, safe) in cases {
        let mut m = vec![
            0x7E0A_0280, // v_mov_b32 v5, 0
            sop1(8, 0x03, 129),
            save(2),
            Lanes::Above(63).word(),
            execz(CORE.len() as u32 + 5),
            0xD761_0005, 0x0001_5008, // v_writelane_b32 v5, s8, 40
            sop1(8, 0x03, 128),
        ];
        m.extend(CORE);
        m.extend([
            0xD760_0008, 0x0001_5105, // v_readlane_b32 s8, v5, 40
            back(2),
            0x7E06_0208, // v_mov_b32 v3, s8
        ]);
        m.extend(store(3, 4));
        m.extend_from_slice(tail);
        m.extend(store(5, 8));
        let n = native(&program(&m), 128, 0);
        let p = ir::build(&n.code, n.wave64, n.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        assert_eq!(st.restored.len(), 1);
        let wanted = vec![true; p.blocks.len()];
        for keep in [false, true] {
            let (q, skips) = ir::walk::walked_with(&p, &wanted, Some(&st.restored), keep).unwrap();
            assert_eq!(skips.len(), 1);
            let mut grouped = vec![false; q.blocks.len()];
            grouped[skips[0].at] = keep;
            let st = structure::structure_lockstep(&q, &grouped).unwrap();
            assert_eq!(walk::idle(&q, &st, &skips, true), safe, "keep={keep} tail={tail:x?}");
        }
    }
}

/// With [`Mac::site_slots`] (`Options::halves_site_slots`, from macbox-gdk
/// a7b3583) a kept branch in a block on no cycle hands the group's decision
/// over through slots of its own and leaves out the barrier after its
/// loads: one group barrier fewer for each kept branch, the hand-overs
/// still made. A kept branch on a cycle (the `loop_` programs) shares its
/// slots and keeps both barriers: the same translation, byte for byte.
#[test]
fn a_kept_branch_on_no_cycle_takes_slots_of_its_own() {
    let sited = Mac { site_slots: true, ..mac() };
    for (name, words, ..) in cases() {
        for threads in [64, 128] {
            let (shared, kept) =
                translated(&words, threads, true).unwrap_or_else(|e| panic!("{name}, {threads}: shared: {e}"));
            let (own, kept_own) = translated_with(&words, threads, true, sited)
                .unwrap_or_else(|e| panic!("{name}, {threads}: own slots: {e}"));
            assert_eq!(kept_own, kept, "{name}, {threads} threads: kept branches");
            if name.starts_with("loop") {
                assert_eq!(own.dxil, shared.dxil, "{name}, {threads} threads: a branch on a cycle changed");
                continue;
            }
            assert_eq!(own.wave_size, Some(32), "{name}");
            assert_eq!(own.exchanges, shared.exchanges, "{name}, {threads} threads: hand-overs");
            assert_eq!(
                own.barriers + kept,
                shared.barriers,
                "{name}, {threads} threads: one barrier fewer for each kept branch"
            );
            assert_ne!(own.dxil, shared.dxil, "{name}, {threads} threads");
        }
    }
}

/// Without [`Mac::site_slots`] nothing asks which blocks are on a cycle:
/// the walked form, which keeps no branch, is the same with it, byte for
/// byte.
#[test]
fn own_slots_change_nothing_where_no_branch_is_kept() {
    let sited = Mac { site_slots: true, ..mac() };
    for (name, words, ..) in cases() {
        let (plain, _) = translated(&words, 128, false).unwrap_or_else(|e| panic!("{name}: walked: {e}"));
        let (with, kept) =
            translated_with(&words, 128, false, sited).unwrap_or_else(|e| panic!("{name}: walked, own slots: {e}"));
        assert_eq!(kept, 0, "{name}");
        assert_eq!(with.dxil, plain.dxil, "{name}");
    }
}

/// Without the switch [`walk::open_with`] is [`walk::open`]: the same
/// translation, bit for bit.
#[test]
fn without_the_switch_the_walk_is_as_it_was() {
    for (name, words, ..) in cases() {
        let native = native(&words, 128, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let start = (&p, &st, &io, &res);
        let old = walk::open(&native, start, true, |s, r| lower::lower(&parts(&native, s, r, mac()))).expect("walked");
        let (new, kept) = translated(&words, 128, false).expect("walked");
        assert_eq!(kept, 0, "{name}");
        assert_eq!(old.dxil, new.dxil, "{name}");
    }
}

/// With `VICTORY_DXIL_OUT=<folder>`: each program for a group of 128,
/// walked (`gs_<case>_walked`) and group-skipped (`gs_<case>_grouped`), with
/// its root parameters and the console's values, for the GPU run. Without
/// the variable the test checks nothing more and passes.
#[test]
fn writes_the_group_skip_programs_for_the_gpu_run() {
    let Some(dir) = std::env::var_os("VICTORY_DXIL_OUT") else {
        return;
    };
    let dir = std::path::Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    let threads = 128;
    let mut list = String::new();
    for (name, words, lanes, inner) in cases() {
        let expect: Vec<u8> = console(threads, lanes, inner).iter().flat_map(|v| v.to_le_bytes()).collect();
        // `sited`: grouped with `Mac::site_slots`, a kept branch's own slots.
        let sited = Mac { site_slots: true, ..mac() };
        for (mode, group_skip, mac) in [("walked", false, mac()), ("grouped", true, mac()), ("sited", true, sited)] {
            let (l, _) = translated_with(&words, threads, group_skip, mac).unwrap();
            assert!(l.root_srvs.is_empty() && l.root_uavs.is_empty(), "{name}: root views");
            let dwords = l.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0).next_multiple_of(4);
            let file = format!("gs_{name}_{mode}");
            let desc = format!(
                "threads {threads} 1 1\nparam constants user_data 0 {} {dwords}\n",
                super::USER_DATA_SPACE
            );
            std::fs::write(dir.join(format!("{file}.dxil")), &l.dxil).unwrap();
            std::fs::write(dir.join(format!("{file}.desc")), desc).unwrap();
            std::fs::write(dir.join(format!("{file}.expect")), &expect).unwrap();
            list += &file;
            list += "\n";
        }
    }
    std::fs::write(dir.join("group_skip.list"), list).unwrap();
}
