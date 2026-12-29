//! [`FIRST`](super::FIRST) on made-up programs: which first-lane reads go,
//! and that a wave of lanes does the same without them. (With the pass, from the archive of 25 December 2026.)

use super::super::{Attr, Bin, Module, Op, Term, V, pred};
use super::group::{Group, differs};
use super::{DEAD, FIRST};
use crate::emit::shader::Shader;

/// Where the value read comes from.
#[derive(Clone, Copy, PartialEq, Debug)]
enum From {
    /// A record of a read-only buffer, at a constant place.
    Record,
    /// The same, at a place the lane's own input gives.
    OwnPlace,
    /// The lane's own input.
    Input,
    /// Through a view the program may write through.
    Written,
    /// A constant buffer's field, times three, or another where that is large.
    Sum,
    /// One of two records, by the lane's own input.
    OwnBranch,
    /// One of two records, by a constant buffer's field.
    DrawsBranch,
    /// A count of the rounds the lane went.
    Rounds,
    /// A record, read in a loop the lanes leave at their own time.
    InLoop,
}

struct Made {
    s: Shader,
    block: usize,
}

impl Made {
    fn call(&mut self, name: &str, attr: Attr, ty: super::super::Ty, code: u32, args: &[V]) -> V {
        self.s.op(self.block, name, attr, ty, code, args)
    }

    fn input(&mut self) -> V {
        let args = [self.s.m.i32(0), self.s.m.i32(0), self.s.m.i8(0), self.s.m.undef(self.s.t.i32)];
        let i32t = self.s.t.i32;
        self.call("loadInput.i32", Attr::ReadNone, i32t, 4, &args)
    }

