//! [`TABLES`](super::TABLES) on made-up programs: which reads of the host's tables go, and which stay.

use super::super::{Attr, Bin, Module, Op, Term, V, pred};
use super::{ALL, DEAD, MODULE, TABLES};
use crate::emit::shader::Shader;

/// A program that reads dword `4 * n` of the page table (or, with `title`, of a buffer of the title's) in its first
/// block, stores, and reads it in the two ways of a branch and behind them, the place worked out anew each time.
/// `places`: what is added to `n` in each of the four.
fn program(title: bool, places: [u32; 4]) -> Module {
    let mut s = Shader::new(false);
    let entry = s.entry;
    let table = if title { s.root_srv_handle(3) } else { s.memory_handle() };
    let (cbv, out) = (s.root_cbv_handle(2), s.root_uav_handle(4, false));
    let (undef, one8, four, zero) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4), s.m.i32(0));
    let (void, i32t, fields, words) = (s.t.void, s.t.i32, s.t.cbuf_ret, s.t.res_ret_i32);
    let row = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, fields, 59, &[cbv, zero]);
    let n = s.m.extract(entry, row, 0);
    let read = |s: &mut Shader, b: usize, k: usize| -> V {
        let add = s.m.i32(places[k]);
        let at = s.m.bin(b, Bin::Add, n, add);
        let two = s.m.i32(2);
        let at = s.m.bin(b, Bin::Shl, at, two);
        let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, words, 139, &[table, at, undef, one8, four]);
        s.m.extract(b, r, 0)
    };
    let store = |s: &mut Shader, b: usize, k: u32, x: V| {
        let at = s.m.i32(k * 4);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[out, at, undef, x, undef, undef, undef, one8, four]);
    };
    let x = read(&mut s, entry, 0);
    store(&mut s, entry, 0, x);
    let odd = s.m.cmp(entry, pred::IUGT, n, four);
    let [t, f, j] = [(); 3].map(|()| s.m.new_block());
    s.m.terminate(entry, Term::CondBr(odd, t, f));
    let mut of = Vec::new();
    for (b, k) in [(t, 1), (f, 2)] {
        let x = read(&mut s, b, k);
        store(&mut s, b, k as u32, x);
        s.m.terminate(b, Term::Br(j));
        of.push((x, b));
    }
    let p = s.m.phi(j, i32t);
    s.m.set_phi(p, of);
    let x = read(&mut s, j, 3);
    let sum = s.m.bin(j, Bin::Add, p, x);
    store(&mut s, j, 3, sum);
    s.m.terminate(j, Term::Ret);
    s.m
}

fn reads(m: &Module) -> usize {
    m.written_calls("dx.op.rawBufferLoad.i32")
}

/// One read of one place of the page table, whatever is stored between; a place read in the two ways of a branch
/// alone is read in each and behind them; the title's own memory is read as often as the program did.
#[test]
fn a_place_of_the_hosts_tables_is_read_once() {
    // (Alone, too: it needs none of the other passes.)
    for passes in [TABLES, TABLES | DEAD, TABLES | 449, MODULE] {
        for (title, places, want) in [
            (false, [0, 0, 0, 0], 1),
            (false, [0, 1, 1, 0], 3),
            (false, [0, 1, 1, 1], 4),
            (false, [0, 1, 2, 3], 4),
            (true, [0, 0, 0, 0], 4),
        ] {
            let (before, mut after) = (program(title, places), program(title, places));
            assert_eq!(reads(&before), 4);
            after.optimise(passes);
            assert_eq!(reads(&after), want, "title {title}, places {places:?}, passes {passes}");
            assert_eq!(super::check::ssa(&after), Ok(()));
            for seed in super::check::SEEDS {
                assert_eq!(super::check::run(&before, seed), super::check::run(&after, seed), "places {places:?}, passes {passes}");
            }
            after.write();
        }
    }
}

/// Only the reads go: what works out where they are stays as it was, so nothing but them is kept for longer.
#[test]
fn what_leads_to_a_read_is_not_shared() {
    let (before, mut after) = (program(false, [0; 4]), program(false, [0; 4]));
    assert_eq!(after.share_host_tables(), 3);
    let sums = |m: &Module| m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(..))).count();
    assert_eq!(sums(&before), sums(&after));
    assert_eq!(after.share_host_tables(), 0, "nothing is left to do");
}

/// Without its bit no program changes.
#[test]
fn the_pass_is_asked_for_by_name() {
    assert_eq!(ALL & TABLES, 0);
    for passes in [DEAD, 449] {
        let mut m = program(false, [0; 4]);
        m.optimise(passes);
        assert_eq!(reads(&m), 4, "passes {passes}");
    }
}

/// The judge of the title's programs sees the pass, and tells each value put wrong on purpose.
#[test]
fn the_judge_tells_a_value_put_wrong() {
    let mut m = program(false, [0, 0, 0, 0]);
    super::judge::arm(Some(16));
    super::judge::clean(&mut m, Some([32, 1, 1]), TABLES | DEAD);
    let found = super::judge::take();
    super::judge::arm(None);
    assert_eq!(reads(&m), 1);
    let [j] = &found[..] else { panic!("{found:?}") };
    assert_eq!((super::judge::name(j.pass), &j.differs), ("CLEAN_TABLES", &None));
    assert!(j.places > 0 && j.told == j.places && j.saw > 0, "{j:?}");
    assert_eq!((j.ran, j.ended), (j.inputs, j.inputs), "{j:?}");
    assert!(j.inputs > 0 && j.fault.is_none() && j.bodies.is_empty(), "{j:?}");
    assert_eq!((j.choices, j.come_to, j.far, j.near), (0, 0, 0, 0));
    assert_eq!(j.idle_told, 0);
    assert_eq!(j.idle, 0);
    assert!(j.missed.is_empty());
    assert_eq!(j.spoiled, j.told);

    // A single corrupted operand must be detectable independently of
    // the batch of trials above, including after normal clean-up.
    let mut bad = program(false, [0; 4]);
    super::judge::spoil_one(Some((0, 1)), false);
    super::judge::clean(&mut bad, Some([32, 1, 1]), TABLES | DEAD);
    super::judge::spoil_one(None, false);
    assert!(!super::judge::what().is_empty());
    assert!(super::check::SEEDS.into_iter().any(|seed| {
        super::check::run(&m, seed) != super::check::run(&bad, seed)
    }));
}
