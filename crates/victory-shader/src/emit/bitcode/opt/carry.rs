//! What follows from values a pass found, and nothing else: the passes behind
//! switches of their own ([`super::lds_bounds`], [`super::typed_fuse`]) do not
//! run the clean-up over the whole program, so that such a switch is measured
//! for what it does itself and not for a clean-up that is off.
//!
//! (What nothing reads any more stays in its block and is not written:
//! [`Module::live`].)

use super::super::{Block, Module, Op, Term, V};
use super::{map_operands, resolve};

impl Module {
    /// Puts the values of `found` (by instruction) in place of those
    /// instructions. Where a reader has a constant for one of them now and an
    /// answer with it, that goes on in the same way; a branch on such a
    /// constant goes one way, and a join left with one value is that value.
    /// Exact. Which blocks' branches or ways in changed.
    pub(super) fn carry(&mut self, mut found: Vec<Option<V>>) -> Vec<bool> {
        let mut changed_ways = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return changed_ways;
        }
        // (The blocks the entry reaches as things are.)
        let order = self.dominator_tree().order;
        loop {
            let mut again = false;
            let mut one_way = false;
            for &b in &order {
                for n in 0..self.blocks[b].phis.len() {
                    let p = self.blocks[b].phis[n];
                    if found[p as usize].is_some() {
                        continue;
                    }
                    let mut met = changed_ways[b];
                    map_operands(&mut self.insts[p as usize].op, |v| {
                        let new = resolve(&found, v);
                        met |= new != v;
                        new
                    });
                    let Op::Phi(ways) = &self.insts[p as usize].op else { continue };
                    let mut others = ways.iter().map(|w| w.0).filter(|&v| v != V::Inst(p));
                    if let (true, Some(v)) = (met, others.next())
                        && others.all(|o| o == v)
                    {
                        found[p as usize] = Some(v);
                        again = true;
                    }
                }
                for n in 0..self.blocks[b].body.len() {
                    let i = self.blocks[b].body[n];
                    if found[i as usize].is_some() {
                        continue;
                    }
                    let mut known = false;
                    map_operands(&mut self.insts[i as usize].op, |v| {
                        let new = resolve(&found, v);
                        known |= new != v && matches!(new, V::Const(_));
                        new
                    });
                    if known && let Some(v) = self.simplify(i, &mut again) {
                        found[i as usize] = Some(v);
                        again = true;
                    }
                }
                let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else { continue };
                let new = resolve(&found, c);
                if new == c {
                    continue;
                }
                self.blocks[b].term = Some(Term::CondBr(new, t, f));
                let Some((_, k)) = self.int_k(new).filter(|_| t != f) else { continue };
                let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
                self.blocks[b].term = Some(Term::Br(taken));
                for &p in &self.blocks[not].phis {
                    if let Op::Phi(ways) = &mut self.insts[p as usize].op {
                        ways.retain(|w| w.1 != b);
                    }
                }
                for x in [b, taken, not] {
                    changed_ways[x] = true;
                }
                one_way = true;
            }
            if one_way {
                // Joins of blocks nothing comes to any more.
                let reached = self.reached();
                for &b in order.iter().filter(|&&b| reached[b]) {
                    for &p in &self.blocks[b].phis {
                        if let Op::Phi(ways) = &mut self.insts[p as usize].op {
                            let before = ways.len();
                            ways.retain(|w| reached[w.1]);
                            changed_ways[b] |= ways.len() != before;
                        }
                    }
                }
            }
            if !again && !one_way {
                break;
            }
        }
        for blk in &mut self.blocks {
            blk.phis.retain(|&i| found[i as usize].is_none());
            blk.body.retain(|&i| found[i as usize].is_none());
        }
        // A block no branch goes to any more is empty: what it stored would
        // keep alive all that was worked out for it alone.
        let reached = self.reached();
        for &b in order.iter().filter(|&&b| !reached[b]) {
            self.blocks[b] = Block { term: Some(Term::Ret), ..Block::default() };
        }
        changed_ways
    }
}
