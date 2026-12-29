//! `Options::decided_selects` (mac, `VICTORY_DECIDED_SELECTS=1`): where two
//! ways of a branch on `c` meet, a `select` on `c` is a join of its sides.
//!
//! ```text
//! br c, a, b                       br c, a, b
//! a: ..; br k    b: ..; br k   =>  a: ..; br k    b: ..; br k
//! k: r = select(c, x, y)           k: r = phi [x, a], [y, b]
//! ```
//!
//! The way a lane came by says already what `c` was. Exact, and per lane. What
//! `c` was is looked for along the only way into each of the two, and the same
//! `c` it is: it is made above the branch, and to be made anew a lane would
//! have to leave that way.
//!
//! The rule is one of HybridMac's `opt/gather_opt.rs` (bobaknabe, 9921af4,
//! GPL-3.0-or-later, its first mode); written anew.

use std::collections::HashMap;

use super::super::{Module, Op, Term, V, successors};

/// How many blocks up a way into a join is followed.
const UP: usize = 16;

impl Module {
    /// Runs the pass; returns how many selects it made joins.
    pub(crate) fn decided_selects(&mut self) -> usize {
        let reached = self.reached();
        let mut before: Vec<Vec<usize>> = vec![Vec::new(); self.blocks.len()];
        let mut home = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate().filter(|&(b, _)| reached[b]) {
            // (Twice, where both sides of a branch lead there.)
            successors(blk.term).iter().for_each(|&s| before[s].push(b));
            blk.phis.iter().chain(&blk.body).for_each(|&i| home[i as usize] = b);
        }
        let mut made = 0;
        for k in 0..self.blocks.len() {
            let [p, q] = before[k][..] else { continue };
            if p == q || p == k || q == k {
                continue;
            }
            let (by_p, by_q) = (self.known_by(p, k, &before), self.known_by(q, k, &before));
            let (mut body, mut joins) = (std::mem::take(&mut self.blocks[k].body), Vec::new());
            body.retain(|&i| {
                let Op::Select(c @ V::Inst(d), t, f) = self.insts[i as usize].op else { return true };
                let (Some(&at_p), Some(&at_q)) = (by_p.get(&c), by_q.get(&c)) else { return true };
                // (Made in `k`, it is another round's in the branch.)
                if at_p == at_q || home[d as usize] == k {
                    return true;
                }
                let from = |v: V, way: usize| match v {
                    V::Inst(i) if home[i as usize] == k => match &self.insts[i as usize].op {
                        Op::Phi(ways) => ways.iter().find(|w| w.1 == way).map(|w| w.0),
                        _ => None,
                    },
                    v => Some(v),
                };
                let (Some(x), Some(y)) = (from(if at_p { t } else { f }, p), from(if at_q { t } else { f }, q)) else { return true };
                self.insts[i as usize].op = Op::Phi(vec![(x, p), (y, q)]);
                joins.push(i);
                false
            });
            made += joins.len();
            self.blocks[k].body = body;
            self.blocks[k].phis.extend(joins);
        }
        made
    }

    /// What the conditions were of a lane that comes to `k` from `p`.
    fn known_by(&self, p: usize, k: usize, before: &[Vec<usize>]) -> HashMap<V, bool> {
        let (mut known, mut at, mut to) = (HashMap::new(), p, k);
        for _ in 0..UP {
            if let Some(Term::CondBr(c, yes, no)) = self.blocks[at].term
                && yes != no
            {
                // (The nearest branch on it has the say.)
                known.entry(c).or_insert(yes == to);
            }
            let [up] = before[at][..] else { break };
            if up == k {
                break;
            }
            (at, to) = (up, at);
        }
        known
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Module, Op, Term, V, pred};
    use super::super::check;

    /// A diamond on `c`, and behind it a select on `c`, or on `other`, of a
    /// number made above, one joined there, or one made there (`below`).
    fn program(other: bool, below: bool) -> (Module, usize, u32) {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let (rty, wty, main_ty) = (m.func_ty(i32t, vec![i32t, i32t]), m.func_ty(void, vec![i32t, i32t]), m.func_ty(void, vec![]));
        for t in [rty, wty, main_ty] {
            m.ptr(t);
        }
        let reads = m.function("dx.op.bufferLoad.i32", rty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", wty, Some(Attr::NoUnwind), false);
        m.function("main", main_ty, None, true);
        let [b, yes, no, k] = [(); 4].map(|()| m.new_block());
        let numbers = [0, 1, 2, 3].map(|n| m.i32(n));
        let [x, y, z, w] = numbers.map(|n| m.call(b, reads, vec![numbers[0], n]));
        let (c, d) = (m.cmp(b, pred::SLT, x, y), m.cmp(b, pred::SLT, z, w));
        m.terminate(b, Term::CondBr(c, yes, no));
        let one = m.call(yes, reads, vec![x, y]);
        m.terminate(yes, Term::Br(k));
        m.terminate(no, Term::Br(k));
        let joined = m.phi(k, i32t);
        m.set_phi(joined, vec![(one, yes), (z, no)]);
        let made = m.call(k, reads, vec![z, y]);
        let r @ V::Inst(i) = m.select(k, if other { d } else { c }, if below { made } else { joined }, w) else { unreachable!() };
        m.call(k, writes, vec![numbers[0], r]);
        m.call(k, writes, vec![numbers[1], made]);
        m.terminate(k, Term::Ret);
        (m, k, i)
    }

    #[test]
    fn a_choice_the_way_there_made_is_a_join() {
        for (other, below, made) in [(false, false, 1), (true, false, 0), (false, true, 0)] {
            let (mut m, k, i) = program(other, below);
            assert_eq!(m.decided_selects(), made, "{other} {below}");
            assert_eq!(check::ssa(&m), Ok(()));
            assert_eq!(m.blocks[k].phis.contains(&i), made == 1);
            if made == 1 {
                // The join's own side, not the join.
                let Op::Phi(ways) = &m.insts[i as usize].op else { panic!("no join") };
                assert_eq!(ways.len(), 2);
                assert!(ways.iter().all(|w| w.0 != V::Inst(m.blocks[k].phis[0])));
            }
            m.write();
        }
    }
}