    fn record(&mut self, handle: V, at: V) -> V {
        let args = [handle, at, self.s.m.undef(self.s.t.i32), self.s.m.i8(1), self.s.m.i32(4)];
        let ret = self.s.t.res_ret_i32;
        let r = self.call("rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &args);
        self.s.m.extract(self.block, r, 0)
    }

    fn field(&mut self, cbv: V, row: u32) -> V {
        let args = [cbv, self.s.m.i32(row)];
        let ret = self.s.t.cbuf_ret;
        let r = self.call("cbufferLoadLegacy.i32", Attr::ReadOnly, ret, 59, &args);
        self.s.m.extract(self.block, r, 0)
    }

    /// The first lane's `x`, or in a helper lane its own, as the lowering makes it.
    fn first(&mut self, x: V, pixel: bool) -> V {
        let (i32t, i1t) = (self.s.t.i32, self.s.t.i1);
        let first = self.call("waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[x]);
        if !pixel {
            return first;
        }
        let helper = self.call("isHelperLane.i1", Attr::ReadOnly, i1t, 221, &[]);
        self.s.m.select(self.block, helper, x, first)
    }
}

/// A program that reads the first lane's value of `from`, stores it, and picks a texture's place by it.
fn program(from: From, pixel: bool) -> Module {
    let s = Shader::new(pixel);
    let block = s.entry;
    let mut p = Made { s, block };
    let (records, written) = (p.s.root_srv_handle(3), p.s.root_uav_handle(4, false));
    let cbv = p.s.root_cbv_handle(2);
    let k = |p: &mut Made, x: u32| p.s.m.i32(x);
    let x = match from {
        From::Record => {
            let at = k(&mut p, 48);
            p.record(records, at)
        }
        From::OwnPlace => {
            let at = p.input();
            p.record(records, at)
        }
        From::Input => p.input(),
        From::Written => {
            let at = k(&mut p, 48);
            p.record(written, at)
        }
        From::Sum => {
            let a = p.field(cbv, 1);
            let b = p.field(cbv, 2);
            let (three, most) = (k(&mut p, 3), k(&mut p, 1000));
            let a = p.s.m.bin(block, Bin::Mul, a, three);
            let c = p.s.m.cmp(block, pred::IUGT, a, most);
            p.s.m.select(block, c, b, a)
        }
        From::OwnBranch | From::DrawsBranch => {
            let by = if from == From::OwnBranch { p.input() } else { p.field(cbv, 1) };
            let one = k(&mut p, 1);
            let odd = p.s.m.bin(block, Bin::And, by, one);
            let c = p.s.m.cmp(block, pred::EQ, odd, one);
            let [t, f, j] = [0; 3].map(|_| p.s.m.new_block());
            p.s.m.terminate(block, Term::CondBr(c, t, f));
            let mut of = Vec::new();
            for (b, at) in [(t, 16), (f, 32)] {
                p.block = b;
                let at = k(&mut p, at);
                of.push((p.record(records, at), b));
                p.s.m.terminate(b, Term::Br(j));
            }
            p.block = j;
            let i32t = p.s.t.i32;
            let x = p.s.m.phi(j, i32t);
            p.s.m.set_phi(x, of);
            x
        }
        From::Rounds | From::InLoop => {
            let own = p.input();
            let (seven, zero, one) = (k(&mut p, 7), k(&mut p, 0), k(&mut p, 1));
            let rounds = p.s.m.bin(block, Bin::And, own, seven);
            let [l, out] = [0; 2].map(|_| p.s.m.new_block());
            p.s.m.terminate(block, Term::Br(l));
            p.block = l;
            let i32t = p.s.t.i32;
            let n = p.s.m.phi(l, i32t);
            let next = p.s.m.bin(l, Bin::Add, n, one);
            p.s.m.set_phi(n, vec![(zero, block), (next, l)]);
            let at = k(&mut p, 48);
            let read = p.record(records, at);
            let more = p.s.m.cmp(l, pred::IULT, next, rounds);
            p.s.m.terminate(l, Term::CondBr(more, l, out));
            p.block = out;
            if from == From::Rounds { next } else { read }
        }
    };
    let first = p.first(x, pixel);
    let b = p.block;
    let place = p.record(records, first);
    let (four, zero) = (k(&mut p, 4), p.s.m.i32(0));
    let void = p.s.t.void;
    if pixel {
        for (col, v) in [(0u8, first), (1, place)] {
            let args = [zero, zero, p.s.m.i8(col), v];
            p.call("storeOutput.i32", Attr::NoUnwind, void, 5, &args);
        }
    } else {
        let undef = p.s.m.undef(p.s.t.i32);
        let args = [written, first, undef, place, undef, undef, undef, p.s.m.i8(1), four];
        p.call("rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
    }
    p.s.m.terminate(b, Term::Ret);
    p.s.m
}

/// One wave of 32 lanes; a graphics program's have inputs of their own.
fn wave(m: &Module, seed: u64, pixel: bool) -> super::group::Did {
    Group::judged(m, seed, [32, 1, 1], false, pixel, 6000, None)
}

fn reads(m: &Module) -> usize {
    m.written_calls("dx.op.waveReadLaneFirst.i32")
}

/// What every lane holds alike loses its wave operation, a lane's own keeps
/// it, and every lane of a wave does what it did.
#[test]
fn a_first_lane_read_of_what_every_lane_holds_goes() {
    let cases = [
        (From::Record, true),
        (From::Sum, true),
        (From::DrawsBranch, true),
        (From::InLoop, true),
        (From::OwnPlace, false),
        (From::Input, false),
        (From::Written, false),
        (From::OwnBranch, false),
        (From::Rounds, false),
    ];
    for (from, goes) in cases {
        for pixel in [true, false] {
            // The program that is no pixel program stores to a buffer. What any buffer holds may then differ
            // between two lanes that read it at different times (`same`'s `Stored`), but for a constant buffer.
            let goes = goes && (pixel || from == From::Sum);
            for passes in [FIRST | DEAD, FIRST, super::MODULE] {
                let (before, mut after) = (program(from, pixel), program(from, pixel));
                assert_eq!(reads(&before), 1);
                after.optimise(passes);
                assert_eq!(reads(&after), usize::from(!goes), "{from:?}, pixel {pixel}");
                assert_eq!(super::check::ssa(&after), Ok(()));
                if goes {
                    assert_eq!(after.written_calls("dx.op.isHelperLane.i1"), 0, "{from:?}: nor a test for a helper lane");
                }
                for seed in 1..40u64 {
                    let seed = seed | super::check::SMALL * (seed & 1);
                    let [want, got] = [&before, &after].map(|m| wave(m, seed, pixel));
                    assert_eq!(want.fault, None);
                    assert_eq!(differs(&want, &got), None, "{from:?}, pixel {pixel}, input {seed:#x}");
                }
            }
        }
    }
}

/// The wave the test runs tells: the reads that stay do give a lane another's value there.
#[test]
fn a_read_that_stays_is_another_lanes() {
    for from in [From::OwnPlace, From::Input, From::OwnBranch, From::Rounds] {
        let before = program(from, true);
        let mut wrong = program(from, true);
        for i in 0..wrong.insts.len() {
            if wrong.op_name(i as u32) == Some("waveReadLaneFirst.i32") {
                let Op::Call(_, args) = &wrong.insts[i].op else { unreachable!() };
                let (own, yes) = (args[1], wrong.bool(true));
                wrong.insts[i].op = Op::Select(yes, own, own);
            }
        }
        let differ = (1..40u64).any(|seed| {
            let [want, got] = [&before, &wrong].map(|m| wave(m, seed | super::check::SMALL, true));
            differs(&want, &got).is_some()
        });
        assert!(differ, "{from:?}");
    }
}

/// Programs of branches, loops and joins at random, with inputs of each lane's own: a wave does what it did, and some
/// of their first-lane reads go.
#[test]
fn waves_of_random_programs_do_what_they_did() {
    let (mut before, mut after) = (0, 0);
    for n in 1..=400u64 {
        let plain = super::tests::random_program(n);
        before += reads(&plain);
        for passes in [FIRST, super::MODULE] {
            let mut m = super::tests::random_program(n);
            m.optimise(passes);
            assert_eq!(super::check::ssa(&m), Ok(()), "program {n}, passes {passes}");
            if passes == FIRST {
                after += reads(&m);
            }
            for seed in [3, 5 | super::check::SMALL, 7 | super::check::SMALL] {
                let [want, got] = [&plain, &m].map(|m| wave(m, seed, true));
                assert_eq!(want.fault, None);
                assert_eq!(differs(&want, &got), None, "program {n}, passes {passes}, input {seed:#x}");
            }
        }
    }
    assert!(before > 400 && after < before, "{before} reads, {after} left");
    println!("{before} reads, {after} left");
}

/// Without the bit no program changes, whatever it reads.
#[test]
fn the_pass_is_asked_for_by_name() {
    assert_eq!(super::ALL & FIRST, 0);
    let mut m = program(From::Record, true);
    m.optimise(super::ALL);
    assert_eq!(reads(&m), 1);
}

/// The judge of the title's programs sees the pass: nothing is done otherwise, and it tells each value put wrong on
/// purpose where the pass gave a reader the lane's own.
#[test]
fn the_judge_tells_a_value_put_wrong() {
    for from in [From::Record, From::Sum, From::DrawsBranch, From::InLoop] {
        let mut m = program(from, true);
        super::judge::arm(Some(16));
        super::judge::clean(&mut m, None, FIRST | DEAD);
        let found = super::judge::take();
        super::judge::arm(None);
        assert_eq!(reads(&m), 0);
        let [j] = &found[..] else { panic!("{from:?}: {found:?}") };
        assert_eq!((super::judge::name(j.pass), &j.differs), ("CLEAN_FIRST", &None), "{from:?}");
        assert!(j.places > 0 && j.told == j.places && j.saw > 0, "{from:?}: {j:?}");
    }
}
