//! `Options::guard_chains` (mac, `VICTORY_GUARD_CHAINS=1`): what a branch
//! proved about several conditions together is not asked again of each.
//!
//! The title's lights ask of a sample "is there any light in it, red, green,
//! blue or the rest?" and go round the code if there is none. The lowering
//! makes the branch out of four conditions (`a ? false : b ? false : c ?
//! false : !d`), and guards what the code behind it writes with the same
//! four, one after another (`a ? x : b ? x : c ? x : d ? x : old`). Behind
//! the branch one of the four holds, whichever it is: the value is `x`.
//! No single condition is known there, so the clean-up's own rule
//! ([`super::FACTS`]) sees nothing.
//!
//! A chain ([`Module::given_by`]) gives `x` if any of its conditions holds.
//! What a branch's condition was is known in every block only that side of
//! the branch leads to; where it could not have been that without one of the
//! chain's conditions ([`Module::one_of`]), the chain is `x`.
//!
//! Why the proof is still about the same values: a chain in a block `r`
//! dominates reads conditions that are defined above the branch into `r`
//! (they are operands of its condition). A loop that computes them anew runs
//! a block not dominated by `r`, from which every way to the chain leads
//! through `r`, and so through the branch, again.
//!
//! Exact, and per lane: selects and boolean operations only, no memory, no
//! wave operation, no float arithmetic.
//!
//! The idea is from HybridMac by bobaknabe (GPL-3.0-or-later, 9921af4,
//! `opt/gather_opt.rs`, its first mode); written anew, with the proofs taken
//! from any mix of selects, ANDs, ORs and negations. Of its two other rules
//! one (a select after the diamond that already decided it) is [`super::decided`];
//! branches on a negation, turned round, are none in the title's forty dearest
//! programs, and that rule is left out.

use std::collections::{HashMap, HashSet};

use super::super::{Bin, Module, Op, Term, V};
use super::{map_operands, resolve};

/// How many conditions a chain may have.
const LINKS: u32 = 16;
/// How many steps a branch's condition is taken apart in.
const STEPS: u32 = 64;

impl Module {
    /// Whether `v` is the i1 constant `holds`.
    fn is_constant_bit(&self, v: V, holds: bool) -> bool {
        self.int_k(v) == Some((1, u64::from(holds)))
    }

    /// Whether some condition of `set` holds whenever `v` (an i1) is `holds`.
    /// `false` where that is not seen within `steps` steps.
    fn one_of(&self, v: V, holds: bool, set: &HashSet<V>, steps: &mut u32) -> bool {
        // (A constant that is not `holds`: that never happens.)
        if self.is_constant_bit(v, !holds) || holds && set.contains(&v) {
            return true;
        }
        let V::Inst(i) = v else { return false };
        if *steps == 0 {
            return false;
        }
        *steps -= 1;
        match self.insts[i as usize].op {
            Op::Bin(Bin::Xor, a, b) if self.is_constant_bit(b, true) => self.one_of(a, !holds, set, steps),
            Op::Bin(Bin::Xor, a, b) if self.is_constant_bit(a, true) => self.one_of(b, !holds, set, steps),
            // One of the two is `holds`, and it is not known which.
            Op::Bin(op @ (Bin::And | Bin::Or), a, b) if (op == Bin::Or) == holds => {
                self.one_of(a, holds, set, steps) && self.one_of(b, holds, set, steps)
            }
            // Either `c` and `t` is `holds`, or not `c` and `f` is.
            Op::Select(c, t, f) => {
                (self.one_of(t, holds, set, steps) || self.one_of(c, true, set, steps))
                    && (self.one_of(f, holds, set, steps) || self.one_of(c, false, set, steps))
            }
            _ => false,
        }
    }

    /// For the select `i`: a value, and two or more conditions any of which
    /// makes the select that value.
    fn given_by(&self, i: u32) -> Option<(V, HashSet<V>)> {
        let Op::Select(c, x, mut rest) = self.insts[i as usize].op else { return None };
        let mut set = HashSet::from([c]);
        for _ in 0..LINKS {
            let V::Inst(r) = rest else { break };
            match self.insts[r as usize].op {
                Op::Select(c, t, f) if t == x => {
                    set.insert(c);
                    rest = f;
                }
                // (Of i1 values, as every condition is.)
                Op::Bin(Bin::And, a, b) if (a == x || b == x) && self.int_bits(self.insts[r as usize].ty) == Some(1) => {
                    set.insert(if a == x { b } else { a });
                    break;
                }
                Op::Bin(Bin::Or, a, b) if self.is_constant_bit(x, true) => {
                    set.insert(a);
                    set.insert(b);
                    break;
                }
                _ => break,
            }
        }
        (set.len() >= 2).then_some((x, set))
    }

