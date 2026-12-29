//! Lane pairs (`Options::lane_pairs`, `emit::pairs`, `bitcode::pairs`). Each
//! program is translated in every form and run by a whole thread group on the
//! lane-by-lane interpreter (`bitcode::simt`): in lane pairs it must store
//! what the console's waves of 64 store.

use super::bitcode::simt;
use super::group_skip_tests::{cases, console};
use super::halves_local_tests::native;
use super::lower::{self, HalvesLocal, Mac};
use super::{lockstep, walk};
use crate::{io, ir, native::StageIo, resource, structure};

/// How a program is translated.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    /// For a host of 64-lane waves: the console's own.
    Whole,
    /// Two halves handing each other what the wave has in common.
    Halves,
    /// Two console lanes to a thread.
    Pairs,
}

/// `words` as a wave64 compute program of one row of `threads`, in `form`,
/// and what its thread group does.
fn ran(words: &[u32], threads: u32, form: Form) -> Result<(lower::Lowered, simt::Ran), String> {
    ran_with(words, threads, 0, form)
}

/// [`ran`] with `lds` bytes of group memory.
fn ran_with(words: &[u32], threads: u32, lds: u32, form: Form) -> Result<(lower::Lowered, simt::Ran), String> {
    let native = native(words, threads, lds);
    let p = ir::build(&native.code, native.wave64, native.vgprs).map_err(|e| format!("ir: {e}"))?;
    let st = structure::structure(&p).map_err(|e| format!("structure: {e}"))?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).map_err(|e| format!("track: {e}"))?;
    let io = io::raise(&p, &native).map_err(|e| format!("io: {e}"))?;
    let mac = match form {
        Form::Halves => Mac { exchange: true, walk: true, whole_wave: true, ..Mac::default() },
        _ => Mac::default(),
    };
    let parts = |(p, st, io, res): walk::Stages<'_>, reads: bool, plan: Option<&lockstep::Plan>| {
        lower::lower_with(
            &lower::Parts {
                native: &native,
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
                host_wave32: form == Form::Halves,
            },
            None,
            plan,
        )
    };
    simt::arm(true);
    let made = match form {
        Form::Whole => parts((&p, &st, &io, &res), false, None).map_err(|e| e.to_string()),
        Form::Halves => match walk::open_with(&native, (&p, &st, &io, &res), true, true, None, &parts) {
            Some(l) => Ok(l),
            None => parts((&p, &st, &io, &res), false, None).map_err(|e| e.to_string()),
        },
        Form::Pairs => {
            let StageIo::Cs(cs) = &native.io else { unreachable!() };
            let input = super::EmitInput {
                c: &crate::dxbc::Container { parts: Vec::new() },
                native: &native,
                p: &p,
                st: &st,
                io: &io,
                res: &res,
            };
            lockstep::whole_program(&input, cs, threads, None).ok_or("no plan".to_owned()).and_then(|(st, res, mut plan)| {
                plan.pairs = true;
                parts((&p, &st, &io, &res), false, Some(&plan)).map_err(|e| e.to_string())
            })
        }
    };
    let made = made.inspect_err(|_| simt::arm(false))?;
    let ran = simt::take(&made.dxil);
    simt::arm(false);
    Ok((made, ran.ok_or("the program was not run")?))
}

/// The dwords stored at each thread's place (its id times 32), by thread.
fn stored(ran: &simt::Ran, threads: u32) -> Vec<Option<u32>> {
    let events = ran.forward.as_ref().expect("ran");
    assert_eq!(Ok(events), ran.backward.as_ref(), "the order of the waves changes what is stored");
    let mut out = vec![None; threads as usize];
    for (name, args) in events {
        assert!(name.starts_with("rawBufferStore"), "{name}");
        let (at, x) = (args[2], args[4] as u32);
        assert_eq!(at % 32, 0, "{at}");
        assert!(out[(at / 32) as usize].replace(x).is_none(), "two stores at {at}");
    }
    out
}

