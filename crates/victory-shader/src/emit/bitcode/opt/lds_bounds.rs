//! `Options::lds_bounds` (mac, `VICTORY_LDS_BOUNDS=1`): a check of group
//! memory's bounds that holds for every thread is not made.
//!
//! The lowering asks of every dword the program stores to or reads from group
//! memory whether it lies inside (`index < lds_dwords`), and branches round the
//! store. Where the index is made of a thread's number in its group, or of a
//! few bits of a number, the answer is the same for every value it can have
//! ([`super::bounds`]); the branch goes, and the blocks it left one after
//! another are one.
//!
//! Mac: from Florida (codeberg.org/RobinWithoutBatman/florida-driving-sim,
//! v0.9.1, GPL-3.0-or-later), `emit/bitcode/opt/lds_bounds.rs`; written anew
//! with the bounds of `bounds.rs`. Any comparison without a sign of a 32-bit
//! integer with a constant is settled, whatever it is of, in the programs that
//! have group memory.

use super::super::{Module, Op, Term, V, pred, successors};
use super::bounds::Asked;

impl Module {
    /// Settles the comparisons whose answer is known, for a thread group of
    /// `threads`. How many.
    pub(crate) fn lds_bounds(&mut self, threads: Option<[u32; 3]>) -> usize {
        if self.blocks.is_empty() || !self.globals.iter().any(|g| g.space == 3) {
            return 0;
        }
        let reached: Vec<usize> = self.reached().iter().enumerate().filter(|(_, r)| **r).map(|(b, _)| b).collect();
        let answers = [false, true].map(|b| self.bool(b));
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut settled = 0;
        let mut asked = Asked::new(self, threads);
        for &b in &reached {
            for &i in &self.blocks[b].body {
                if let Some(answer) = self.settled(&mut asked, i) {
                    repl[i as usize] = Some(answers[usize::from(answer)]);
                    settled += 1;
                }
            }
        }
        if settled == 0 {
            return 0;
        }
        let changed = self.carry(repl);
        self.join_in_a_row(changed);
        settled
    }

    /// The answer of comparison `i`, where it has one for every value.
    fn settled(&self, asked: &mut Asked<'_>, i: u32) -> Option<bool> {
        let Op::Cmp(p, a, b) = self.insts[i as usize].op else { return None };
        // (`k < x` is `x > k`.)
        let (p, x, k) = match (self.int_value(a), self.int_value(b)) {
            (None, Some(k)) => (p, a, k as u32),
            (Some(k), None) => (
                match p {
                    pred::IULT => pred::IUGT,
                    pred::IULE => pred::IUGE,
                    pred::IUGT => pred::IULT,
                    pred::IUGE => pred::IULE,
                    _ => return None,
                },
                b,
                k as u32,
            ),
            _ => return None,
        };
        // (Of another type: no bounds, but `k` may be too wide for them.)
        if self.int_bits(self.type_of(x)) != Some(32) {
            return None;
        }
        // (No value is below the bits that every one has.)
        let x = asked.of(x);
        let (least, most) = (x.ones, x.most);
        let (yes, no) = match p {
            pred::IULT => (most < k, least >= k),
            pred::IULE => (most <= k, least > k),
            pred::IUGT => (least > k, most <= k),
            pred::IUGE => (least >= k, most < k),
            _ => return None,
        };
        (yes || no).then_some(yes)
    }