    /// Replaces the chains whose value a branch above them settled; returns
    /// how many.
    pub(crate) fn settle_guard_chains(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let chains: HashMap<u32, (V, HashSet<V>)> =
            self.blocks.iter().flat_map(|b| &b.body).filter_map(|&i| Some((i, self.given_by(i)?))).collect();
        if chains.is_empty() {
            return 0;
        }
        let tree = self.dominator_tree();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut settled = 0;
        // Down the dominator tree, with the branches taken on the way: each
        // condition, what it was, and the depth of the block that begins at.
        let mut known: Vec<(usize, V, bool)> = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        while let Some((b, depth)) = stack.pop() {
            while known.last().is_some_and(|k| k.0 >= depth) {
                known.pop();
            }
            // (Not the entry: a branch back to it is not its only way in.)
            if b != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                known.push((depth, c, b == t));
            }
            for &i in &self.blocks[b].body {
                if let Some((x, set)) = chains.get(&i)
                    && known.iter().any(|&(_, c, was)| {
                        let mut steps = STEPS;
                        self.one_of(c, was, set, &mut steps)
                    })
                {
                    repl[i as usize] = Some(*x);
                    settled += 1;
                }
            }
            stack.extend(tree.children[b].iter().map(|&c| (c, depth + 1)));
        }
        if settled == 0 {
            return 0;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| resolve(&repl, v));
        }
        for block in &mut self.blocks {
            if let Some(Term::CondBr(c, ..)) = &mut block.term {
                *c = resolve(&repl, *c);
            }
        }
        self.drop_dead();
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Attr;
    use super::super::check;
    use super::*;

    /// How the branch puts its four conditions together.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Ask {
        /// `a ? false : b ? false : c ? false : !d`, taken on false.
        Selects,
        /// `a | b | c | d`, taken on true.
        Ors,
        /// `!a & !b & !c & !d`, taken on false.
        Ands,
        /// `!(a ? true : b ? true : c | d)`, taken on false.
        Mixed,
        /// `a & b & c & d`, taken on false: one of them does *not* hold.
        NotAll,
        /// [`Ask::Selects`], the code on its true side.
        OtherSide,
    }

    /// What stands behind the branch.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Behind {
        /// The chains of all four, of a number and of a condition.
        All,
        /// ... but for the third.
        Three,
        /// ... with another value for the third.
        Other,
        /// The chains stand where both sides have met again.
        Joined,
    }

    /// A loop of four rounds, each with four conditions of its own, a branch
    /// on them, and the chains.
    fn program(ask: Ask, behind: Behind) -> Module {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let two = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(two);
        let input = m.function("dx.op.loadInput.i32", two, Some(Attr::ReadNone), false);
        let put = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(put);
        let store = m.function("dx.op.bufferStore.i32", put, Some(Attr::NoUnwind), false);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let [entry, head, code, join, exit] = std::array::from_fn(|_| m.new_block());
        let k: Vec<V> = (0..20).map(|n| m.i32(n)).collect();
        let (yes, no) = (m.bool(true), m.bool(false));
        m.terminate(entry, Term::Br(head));
        let round = m.phi(head, i32t);
        let conds: [V; 4] = std::array::from_fn(|n| {
            let at = m.bin(head, Bin::Shl, round, k[2]);
            let at = m.bin(head, Bin::Add, at, k[n]);
            let x = m.call(head, input, vec![k[4], at]);
            let bit = m.bin(head, Bin::And, x, k[3]);
            m.cmp(head, super::super::super::pred::EQ, bit, k[0])
        });
        let not = |m: &mut Module, v: V| m.bin(head, Bin::Xor, v, yes);
        let [a, b, c, d] = conds;
        // (`true`: the code is on the branch's true side.)
        let (asked, side) = match ask {
            Ask::Selects | Ask::OtherSide => {
                let v = not(&mut m, d);
                let v = m.select(head, c, no, v);
                let v = m.select(head, b, no, v);
                (m.select(head, a, no, v), ask == Ask::OtherSide)
            }
            Ask::Ors => {
                let v = m.bin(head, Bin::Or, c, d);
                let v = m.bin(head, Bin::Or, b, v);
                (m.bin(head, Bin::Or, a, v), true)
            }
            Ask::Ands => {
                let n = [a, b, c, d].map(|v| not(&mut m, v));
                let v = m.bin(head, Bin::And, n[0], n[1]);
                let v = m.bin(head, Bin::And, v, n[2]);
                (m.bin(head, Bin::And, v, n[3]), false)
            }
            Ask::Mixed => {
                let v = m.bin(head, Bin::Or, c, d);
                let v = m.select(head, b, yes, v);
                let v = m.select(head, a, yes, v);
                (not(&mut m, v), false)
            }
            Ask::NotAll => {
                let v = m.bin(head, Bin::And, a, b);
                let v = m.bin(head, Bin::And, v, c);
                (m.bin(head, Bin::And, v, d), false)
            }
        };
        m.terminate(head, if side { Term::CondBr(asked, code, join) } else { Term::CondBr(asked, join, code) });
        let at = if behind == Behind::Joined { join } else { code };
        let (new, old) = (m.call(at, input, vec![k[5], round]), m.call(at, input, vec![k[6], round]));
        let odd = m.bin(at, Bin::And, new, k[1]);
        let odd = m.cmp(at, super::super::super::pred::EQ, odd, k[1]);
        let third = if behind == Behind::Three { a } else { c };
        let other = if behind == Behind::Other { k[17] } else { new };
        // A guarded write's: `a ? new : b ? new : c ? new : d ? new : old`.
        let mut number = m.select(at, d, new, old);
        number = m.select(at, third, other, number);
        number = m.select(at, b, new, number);
        number = m.select(at, a, new, number);
        m.call(at, store, vec![k[7], number]);
        // A condition's, its last step an AND, read by a select.
        let mut holds = m.bin(at, Bin::And, d, odd);
        let gives = if behind == Behind::Other { no } else { odd };
        holds = m.select(at, third, gives, holds);
        holds = m.select(at, b, odd, holds);
        holds = m.select(at, a, odd, holds);
        let shown = m.select(at, holds, k[8], k[9]);
        m.call(at, store, vec![k[10], shown]);
        m.terminate(code, Term::Br(join));
        let next = m.bin(join, Bin::Add, round, k[1]);
        m.set_phi(round, vec![(k[0], entry), (next, join)]);
        let more = m.cmp(join, super::super::super::pred::IULT, next, k[4]);
        m.terminate(join, Term::CondBr(more, head, exit));
        m.terminate(exit, Term::Ret);
        m
    }

    /// How many selects are left.
    fn selects(m: &Module) -> usize {
        m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..))).count()
    }

    fn same(old: &Module, new: &Module, what: &str) {
        assert_eq!(check::ssa(new), Ok(()), "{what}");
        // (Whether the code behind the branch ran is seen in the stores.)
        let mut lengths = HashSet::new();
        for seed in 0..600 {
            let was = check::run(old, seed);
            lengths.insert(was.0.len());
            assert_eq!(was, check::run(new, seed), "{what}, seed {seed}");
        }
        assert!(lengths.len() >= 3, "{what}: both ways are taken ({lengths:?})");
    }

    /// Behind each form of the question the chains are gone, the stores are
    /// the same.
    #[test]
    fn a_settled_chain_is_its_value() {
        for ask in [Ask::Selects, Ask::Ors, Ask::Ands, Ask::Mixed] {
            let (old, mut new) = (program(ask, Behind::All), program(ask, Behind::All));
            // (The inner ends of a chain are chains of fewer conditions.)
            assert_eq!(new.settle_guard_chains(), 2, "{ask:?}");
            // (What is left: the branch's own, and the one that shows the bit.)
            let own = match ask {
                Ask::Selects => 3,
                Ask::Mixed => 2,
                _ => 0,
            };
            assert_eq!((selects(&old), selects(&new)), (own + 8, own + 1), "{ask:?}");
            same(&old, &new, &format!("{ask:?}"));
        }
    }

    /// Nothing is taken where the branch does not prove it, or the chain
    /// leaves one of the proved conditions out or gives another value for it.
    #[test]
    fn a_chain_that_is_not_settled_is_left() {
        for (ask, behind) in [
            (Ask::NotAll, Behind::All),
            (Ask::OtherSide, Behind::All),
            (Ask::Selects, Behind::Three),
            (Ask::Selects, Behind::Other),
            (Ask::Selects, Behind::Joined),
            (Ask::Ors, Behind::Three),
        ] {
            let mut m = program(ask, behind);
            let was = format!("{:?}{:?}", m.insts, m.blocks);
            assert_eq!(m.settle_guard_chains(), 0, "{ask:?} {behind:?}");
            assert_eq!(format!("{:?}{:?}", m.insts, m.blocks), was, "{ask:?} {behind:?}");
        }
    }

    /// The comparison above sees a chain settled wrongly.
    #[test]
    fn a_wrong_value_is_seen() {
        let old = program(Ask::Selects, Behind::Three);
        // (What the pass would leave if it took a chain of three for one of four.)
        let mut new = program(Ask::Selects, Behind::Three);
        let blocks: Vec<u32> = new.blocks.iter().flat_map(|b| b.body.clone()).collect();
        for i in blocks {
            if let Some((x, _)) = new.given_by(i)
                && new.int_bits(new.insts[i as usize].ty) == Some(32)
                && let Op::Select(c, _, _) = new.insts[i as usize].op
            {
                new.insts[i as usize].op = Op::Select(c, x, x);
            }
        }
        assert!((0..600).any(|seed| check::run(&old, seed) != check::run(&new, seed)));
    }
}