/// The interpreter is the console's rule for programs run as the console
/// runs them, and the halves' (this line's form for these programs) keep it.
/// In lane pairs the same is stored with no group barrier at all, by half as
/// many threads.
#[test]
fn lane_pairs_store_what_the_console_does_without_a_barrier() {
    for (name, words, lanes, inner) in cases() {
        for threads in [64, 128, 256] {
            let want: Vec<Option<u32>> = console(threads, lanes, inner).into_iter().map(Some).collect();
            let of = |form| ran(&words, threads, form).unwrap_or_else(|e| panic!("{name}, {threads}, {form:?}: {e}"));
            let (_, whole) = of(Form::Whole);
            assert_eq!(stored(&whole, threads), want, "{name}, {threads}: whole waves");
            let (halves_made, halves) = of(Form::Halves);
            assert_eq!(stored(&halves, threads), want, "{name}, {threads}: halves");
            assert!(halves.met > 0 && halves_made.wave_size == Some(32), "{name}, {threads}: halves hand over");
            let (made, pairs) = of(Form::Pairs);
            assert_eq!(stored(&pairs, threads), want, "{name}, {threads}: lane pairs");
            assert_eq!((pairs.barriers, pairs.met), (0, 0), "{name}, {threads}");
            assert_eq!((made.wave_size, pairs.threads, pairs.wave), (Some(32), [threads / 2, 1, 1], 32), "{name}, {threads}");
        }
    }
}

/// Every program the halves' tests have (masks read as numbers, lane reads,
/// first lanes, sums and prefix sums, counts in `if`s and loops, LDS of a
/// group of one wave): in lane pairs each is refused or does what the console's
/// waves do. Which are refused is written down, so that a change is seen.
#[test]
fn the_halves_programs_do_in_lane_pairs_what_whole_waves_do() {
    let mut refused = Vec::new();
    let mut made = 0;
    let all = [
        super::halves_local_tests::programs(),
        super::whole_wave_tests::programs(),
        super::walk_tests::programs(),
        super::exchange_tests::programs(),
        super::lds_order_tests::programs(),
        super::lds_rounds_tests::programs(),
    ];
    for (name, words, lds) in all.into_iter().flatten() {
        for threads in [64, 128] {
            if lds > 0 && threads > 64 {
                continue; // (group memory of several waves is not asked for)
            }
            let whole = match ran_with(&words, threads, lds, Form::Whole) {
                Ok((_, r)) => r,
                Err(e) => panic!("{name}, {threads}: whole waves: {e}"),
            };
            match ran_with(&words, threads, lds, Form::Pairs) {
                Ok((_, pairs)) => {
                    let want = whole.forward.as_ref().unwrap_or_else(|e| panic!("{name}, {threads}: whole: {e}"));
                    let got = pairs.forward.as_ref().unwrap_or_else(|e| panic!("{name}, {threads}: pairs: {e}"));
                    assert_eq!(pairs.backward.as_ref(), Ok(got), "{name}, {threads}: the waves the other way round");
                    match differs(got, want) {
                        None => made += 1,
                        Some(how) => refused.push(format!("{name}, {threads}: DIFFERS: {how}")),
                    }
                }
                Err(why) => refused.push(format!("{name}, {threads}: {why}")),
            }
        }
    }
    // Where the two differ the console is what lane pairs give: a first lane
    // is read in EXEC (lane 30, not lane 0), and a scalar an `if` leaves is the
    // wave's, for the lanes that were not in it too.
    let differ: Vec<&str> = refused.iter().filter(|r| r.contains("DIFFERS")).map(|r| r.split(", ").next().unwrap_or(r)).collect();
    assert_eq!(
        differ,
        ["walk: a_scalar_read_after_the_if", "walk: a_scalar_read_after_the_if", "exchange: first_lane_of_some", "exchange: first_lane_of_some"],
        "{refused:#?}"
    );
    assert_eq!(refused.len(), differ.len(), "{refused:#?}");
    assert_eq!(made, 61);
    let first = super::exchange_tests::programs().into_iter().find(|p| p.0 == "exchange: first_lane_of_some").expect("it").1;
    let (_, pairs) = ran(&first, 128, Form::Pairs).expect("pairs");
    let want: Vec<Option<u32>> = (0..128).map(|t| Some(t / 64 * 64 + if t < 64 { 30 } else { 0 })).collect();
    assert_eq!(stored(&pairs, 128), want, "the first lane in EXEC of each wave");
}