    /// Makes one block of two where the one always goes to the other and
    /// nothing else does, and either is among those `changed`.
    fn join_in_a_row(&mut self, mut changed: Vec<bool>) {
        let reached = self.reached();
        let mut ways_in = vec![0u32; self.blocks.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if reached[b] {
                successors(blk.term).iter().for_each(|&s| ways_in[s] += 1);
            }
        }
        // (Joined to another already.)
        let mut gone = vec![false; self.blocks.len()];
        for a in 0..self.blocks.len() {
            if !reached[a] || gone[a] {
                continue;
            }
            while let Some(Term::Br(b)) = self.blocks[a].term
                && b != a
                && b != 0
                && (changed[a] || changed[b])
                && ways_in[b] == 1
                && self.blocks[b].phis.is_empty()
            {
                let body = std::mem::take(&mut self.blocks[b].body);
                let term = self.blocks[b].term.take();
                gone[b] = true;
                changed[a] = true;
                self.blocks[a].body.extend(body);
                self.blocks[a].term = term;
                for &s in successors(term).iter() {
                    for &p in &self.blocks[s].phis {
                        if let Op::Phi(ways) = &mut self.insts[p as usize].op {
                            ways.iter_mut().filter(|w| w.1 == b).for_each(|w| w.1 = a);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use super::super::check;
    use super::super::group::{Group, differs};

    /// Two dwords a thread stores to group memory of `dwords`, from byte
    /// `per` × its number + `first` on, each behind its check; then one read
    /// back and stored.
    fn program(per: u32, first: u32, dwords: u32) -> Module {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(ty);
        let id = m.function("dx.op.flattenedThreadIdInGroup.i32", ty, Some(Attr::ReadNone), false);
        let ty = m.func_ty(void, vec![i32t; 2]);
        m.ptr(ty);
        let store = m.function("dx.op.rawBufferStore.i32", ty, Some(Attr::NoUnwind), false);
        let array = m.array(dwords, i32t);
        let lds = m.global("lds", array, 3);
        let mut b = m.new_block();
        let [c96, per, zero, one, two, size] = [96, per, 0, 1, 2, dwords].map(|k| m.i32(k));
        let id = m.call(b, id, vec![c96]);
        let at = m.bin(b, Bin::Mul, id, per);
        for n in 0..2 {
            let more = m.i32(first + 4 * n);
            let byte = m.bin(b, Bin::Add, at, more);
            let index = m.bin(b, Bin::LShr, byte, two);
            let inside = m.cmp(b, pred::IULT, index, size);
            let held = m.select(b, inside, index, zero);
            let p = m.element(b, lds, held);
            let (then, on) = (m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(inside, then, on));
            let v = m.bin(then, Bin::Add, id, one);
            m.store(then, p, v);
            m.terminate(then, Term::Br(on));
            b = on;
        }
        let p = m.element(b, lds, zero);
        let x = m.load(b, p);
        m.call(b, store, vec![zero, x]);
        m.terminate(b, Term::Ret);
        m
    }

    fn checks(m: &Module) -> usize {
        let reached = m.reached();
        let blocks = m.blocks.iter().enumerate().filter(|(b, _)| reached[*b]);
        blocks.flat_map(|(_, b)| &b.body).filter(|&&i| matches!(m.insts[i as usize].op, Op::Cmp(..))).count()
    }

    /// Up to the last dword the checks go, and the stores are in one block;
    /// one dword too few, or a group larger by one thread, and the check that
    /// can fail stays. (Too low a bound would store past the group's memory.)
    /// What is known of 0 to 31 times 8 is 248 at most and its low bits, so
    /// the bounds are the numbers' own.
    #[test]
    fn a_check_goes_only_where_no_thread_can_fail_it() {
        // (Of 32 threads the last stores dwords 62 and 63.)
        for (threads, per, first, dwords, settled) in [
            ([32, 1, 1], 8, 0, 64, 2),
            ([8, 4, 1], 8, 0, 64, 2),
            ([32, 1, 1], 8, 0, 63, 1),
            ([32, 1, 1], 8, 0, 62, 0),
            ([33, 1, 1], 8, 0, 64, 0),
            ([32, 1, 1], 8, 4, 65, 2),
            ([32, 1, 1], 8, 4, 64, 1),
        ] {
            let mut m = program(per, first, dwords);
            assert_eq!(m.lds_bounds(Some(threads)), settled, "{threads:?} {per} {first} {dwords}");
            assert_eq!(checks(&m), 2 - settled);
            assert_eq!(check::ssa(&m), Ok(()));
            assert_eq!(m.reached().iter().filter(|&&r| r).count(), 1 + 2 * (2 - settled));
            m.write();
        }
        // A group of no known size: nothing is known.
        assert_eq!(program(8, 0, 64).lds_bounds(None), 0);
    }

    /// What was worked out only for a store whose check never holds is not
    /// written either: the block it stood in is empty.
    #[test]
    fn what_only_the_way_not_taken_read_goes_too() {
        // (Of no group memory every dword lies past the end.)
        let mut m = program(8, 0, 0);
        let products = |m: &Module| {
            let live = m.live();
            m.insts.iter().zip(live).filter(|(i, live)| *live && matches!(i.op, Op::Bin(Bin::Mul, ..))).count()
        };
        assert_eq!(products(&m), 1);
        assert_eq!(m.lds_bounds(Some([32, 1, 1])), 2);
        assert_eq!(products(&m), 0);
        assert_eq!(check::ssa(&m), Ok(()));
        m.write();
    }

    /// Each thread stores what it did, by the interpreter.
    #[test]
    fn every_thread_stores_what_it_did() {
        for (first, dwords) in [(0, 64), (4, 65), (0, 63)] {
            let (old, mut new) = (program(8, first, dwords), program(8, first, dwords));
            assert_ne!(new.lds_bounds(Some([32, 1, 1])), 0);
            for seed in check::SEEDS.into_iter().chain(1..40) {
                let run = |m: &Module| Group::run(m, seed, [32, 1, 1], false);
                assert_eq!(differs(&run(&old), &run(&new)), None, "{first} {dwords}");
            }
        }
    }

    /// Both ways round and at both ends, against every value a thread's number
    /// can have.
    #[test]
    fn a_comparison_is_settled_as_every_value_has_it() {
        for p in [pred::IULT, pred::IULE, pred::IUGT, pred::IUGE] {
            for k in [0, 1, 4, 5, 6, 15, 16, 17, 18, 19, 20, 21, u32::MAX] {
                for turned in [false, true] {
                    let mut m = Module::default();
                    let (void, i32t) = (m.void(), m.int(32));
                    let main = m.func_ty(void, vec![]);
                    m.function("main", main, None, true);
                    let ty = m.func_ty(i32t, vec![i32t]);
                    let id = m.function("dx.op.flattenedThreadIdInGroup.i32", ty, Some(Attr::ReadNone), false);
                    let b = m.new_block();
                    let [c96, sixteen, constant] = [96, 16, k].map(|x| m.i32(x));
                    // 16 to 19 (its bit 4 is known).
                    let id = m.call(b, id, vec![c96]);
                    let x = m.bin(b, Bin::Or, id, sixteen);
                    let c = if turned { m.cmp(b, p, constant, x) } else { m.cmp(b, p, x, constant) };
                    let V::Inst(c) = c else { panic!("an instruction") };
                    let got = m.settled(&mut super::Asked::new(&m, Some([4, 1, 1])), c);
                    let holds = |x: u32| {
                        let (a, b) = if turned { (k, x) } else { (x, k) };
                        match p {
                            pred::IULT => a < b,
                            pred::IULE => a <= b,
                            pred::IUGT => a > b,
                            _ => a >= b,
                        }
                    };
                    let all: Vec<bool> = (16..20).map(holds).collect();
                    let want = all.iter().all(|&h| h == all[0]).then_some(all[0]);
                    assert_eq!(got, want, "{p} {k} {turned}");
                }
            }
        }
    }
}