/// `words` translated as the game's are, with the halves' switches of the Mac
/// profile, and what became of `Options::lane_pairs`.
fn emitted(words: &[u32], threads: u32, options: super::Options) -> (Vec<u8>, Option<Result<(), &'static str>>) {
    let native = native(words, threads, 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, &native).expect("io");
    let none = crate::dxbc::Container { parts: Vec::new() };
    let made = super::emit_with(&none, &native, &p, &st, &io, &res, options).expect("translates");
    (made.dxil, super::lane_pairs_made())
}

/// The option as the game's programs meet it: with the profile's switches for
/// two halves a program runs in lane pairs, and does the same with the rest of
/// the profile (stores kept in their views, the clean-up, fast reciprocals); one
/// whose group is not whole waves keeps, byte for byte, the form it had, and says
/// why; without the option nothing is asked.
#[test]
fn the_option_takes_a_program_or_leaves_it_as_it_was() {
    let profile = super::Options {
        host_wave32: true,
        halves_exchange: true,
        halves_walk: true,
        halves_whole_wave: true,
        halves_group_skip: true,
        halves_site_slots: true,
        halves_local: true,
        halves_shared_lds: true,
        store_guard: true,
        store_guard_all: true,
        view_marks: false,
        shader_clean: super::clean::ALL,
        ..Default::default()
    };
    let pairs = super::Options { lane_pairs: true, ..profile };
    for (name, words, lanes, inner) in cases() {
        simt::arm(true);
        let (halves, asked) = emitted(&words, 128, profile);
        assert_eq!(asked, None, "{name}");
        let (dxil, made) = emitted(&words, 128, pairs);
        assert_eq!(made, Some(Ok(())), "{name}");
        assert_ne!(dxil, halves, "{name}");
        let ran = [halves, dxil].map(|d| simt::take(&d).expect("ran"));
        simt::arm(false);
        let want: Vec<Option<u32>> = console(128, lanes, inner).into_iter().map(Some).collect();
        for r in &ran {
            assert_eq!(stored(r, 128), want, "{name}");
        }
        assert!(ran[0].met > 0 && ran[1].met == 0, "{name}: {} barriers and {}", ran[0].met, ran[1].met);
        assert_eq!((ran[0].threads, ran[1].threads), ([128, 1, 1], [64, 1, 1]), "{name}");
        // 96 threads are a wave and a half.
        let (as_it_was, _) = emitted(&words, 96, profile);
        let (left, why) = emitted(&words, 96, pairs);
        assert_eq!(why, Some(Err("a group that is not whole 64-lane waves")), "{name}");
        assert_eq!(left, as_it_was, "{name}");
        // A host of 64-lane waves has no halves to pair.
        let whole = super::Options { host_wave32: false, ..pairs };
        assert_eq!(emitted(&words, 128, whole).1, None, "{name}");
    }
}

/// The first event `got` and `want` do not share, if they are not the same.
fn differs(got: &[simt::Event], want: &[simt::Event]) -> Option<String> {
    let lone = |a: &[simt::Event], b: &[simt::Event]| {
        let mut left = b.to_vec();
        a.iter().find(|x| match left.iter().position(|y| y == *x) {
            Some(k) => {
                left.swap_remove(k);
                false
            }
            None => true,
        }).cloned()
    };
    let (extra, missing) = (lone(got, want), lone(want, got));
    (extra.is_some() || missing.is_some()).then(|| format!("{} for {}: {extra:?} and not {missing:?}", got.len(), want.len()))
}

/// Random programs of the console's instructions, run by the rules of the
/// hardware (a wave of 64 lanes, one place in the code, EXEC) and, in lane
/// pairs, by the host's.
mod random {
    use super::super::halves_local_tests::{PROLOGUE, S_ENDPGM, V16_IS_32_TIMES_V0, sop1, store, vop1, vop2, vop3};
    use super::{Form, ran};

    const EXEC: u8 = 126;
    const VCC: u8 = 106;
    /// VGPRs v1 to v6 hold data, v0 the thread; SGPRs s10 to s15 scalars.
    const REGS: usize = 6;
    const FIRST_S: u8 = 10;

    /// A source: a VGPR, a scalar, a constant up to 64.
    #[derive(Clone, Copy, Debug)]
    enum Src {
        V(u8),
        S(u8),
        K(u8),
    }

    impl Src {
        fn code(self) -> u16 {
            match self {
                Src::V(r) => 256 + u16::from(r),
                Src::S(r) => u16::from(r),
                Src::K(k) => 128 + u16::from(k),
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Rel {
        Lt,
        Eq,
        Gt,
        Ne,
    }

    impl Rel {
        fn op(self) -> u32 {
            match self {
                Rel::Lt => 0xC1,
                Rel::Eq => 0xC2,
                Rel::Gt => 0xC4,
                Rel::Ne => 0xC5,
            }
        }
        fn holds(self, a: u32, b: u32) -> bool {
            match self {
                Rel::Lt => a < b,
                Rel::Eq => a == b,
                Rel::Gt => a > b,
                Rel::Ne => a != b,
            }
        }
    }

    #[derive(Clone, Debug)]
    enum Do {
        /// `v_<op>_u32/b32 d, a, b` (VOP2, by number).
        Vop2(u8, u8, Src, u8),
        /// `v_cmp_<rel>_u32 vcc, a, b`.
        Cmp(Rel, Src, u8),
        /// `v_cndmask_b32 d, a, b, vcc`.
        Pick(u8, Src, u8),
        /// `s_bcnt1_i32_b64 s, vcc` or exec; `s_ff1_i32_b64`.
        Count(u8, bool),
        Lowest(u8),
        /// `v_readfirstlane_b32 s, v`; `v_readlane_b32 s, v, lane`.
        First(u8, u8),
        Lane(u8, u8, u8),
        /// `s_add_u32 s, a, b`.
        Add(u8, u8, u8),
        /// `v_mbcnt_lo/hi` of EXEC: the lanes in EXEC below this one.
        Below(u8),
        /// `buffer_store_dword v, [v16 + 32 * 4096...]`: under EXEC, at a place of
        /// the site's own.
        Store(u8, u32),
        /// Lanes for which it holds run `body`; with the skip or without.
        If(Rel, Src, u8, Vec<Do>, bool),
        /// And the others `other` (`s_and_saveexec`, `s_xor`).
        IfElse(Rel, Src, u8, Vec<Do>, Vec<Do>),
        /// The wave runs `body` if any lane's (or no lane's) holds.
        Vote(Rel, Src, u8, bool, Vec<Do>),
        /// The wave runs `body` if the scalar is below `k`.
        Scalar(u8, u8, Vec<Do>),
        /// Rounds while the round's number is below the lane's `v & 3`.
        Loop(u8, Vec<Do>),
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            (self.next() >> 11) % n
        }
        fn vgpr(&mut self) -> u8 {
            1 + self.below(REGS as u64) as u8
        }
        fn sgpr(&mut self) -> u8 {
            FIRST_S + self.below(REGS as u64) as u8
        }
        fn src(&mut self) -> Src {
            match self.below(4) {
                0 => Src::S(self.sgpr()),
                1 => Src::K(self.below(65) as u8),
                2 => Src::V(0),
                _ => Src::V(self.vgpr()),
            }
        }
        fn any(&mut self) -> u8 {
            if self.below(3) == 0 { 0 } else { self.vgpr() }
        }
        fn rel(&mut self) -> Rel {
            [Rel::Lt, Rel::Eq, Rel::Gt, Rel::Ne][self.below(4) as usize]
        }
        fn body(&mut self, depth: u32, sites: &mut u32) -> Vec<Do> {
            let n = 1 + self.below(5);
            (0..n).map(|_| self.step(depth, sites)).collect()
        }
        fn step(&mut self, depth: u32, sites: &mut u32) -> Do {
            let kind = self.below(if depth == 0 { 12 } else { 20 });
            match kind {
                0..=3 => {
                    // add, sub, and, or, xor, min, max
                    let op = [0x25, 0x26, 0x1B, 0x1C, 0x1D, 0x13, 0x14][self.below(7) as usize];
                    Do::Vop2(op, self.vgpr(), self.src(), self.any())
                }
                4 | 5 => Do::Cmp(self.rel(), self.src(), self.any()),
                6 => Do::Pick(self.vgpr(), self.src(), self.any()),
                7 => match self.below(3) {
                    0 => Do::Count(self.sgpr(), true),
                    1 => Do::Count(self.sgpr(), false),
                    _ => Do::Lowest(self.sgpr()),
                },
                8 => Do::First(self.sgpr(), self.any()),
                9 => match self.below(2) {
                    0 => Do::Lane(self.sgpr(), self.any(), self.below(64) as u8),
                    _ => Do::Add(self.sgpr(), self.sgpr(), self.sgpr()),
                },
                10 => Do::Below(self.vgpr()),
                11 => {
                    *sites += 1;
                    Do::Store(self.vgpr(), *sites - 1)
                }
                12..=14 => Do::If(self.rel(), self.src(), self.any(), self.body(depth - 1, sites), self.below(4) != 0),
                15 => Do::IfElse(self.rel(), self.src(), self.any(), self.body(depth - 1, sites), self.body(depth - 1, sites)),
                16 | 17 => Do::Vote(self.rel(), self.src(), self.any(), self.below(2) == 0, self.body(depth - 1, sites)),
                18 => Do::Scalar(self.sgpr(), self.below(65) as u8, self.body(depth - 1, sites)),
                _ => Do::Loop(self.any(), self.body(depth - 1, sites)),
            }
        }
    }

    const fn sop2(op: u32, d: u8, a: u8, b: u8) -> u32 {
        0x8000_0000 | op << 23 | (d as u32) << 16 | (b as u32) << 8 | a as u32
    }

    fn vopc(op: u32, a: Src, b: u8) -> u32 {
        0x7C00_0000 | op << 17 | u32::from(b) << 9 | u32::from(a.code())
    }

    /// The words of `all`; `free` the next SGPR pair to keep EXEC in.
    fn words(all: &[Do], free: u8, out: &mut Vec<u32>) {
        for x in all {
            let over = |out: &mut Vec<u32>, branch: u32, body: Vec<u32>| {
                out.push(branch | body.len() as u32);
                out.extend(body);
            };
            let inner = |b: &[Do]| {
                let mut w = Vec::new();
                words(b, free + 4, &mut w);
                w
            };
            match x {
                Do::Vop2(op, d, a, b) => out.push(vop2(*d, *op, a.code(), *b)),
                Do::Cmp(r, a, b) => out.push(vopc(r.op(), *a, *b)),
                Do::Pick(d, a, b) => out.extend(vop3(*d, 0x101, a.code(), 256 + u16::from(*b), VCC.into())),
                Do::Count(d, vcc) => out.push(sop1(*d, 0x10, if *vcc { VCC } else { EXEC })),
                Do::Lowest(d) => out.push(sop1(*d, 0x14, EXEC)),
                Do::First(d, v) => out.push(vop1(*d, 0x02, 256 + u16::from(*v))),
                Do::Lane(d, v, l) => out.extend(vop3(*d, 0x360, 256 + u16::from(*v), 128 + u16::from(*l), 0)),
                Do::Add(d, a, b) => out.push(sop2(0, *d, *a, *b)),
                Do::Below(d) => {
                    out.extend(vop3(*d, 0x365, EXEC.into(), 128, 0));
                    out.extend(vop3(*d, 0x366, u16::from(EXEC) + 1, 256 + u16::from(*d), 0));
                }
                Do::Store(v, site) => {
                    // v17 = v16 + the site's place
                    out.extend([vop2(17, 0x25, 255, 16), 8192 * (site + 1)]);
                    out.extend([store(*v, 0)[0], store(*v, 0)[1] | 1]);
                }
                Do::If(r, a, b, body, skip) => {
                    out.push(sop1(free, 0x04, EXEC));
                    out.push(vopc(r.op() + 0x10, *a, *b));
                    let w = inner(body);
                    if *skip {
                        over(out, 0xBF88_0000, w);
                    } else {
                        out.extend(w);
                    }
                    out.push(sop1(EXEC, 0x04, free));
                }
                Do::IfElse(r, a, b, body, other) => {
                    out.push(vopc(r.op(), *a, *b));
                    out.push(sop1(free, 0x24, VCC)); // s_and_saveexec_b64
                    out.push(sop2(0x13, free + 2, EXEC, free)); // s_xor_b64: the others
                    over(out, 0xBF88_0000, inner(body));
                    out.push(sop1(EXEC, 0x04, free + 2));
                    over(out, 0xBF88_0000, inner(other));
                    out.push(sop1(EXEC, 0x04, free));
                }
                Do::Vote(r, a, b, any, body) => {
                    out.push(vopc(r.op(), *a, *b));
                    // over the body when none (`vccz`), or when some (`vccnz`)
                    over(out, if *any { 0xBF86_0000 } else { 0xBF87_0000 }, inner(body));
                }
                Do::Scalar(s, k, body) => {
                    out.push(0xBF0A_0000 | (128 + u32::from(*k)) << 8 | u32::from(*s)); // s_cmp_lt_u32
                    over(out, 0xBF84_0000, inner(body)); // s_cbranch_scc0
                }
                Do::Loop(v, body) => {
                    out.push(sop1(free, 0x04, EXEC));
                    out.push(sop1(free + 2, 0x03, 128));
                    // the lane's number of rounds, in a VGPR of the depth's own
                    let limit = 18 + free / 4;
                    out.push(vop2(limit, 0x1B, 128 + 3, *v));
                    let head = out.len();
                    // v_cmpx_lt_u32 exec, s, limit; s_cbranch_execz out
                    out.push(vopc(0xD1, Src::S(free + 2), limit));
                    let w = inner(body);
                    out.push(0xBF88_0000 | (w.len() as u32 + 2));
                    out.extend(w);
                    out.push(sop2(0, free + 2, free + 2, 129));
                    let back = out.len() + 1 - head;
                    out.push(0xBF82_0000 | (0x1_0000 - back as u32));
                    out.push(sop1(EXEC, 0x04, free));
                }
            }
        }
    }

    /// One wave of the console: its lanes' VGPRs, its scalars and masks.
    struct Wave {
        v: Vec<[u32; 1 + REGS]>,
        s: [u32; REGS],
        exec: u64,
        vcc: u64,
        stores: Vec<(u64, u32)>,
    }

    impl Wave {
        fn read(&self, a: Src, l: usize) -> u32 {
            match a {
                Src::V(r) => self.v[l][r as usize],
                Src::S(r) => self.s[(r - FIRST_S) as usize],
                Src::K(k) => k.into(),
            }
        }
        fn on(&self) -> Vec<usize> {
            (0..64).filter(|l| self.exec >> l & 1 != 0).collect()
        }
        fn compare(&self, r: Rel, a: Src, b: u8) -> u64 {
            self.on().into_iter().filter(|&l| r.holds(self.read(a, l), self.v[l][b as usize])).fold(0, |m, l| m | 1 << l)
        }
        fn run(&mut self, all: &[Do]) {
            for x in all {
                match x {
                    Do::Vop2(op, d, a, b) => {
                        for l in self.on() {
                            let (x, y) = (self.read(*a, l), self.v[l][*b as usize]);
                            self.v[l][*d as usize] = match op {
                                0x25 => x.wrapping_add(y),
                                0x26 => x.wrapping_sub(y),
                                0x1B => x & y,
                                0x1C => x | y,
                                0x1D => x ^ y,
                                0x13 => x.min(y),
                                _ => x.max(y),
                            };
                        }
                    }
                    Do::Cmp(r, a, b) => self.vcc = self.compare(*r, *a, *b),
                    Do::Pick(d, a, b) => {
                        for l in self.on() {
                            self.v[l][*d as usize] = if self.vcc >> l & 1 != 0 { self.v[l][*b as usize] } else { self.read(*a, l) };
                        }
                    }
                    Do::Count(d, vcc) => self.s[(*d - FIRST_S) as usize] = if *vcc { self.vcc } else { self.exec }.count_ones(),
                    Do::Lowest(d) => self.s[(*d - FIRST_S) as usize] = if self.exec == 0 { u32::MAX } else { self.exec.trailing_zeros() },
                    Do::First(d, v) => {
                        let l = if self.exec == 0 { 0 } else { self.exec.trailing_zeros() as usize };
                        self.s[(*d - FIRST_S) as usize] = self.v[l][*v as usize];
                    }
                    Do::Lane(d, v, l) => self.s[(*d - FIRST_S) as usize] = self.v[*l as usize][*v as usize],
                    Do::Add(d, a, b) => {
                        self.s[(*d - FIRST_S) as usize] = self.s[(*a - FIRST_S) as usize].wrapping_add(self.s[(*b - FIRST_S) as usize]);
                    }
                    Do::Below(d) => {
                        for l in self.on() {
                            self.v[l][*d as usize] = (self.exec & ((1 << l) - 1)).count_ones();
                        }
                    }
                    Do::Store(v, site) => {
                        for l in self.on() {
                            self.stores.push((u64::from(self.v[l][0] * 32 + 8192 * (site + 1)), self.v[l][*v as usize]));
                        }
                    }
                    Do::If(r, a, b, body, skip) => {
                        let was = self.exec;
                        self.exec = self.compare(*r, *a, *b);
                        if self.exec != 0 || !skip {
                            self.run(body);
                        }
                        self.exec = was;
                    }
                    Do::IfElse(r, a, b, body, other) => {
                        self.vcc = self.compare(*r, *a, *b);
                        let was = self.exec;
                        for (lanes, body) in [(was & self.vcc, body), (was & !self.vcc, other)] {
                            self.exec = lanes;
                            if lanes != 0 {
                                self.run(body);
                            }
                        }
                        self.exec = was;
                    }
                    Do::Vote(r, a, b, any, body) => {
                        self.vcc = self.compare(*r, *a, *b);
                        if (self.vcc != 0) == *any {
                            self.run(body);
                        }
                    }
                    Do::Scalar(s, k, body) => {
                        if self.s[(*s - FIRST_S) as usize] < u32::from(*k) {
                            self.run(body);
                        }
                    }
                    Do::Loop(v, body) => {
                        let was = self.exec;
                        let limit: Vec<u32> = (0..64).map(|l| self.v[l][*v as usize] & 3).collect();
                        let mut round = 0;
                        loop {
                            self.exec = self.on().into_iter().filter(|&l| round < limit[l]).fold(0, |m, l| m | 1 << l);
                            if self.exec == 0 {
                                break;
                            }
                            self.run(body);
                            round += 1;
                        }
                        self.exec = was;
                    }
                }
            }
        }
    }

    /// Data to start with: v1 to v6 from the thread, s10 to s15 constants.
    fn start() -> Vec<u32> {
        let mut w = PROLOGUE.to_vec();
        w.push(V16_IS_32_TIMES_V0);
        for r in 1..=REGS as u8 {
            w.push(vop2(r, [0x1B, 0x1D, 0x16][r as usize % 3], 128 + 3 * u16::from(r), 0));
        }
        for r in 0..REGS as u8 {
            w.push(sop1(FIRST_S + r, 0x03, 128 + 7 * r));
        }
        w.push(vopc(0xC1, Src::K(20), 0));
        w
    }

    fn first(t: u32) -> [u32; 1 + REGS] {
        let mut v = [0; 1 + REGS];
        v[0] = t;
        for r in 1..=REGS as u32 {
            v[r as usize] = match r % 3 {
                0 => 3 * r & t,
                1 => 3 * r ^ t,
                _ => t >> (3 * r & 31),
            };
        }
        v
    }

    fn end() -> Vec<u32> {
        let mut w = Vec::new();
        for r in 1..=REGS as u8 {
            w.extend(store(r, 4 * u32::from(r)));
        }
        for r in 0..2 {
            w.push(vop1(17, 0x01, u16::from(FIRST_S) + r));
            w.extend(store(17, if r == 0 { 0 } else { 28 }));
        }
        w.push(S_ENDPGM);
        w
    }

    #[test]
    fn random_programs_do_in_lane_pairs_what_the_hardware_does() {
        let mut refused: std::collections::BTreeMap<String, u32> = Default::default();
        let (mut made, mut loops) = (0, 0);
        for seed in 1..=1200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut sites = 0;
            let mut all = rng.body(3, &mut sites);
            all.extend(rng.body(2, &mut sites));
            loops += u32::from(format!("{all:?}").contains("Loop"));
            let mut w = start();
            words(&all, 20, &mut w);
            w.extend(end());
            let threads = if seed % 2 == 0 { 64 } else { 128 };
            let mut want = Vec::new();
            for n in 0..threads / 64 {
                let mut wave = Wave {
                    v: (0..64).map(|l| first(64 * n + l)).collect(),
                    s: std::array::from_fn(|r| 7 * r as u32),
                    exec: u64::MAX,
                    vcc: (0..64).filter(|l| 20 < 64 * n + l).fold(0, |m, l| m | 1 << l),
                    stores: Vec::new(),
                };
                wave.run(&all);
                for l in 0..64usize {
                    let at = u64::from(wave.v[l][0]) * 32;
                    for r in 1..=REGS {
                        wave.stores.push((at + 4 * r as u64, wave.v[l][r]));
                    }
                    wave.stores.push((at, wave.s[0]));
                    wave.stores.push((at + 28, wave.s[1]));
                }
                want.extend(wave.stores);
            }
            want.sort_unstable();
            let (_, pairs) = match ran(&w, threads, Form::Pairs) {
                Ok(x) => x,
                Err(e) => {
                    // (without the place)
                    let why = e.split_once(": ").map_or(e.clone(), |x| x.1.to_owned());
                    *refused.entry(why).or_default() += 1;
                    continue;
                }
            };
            let events = pairs.forward.unwrap_or_else(|e| panic!("seed {seed}: {e}\n{all:#?}"));
            assert_eq!(Ok(&events), pairs.backward.as_ref(), "seed {seed}");
            assert_eq!(pairs.barriers, 0, "seed {seed}");
            let mut got: Vec<(u64, u32)> = events.iter().map(|(_, a)| (a[2], a[4] as u32)).collect();
            got.sort_unstable();
            if got != want {
                let k = (0..got.len().max(want.len())).find(|&k| got.get(k) != want.get(k)).unwrap_or(0);
                panic!("seed {seed}, {threads} threads: store {k} of {}/{}: {:?} for {:?}\n{all:#?}", got.len(), want.len(), got.get(k), want.get(k));
            }
            made += 1;
        }
        println!("{made} made, {loops} with loops, refused: {refused:#?}");
        assert!(made > 600, "{made} made, refused: {refused:#?}");
    }
}
