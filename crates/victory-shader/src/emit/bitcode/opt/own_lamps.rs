//! `Options::own_lamps` (mac, `VICTORY_OWN_LAMPS=1`): every lane goes through
//! the lamps of its own mask, not the wave through the lamps of all.
//!
//! After HybridMac by bobaknabe (https://github.com/TheHandsomeShr3k/HybridMac,
//! GPL-3.0-or-later), `emit/bitcode/opt/light_descalar.rs` of 9921af4; written
//! anew on 26 December 2026 with the same idea and stricter conditions (what
//! is told of below as "his" is that file's).
//!
//! The title's lighting has the well-known loop: a lane has a mask of 32 lamps,
//! `mine`, and the wave goes through the lamps of all its lanes together:
//!
//! ```text
//! rem = waveActiveBitOr(mine)
//! while rem != 0:
//!     all  = waveReadLaneFirst(rem)
//!     pick = firstbitlow(all)
//!     bit  = 1 << pick
//!     if (bit & mine) != 0: body(pick)
//!     rem  = all ^ bit
//! ```
//!
//! A lane waits while the others do lamps it does not have. With the switch it
//! takes the lowest of its own:
//!
//! ```text
//!     avail = all & left              (left: `mine` before the first round)
//!     if avail != 0: body(firstbitlow(avail))
//!     left = avail & (avail - 1)
//! ```
//!
//! **The same result, bit for bit.** The lamps a lane did are the bits of
//! `all & mine` of the first round, lowest first. After `j` rounds `all` has
//! lost its `j` lowest bits, and the lane's own lamp number `j` is not among
//! them (at least `j` bits of `all` are below it), so it is still there when the
//! lane comes to it: the lane does the same lamps in the same order, each at
//! its round or earlier. The rounds are as many as before.
//!
//! That holds where nothing but the lane's own sums tells one round from
//! another, which is what the conditions are about:
//! - the body only computes and reads: no stores, atomics, barriers,
//!   derivatives, discards, or operations across lanes; and it reads nothing of
//!   the round but `pick`: no value the loop's head makes of it either (his
//!   pass looks for the values themselves alone: one made of them in the head
//!   would stay the wave's);
//! - each join after the body is a sum: a round without a lamp leaves it as it
//!   was, and it goes back into the loop as it is;
//! - what the rest of the loop does each round (its head, its counter, the way
//!   out) knows nothing of the sums, and the loop is left when `all` is used up
//!   or after 32 rounds or more; and it *is* left when `all` is used up, in a
//!   block every round goes through (a round without a lamp left would take
//!   `firstbitlow(0)`, -1, for lamp 31, and do it a second time where a lane
//!   has it: found by Лада, with a model);
//! - nothing after the loop reads a sum as the last round *began* with it, nor
//!   what the loop makes of one: the last lamp may have come earlier;
//! - the loop is entered only with a lamp to do (`firstbitlow(0)` is a bit, too).
//!
//! In a body for the whole wave a value was often asked of its first lane.
//! Such a read goes where every lane had the same: made of `pick`, constants
//! and what the wave has in common, read through views the program does not
//! write, and from buffers only in a program that writes none (two views may be
//! of one buffer: [`super::same`]). A texture's handle of the lamp is marked as each lane's own.
//!
//! Which programs gain is the masks' doing: where all lanes have the same lamps
//! (a mask for a tile of the screen), nothing.

use std::collections::{HashMap, HashSet};

use super::super::{Bin, Inst, Module, Op, Term, Ty, V, for_each_operand, pred, successors};
use super::{Effect, Tree, map_operands};

/// The program's blocks as the conditions ask about them.
struct Shape {
    tree: Tree,
    /// The next block above each in the dominator tree.
    above: Vec<Option<usize>>,
    /// The block each instruction is in.
    home: Vec<Option<usize>>,
    /// By head: the blocks of each loop.
    loops: HashMap<usize, HashSet<usize>>,
}

impl Shape {
    fn dominates(&self, a: usize, b: usize) -> bool {
        let mut at = Some(b);
        while let Some(x) = at {
            if x == a {
                return true;
            }
            at = self.above[x];
        }
        false
    }

    fn home(&self, v: V) -> Option<usize> {
        match v {
            V::Inst(i) => self.home[i as usize],
            _ => None,
        }
    }

    /// Whether every loop around block `b` goes round `head`, too: lanes that
    /// are together at `head` were together at `b`'s last run.
    fn together(&self, b: usize, head: usize) -> bool {
        self.loops.values().all(|l| !l.contains(&b) || l.contains(&head))
    }
}

/// A loop over lamps, found and checked.
struct Lamps {
    head: usize,
    before: usize,
    latch: usize,
    body: usize,
    inside: HashSet<usize>,
    mine: V,
    all: V,
    pick: V,
    /// `bit & mine`, and `firstbitlow`'s function.
    hit: u32,
    low: u32,
    low_ty: Ty,
    /// Handles to mark as each lane's own, and reads of the first lane that go.
    handles: Vec<u32>,
    firsts: Vec<u32>,
}

/// A condition's parts ([`Module::of_two`]).
enum Logic {
    Not(V),
    /// Whether either is enough, and the two.
    Two(bool, V, V),
}

/// What is known of values being the same in every lane that runs the body
/// for one lamp.
struct Same<'a> {
    shape: &'a Shape,
    head: usize,
    inside: &'a HashSet<usize>,
    pick: V,
    /// Whether the program stores to a buffer.
    stored: bool,
    /// Looked at, or being looked at: a counter is the same in all lanes if
    /// it starts so and each step keeps it so. (One "no" is the whole
    /// answer's, so nothing rests on what was only being looked at.)
    seen: HashSet<u32>,
}

impl Module {
    /// Gives the loops over lamps each lane's own lamps. How many it took.
    pub(crate) fn own_lamps(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let shape = self.shape();
        let (effects, live) = (self.effects(), self.live());
        let found: Vec<Lamps> = shape.tree.order.iter().filter_map(|&head| self.lamps(&shape, &effects, &live, head)).collect();
        // (One loop inside another's body: the outer alone, whose body the
        // inner one's change is not looked at in.)
        let outer: Vec<usize> = (0..found.len()).filter(|&n| !found.iter().any(|o| o.inside.contains(&found[n].head))).collect();
        for &n in &outer {
            self.take_lamps(&found[n]);
        }
        outer.len()
    }

    fn shape(&self) -> Shape {
        let tree = self.dominator_tree();
        let mut above = vec![None; self.blocks.len()];
        for (b, below) in tree.children.iter().enumerate() {
            for &c in below {
                above[c] = Some(b);
            }
        }
        let mut home = vec![None; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                home[i as usize] = Some(b);
            }
        }
        let mut shape = Shape { tree, above, home, loops: HashMap::new() };
        for &b in &shape.tree.order {
            for &head in successors(self.blocks[b].term).iter() {
                if !shape.dominates(head, b) {
                    continue;
                }
                let mut blocks = shape.loops.remove(&head).unwrap_or_default();
                blocks.insert(head);
                let mut work = vec![b];
                while let Some(x) = work.pop() {
                    if blocks.insert(x) {
                        work.extend(&shape.tree.preds[x]);
                    }
                }
                shape.loops.insert(head, blocks);
            }
        }
        shape
    }

    /// The arguments after the opcode of a call of `name`.
    fn call_of(&self, v: V, name: &str, code: i64) -> Option<&[V]> {
        let V::Inst(i) = v else { return None };
        let Op::Call(_, args) = &self.insts[i as usize].op else { return None };
        (self.op_name(i) == Some(name) && self.int_value(*args.first()?) == Some(code)).then(|| &args[1..])
    }

    /// `x` of a read of the wave's first lane.
    fn first_of(&self, v: V) -> Option<V> {
        self.call_of(v, "waveReadLaneFirst.i32", 118).or_else(|| self.call_of(v, "waveReadLaneFirst.f32", 118)).map(|args| args[0])
    }

    /// For [`super::judge`]: the loops the pass would take.
    #[cfg(test)]
    pub(super) fn lamp_loops(&self) -> Vec<super::group::From> {
        let shape = self.shape();
        let (effects, live) = (self.effects(), self.live());
        let loops = shape.tree.order.iter().filter_map(|&head| self.lamps(&shape, &effects, &live, head));
        loops
            .filter_map(|l| {
                let V::Inst(rem) = self.first_or_own(l.all)?.0 else { return None };
                let Op::Phi(ways) = &self.insts[rem as usize].op else { return None };
                let all = ways.iter().find(|w| w.1 == l.before)?.0;
                let next = |&p: &u32| match &self.insts[p as usize].op {
                    Op::Phi(ways) if live[p as usize] => ways.iter().find(|w| w.1 == l.latch).map(|w| w.0),
                    _ => None,
                };
                let sums = self.blocks[l.head].phis.iter().filter_map(next).collect();
                Some(super::group::From { block: l.before, around: shape.loops[&l.head].clone(), sums, body: l.body, mine: l.mine, all, plain: false })
            })
            .collect()
    }

    /// Tests: where to begin a run about each of the choices `of`: at the
    /// nearest block all ways to it go through (what decided them lies behind
    /// that one), or its own.
    #[cfg(test)]
    pub(super) fn before_choices(&self, of: &HashSet<u32>, above: bool) -> HashMap<u32, usize> {
        let shape = self.shape();
        let at = |b: usize| if above { shape.above[b].unwrap_or(b) } else { b };
        of.iter().filter_map(|&i| Some((i, at(shape.home[i as usize]?)))).collect()
    }

    /// `x` of a read of the first lane, or of one a pixel program's helper
    /// lanes answer with their own (`Lower::helper_reads_own`); and the read.
    fn first_or_own(&self, v: V) -> Option<(V, V)> {
        if let Some(x) = self.first_of(v) {
            return Some((x, v));
        }
        let V::Inst(i) = v else { return None };
        let Op::Select(helper, own, first) = self.insts[i as usize].op else { return None };
        self.call_of(helper, "isHelperLane.i1", 221)?;
        (self.first_of(first) == Some(own)).then_some((own, first))
    }

    /// `v`'s two operands where it is `op`.
    fn two(&self, v: V, op: Bin) -> Option<(V, V)> {
        let V::Inst(i) = v else { return None };
        match self.insts[i as usize].op {
            Op::Bin(o, a, b) if o == op => Some((a, b)),
            _ => None,
        }
    }

    /// What `v` compares with 0, and whether it holds for 0.
    fn with_zero(&self, v: V) -> Option<(V, bool)> {
        let V::Inst(i) = v else { return None };
        let Op::Cmp(p @ (pred::EQ | pred::NE), a, b) = self.insts[i as usize].op else { return None };
        let x = match (self.int_value(a), self.int_value(b)) {
            (Some(0), None) => b,
            (None, Some(0)) => a,
            _ => return None,
        };
        Some((x, p == pred::EQ))
    }

    /// The loop over lamps that `head` is the head of, if it is one and every
    /// condition holds.
    fn lamps(&self, shape: &Shape, effects: &[Effect], live: &[bool], head: usize) -> Option<Lamps> {
        let around = shape.loops.get(&head)?;
        // The head: `if (1 << (firstbitlow(first(rem)) & 31) & mine) != 0`.
        let Some(Term::CondBr(cond, body, skip)) = self.blocks[head].term else { return None };
        let (hit, false) = self.with_zero(cond)? else { return None };
        let (a, b) = self.two(hit, Bin::And)?;
        let one_shifted = |v: V| self.two(v, Bin::Shl).filter(|s| self.int_value(s.0) == Some(1)).map(|s| s.1);
        let (bit, mine, mut pick) = match (one_shifted(a), one_shifted(b)) {
            (Some(by), None) => (a, b, by),
            (None, Some(by)) => (b, a, by),
            _ => return None,
        };
        while let Some((x, y)) = self.two(pick, Bin::And) {
            pick = match (self.int_value(x), self.int_value(y)) {
                (_, Some(31)) => x,
                (Some(31), _) => y,
                _ => return None,
            };
        }
        let &[all] = self.call_of(pick, "unaryBits.i32", 32)? else { return None };
        let (rem, first) = self.first_or_own(all)?;
        let ours = [cond, hit, bit, pick, all, first, rem];
        if ours.iter().any(|&v| shape.home(v) != Some(head)) || matches!(mine, V::Inst(_)) && shape.home(mine).is_none_or(|b| b == head || !shape.dominates(b, head)) {
            return None;
        }

        // Two ways into the head, and what is left of the lamps on each.
        let two_ways = |phi: V| -> Option<[(V, usize); 2]> {
            let V::Inst(i) = phi else { return None };
            let Op::Phi(ways) = &self.insts[i as usize].op else { return None };
            let &[x, y] = ways.as_slice() else { return None };
            match (around.contains(&x.1), around.contains(&y.1)) {
                (false, true) => Some([x, y]),
                (true, false) => Some([y, x]),
                _ => None,
            }
        };
        let [(at_first, before), (next, latch)] = two_ways(rem)?;
        let next_is = |v: V| self.two(v, Bin::Xor).is_some_and(|(x, y)| (x, y) == (bit, all) || (x, y) == (all, bit));
        if !next_is(next) || shape.tree.preds[head].len() != 2 {
            return None;
        }
        let after = shape.home(next)?;
        // A lane without the lamp goes straight there.
        if !matches!(self.blocks[skip].term, Some(Term::Br(t)) if t == after) || self.blocks[skip].phis.iter().chain(&self.blocks[skip].body).any(|&i| live[i as usize]) || shape.tree.preds[skip].len() != 1 {
            return None;
        }
        // Entered with a lamp to do: the only way in says so.
        let mut into = before;
        loop {
            let &[from] = shape.tree.preds[into].as_slice() else { return None };
            match self.blocks[from].term {
                Some(Term::Br(_)) => into = from,
                Some(Term::CondBr(c, t, f)) if t != f => {
                    match self.with_zero(c) {
                        Some((x, zero)) if x == at_first && into == if zero { f } else { t } => break,
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }

        // The body: from `body` to `after`, one way in.
        let mut inside = HashSet::new();
        let mut work = vec![body];
        while let Some(b) = work.pop() {
            if b == after || !inside.insert(b) {
                continue;
            }
            if b == head || b == skip || !around.contains(&b) || !shape.dominates(body, b) {
                return None;
            }
            work.extend(successors(self.blocks[b].term).iter());
        }
        // (No joins in its first block: the lane's own number is made there,
        // after them.)
        if shape.tree.preds[body].len() != 1 || inside.is_empty() || self.blocks[body].phis.iter().any(|&p| live[p as usize]) {
            return None;
        }

        // Which joins of the head are sums: left as they are by a round
        // without a lamp. The others are the round's.
        let mut sums = HashSet::new();
        for &p in self.blocks[after].phis.iter().filter(|&&p| live[p as usize]) {
            let Op::Phi(ways) = &self.insts[p as usize].op else { return None };
            let mut kept = ways.iter().filter(|w| w.1 == skip);
            let (Some(&(sum, _)), None) = (kept.next(), kept.next()) else { return None };
            let back = two_ways(sum)?[1];
            if shape.home(sum) != Some(head) || back != (V::Inst(p), latch) {
                return None;
            }
            sums.insert(sum);
        }
        // What the head makes of the round, and what the loop outside the body
        // makes of the sums and of the body.
        let mut round: HashSet<V> = self.blocks[head].phis.iter().map(|&p| V::Inst(p)).filter(|p| !sums.contains(p)).collect();
        let mut summed: HashSet<V> = sums.iter().copied().chain(self.blocks[after].phis.iter().map(|&p| V::Inst(p))).collect();
        let mut rest: Vec<usize> = around.iter().copied().filter(|b| !inside.contains(b)).collect();
        rest.sort_unstable();
        loop {
            let (had_round, had_summed) = (round.len(), summed.len());
            for &b in &rest {
                for &i in &self.blocks[b].body {
                    let (mut of_round, mut of_sums) = (V::Inst(i) == first, false);
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        of_round |= b == head && round.contains(&v);
                        of_sums |= summed.contains(&v) || shape.home(v).is_some_and(|h| inside.contains(&h));
                    });
                    if of_round {
                        round.insert(V::Inst(i));
                    }
                    if of_sums {
                        summed.insert(V::Inst(i));
                    }
                }
            }
            if (round.len(), summed.len()) == (had_round, had_summed) {
                break;
            }
        }
        // And what it makes of the sums as the round began: not of those the
        // round has added to, which are the same after the last one.
        let mut began = sums.clone();
        loop {
            let had = began.len();
            for &b in &rest {
                for &i in &self.blocks[b].body {
                    let mut of_began = false;
                    for_each_operand(&self.insts[i as usize].op, |v| of_began |= began.contains(&v));
                    if of_began {
                        began.insert(V::Inst(i));
                    }
                }
            }
            if began.len() == had {
                break;
            }
        }
        // Every round that goes on has gone through the latch, and before it
        // through a block that leaves when no lamp is left.
        let ends = rest.iter().any(|&b| match self.blocks[b].term {
            Some(Term::CondBr(c, t, f)) if shape.dominates(b, latch) => {
                !around.contains(&t) && self.ends(c, true, all, bit, next) || !around.contains(&f) && self.ends(c, false, all, bit, next)
            }
            _ => false,
        });
        if !ends {
            return None;
        }
        for &b in &rest {
            // Joins at the head and after the body alone, and nothing but
            // arithmetic (and the head's own question).
            if b != head && b != after && self.blocks[b].phis.iter().any(|&p| live[p as usize]) {
                return None;
            }
            for &i in &self.blocks[b].body {
                let v = V::Inst(i);
                let plain = v == first || self.op_name(i) == Some("isHelperLane.i1") || self.class(effects, i) == Effect::Pure;
                if !plain || self.derives(i) {
                    return None;
                }
            }
            // The ways through and out.
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                if summed.contains(&c) {
                    return None;
                }
                let (stays_t, stays_f) = (around.contains(&t), around.contains(&f));
                if !(stays_t && stays_f || !stays_t && self.used_up(shape, c, true, all, bit, next, &two_ways) || !stays_f && self.used_up(shape, c, false, all, bit, next, &two_ways)) {
                    return None;
                }
            } else if !matches!(self.blocks[b].term, Some(Term::Br(t)) if around.contains(&t)) {
                return None;
            }
        }
        for &p in self.blocks[head].phis.iter().filter(|&&p| live[p as usize]) {
            if !sums.contains(&V::Inst(p)) && summed.contains(&two_ways(V::Inst(p))?[1].0) {
                return None;
            }
        }

        // The body computes and reads, and knows only the lamp.
        let (mut handles, mut firsts) = (Vec::new(), Vec::new());
        let mut same = Same { shape, head, inside: &inside, pick, stored: self.stored(effects).buffers, seen: HashSet::new() };
        for &b in &inside {
            if !matches!(self.blocks[b].term, Some(Term::Br(_) | Term::CondBr(..))) {
                return None;
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term
                && c != cond
                && round.contains(&c)
            {
                return None;
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let mut knows = false;
                // (That the lane has a lamp is true in the body either way.)
                for_each_operand(&self.insts[i as usize].op, |v| knows |= v != pick && v != cond && round.contains(&v));
                if knows {
                    return None;
                }
                if let Some(x) = self.first_of(V::Inst(i)) {
                    if !self.same(&mut same, x, b, 0) {
                        return None;
                    }
                    firsts.push(i);
                    continue;
                }
                let fine = match self.class(effects, i) {
                    Effect::Pure => !self.derives(i),
                    Effect::Reads => self.op_name(i).is_some_and(|n| {
                        ["rawBufferLoad.", "bufferLoad.", "textureLoad.", "sampleLevel.", "sampleCmpLevelZero.", "sampleGrad.", "textureGather.", "textureGatherCmp.", "isHelperLane."].iter().any(|k| n.starts_with(k))
                    }),
                    Effect::Lanes => matches!(self.insts[i as usize].op, Op::Phi(_)),
                    Effect::Writes => false,
                };
                if !fine {
                    return None;
                }
                if let Some(args) = self.call_of(V::Inst(i), "createHandleFromHeap", 218)
                    && self.int_value(args[0]).is_none()
                    && self.int_value(args[2]) == Some(0)
                {
                    handles.push(i);
                }
            }
        }

        // Nobody else asks for what changes: `hit`, the condition, the lamp's
        // number outside the head, and the reads of the first lane that go.
        // And after the loop, no sum as a round began with it, nor what the
        // loop makes of one.
        let gone: HashSet<V> = firsts.iter().map(|&i| V::Inst(i)).collect();
        for &b in &shape.tree.order {
            let in_body = inside.contains(&b);
            if !around.contains(&b) {
                let mut read = matches!(self.blocks[b].term, Some(Term::CondBr(c, ..)) if began.contains(&c));
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    for_each_operand(&self.insts[i as usize].op, |v| read |= began.contains(&v));
                }
                if read {
                    return None;
                }
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let mut other = false;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    other |= v == hit && V::Inst(i) != cond || !in_body && (v == cond || v == pick && b != head || gone.contains(&v));
                });
                if other {
                    return None;
                }
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term
                && (c == hit || c == cond && b != head && !in_body)
            {
                return None;
            }
        }
        let (V::Inst(hit), V::Inst(p)) = (hit, pick) else { return None };
        let Op::Call(low, _) = self.insts[p as usize].op else { return None };
        let low_ty = self.insts[p as usize].ty;
        Some(Lamps { head, before, latch, body, inside, mine, all, pick, hit, low, low_ty, handles, firsts })
    }

    /// Whether `i` is a pixel's derivative or anything else that asks its
    /// neighbours without the name of a lane operation.
    fn derives(&self, i: u32) -> bool {
        let Some(name) = self.op_name(i) else { return false };
        let Op::Call(_, args) = &self.insts[i as usize].op else { return false };
        let code = args.first().and_then(|&a| self.int_value(a));
        name.starts_with("unary.") && matches!(code, Some(83..=86)) || ["calculateLOD", "eval", "deriv"].iter().any(|k| name.starts_with(k))
    }

    /// What condition `c` (an i1) is made of, as the lowering writes "not",
    /// "and" and "or" (the last two as selects, too).
    fn of_two(&self, c: V) -> Option<Logic> {
        let V::Inst(i) = c else { return None };
        let constant = |v: V| self.int_k(v).filter(|k| k.0 == 1).map(|k| k.1 != 0);
        match self.insts[i as usize].op {
            Op::Bin(Bin::Xor, a, b) if constant(b) == Some(true) => Some(Logic::Not(a)),
            Op::Bin(Bin::Xor, a, b) if constant(a) == Some(true) => Some(Logic::Not(b)),
            Op::Bin(op @ (Bin::Or | Bin::And), a, b) if self.int_bits(self.insts[i as usize].ty) == Some(1) => Some(Logic::Two(op == Bin::Or, a, b)),
            Op::Select(a, x, y) if constant(x) == Some(true) => Some(Logic::Two(true, a, y)),
            Op::Select(a, x, y) if constant(y) == Some(false) => Some(Logic::Two(false, a, x)),
            _ => None,
        }
    }

    /// Whether `c` being `leaves` says that `all` has no lamp left, or that 32
    /// rounds or more are done.
    #[allow(clippy::too_many_arguments)]
    fn used_up(&self, shape: &Shape, c: V, leaves: bool, all: V, bit: V, next: V, two_ways: &dyn Fn(V) -> Option<[(V, usize); 2]>) -> bool {
        let V::Inst(i) = c else { return false };
        let says = |x: V, leaves: bool| self.used_up(shape, x, leaves, all, bit, next, two_ways);
        match self.of_two(c) {
            Some(Logic::Not(x)) => return says(x, !leaves),
            // Left when either: both must say so. When both: one is enough.
            Some(Logic::Two(either, a, b)) => return if either == leaves { says(a, leaves) && says(b, leaves) } else { says(a, leaves) || says(b, leaves) },
            None => {}
        }
        match self.insts[i as usize].op {
            Op::Cmp(pred::EQ | pred::NE, a, b) => {
                let equal = matches!(self.insts[i as usize].op, Op::Cmp(pred::EQ, ..));
                equal == leaves && ((a, b) == (all, bit) || (a, b) == (bit, all) || self.with_zero(c).is_some_and(|(x, _)| x == next))
            }
            // A counter of the rounds, from 0 by 1.
            Op::Cmp(p @ (pred::IUGE | pred::IULT), count, most) => {
                let counts = |v: V| -> Option<bool> {
                    let (phi, by) = self.two(v, Bin::Add)?;
                    let [(from, _), (back, _)] = two_ways(phi)?;
                    let head = shape.home(all)?;
                    Some(self.int_value(by) == Some(1) && self.int_value(from) == Some(0) && back == v && shape.home(phi) == Some(head))
                };
                (p == pred::IUGE) == leaves && self.int_value(most).is_some_and(|k| (32..=i64::from(i32::MAX)).contains(&k)) && counts(count) == Some(true)
            }
            _ => false,
        }
    }

    /// The other way round: whether `c` is `leaves` whenever `all` has no lamp
    /// left after this round.
    fn ends(&self, c: V, leaves: bool, all: V, bit: V, next: V) -> bool {
        let V::Inst(i) = c else { return false };
        let says = |x: V, leaves: bool| self.ends(x, leaves, all, bit, next);
        match self.of_two(c) {
            Some(Logic::Not(x)) => return says(x, !leaves),
            // One of the two is enough where one decides.
            Some(Logic::Two(either, a, b)) => return if either == leaves { says(a, leaves) || says(b, leaves) } else { says(a, leaves) && says(b, leaves) },
            None => {}
        }
        match self.insts[i as usize].op {
            Op::Cmp(p @ (pred::EQ | pred::NE), a, b) => {
                (p == pred::EQ) == leaves && ((a, b) == (all, bit) || (a, b) == (bit, all) || self.with_zero(c).is_some_and(|(x, _)| x == next))
            }
            _ => false,
        }
    }

    /// Whether two values of one lane are the same by how they are made.
    fn made_alike(&self, a: V, b: V, depth: u32) -> bool {
        if a == b {
            return true;
        }
        let (V::Inst(x), V::Inst(y)) = (a, b) else { return false };
        match (&self.insts[x as usize].op, &self.insts[y as usize].op) {
            // (Nor may one be fused with another operation and the other not.)
            (Op::Bin(p, a, b), Op::Bin(q, c, d))
                if p == q && depth < 4 && self.insts[x as usize].ty == self.insts[y as usize].ty && self.contracts.contains(&x) == self.contracts.contains(&y) =>
            {
                self.made_alike(*a, *c, depth + 1) && self.made_alike(*b, *d, depth + 1)
            }
            _ => false,
        }
    }

    /// Whether `v` was, for its reader in block `at`, the same in every lane
    /// that ran the body for one lamp (helper lanes aside, which never asked
    /// another): made of the lamp's number, constants, what a wave has in
    /// common and what is read with those through views the program does not
    /// write.
    fn same(&self, s: &mut Same<'_>, v: V, at: usize, depth: u32) -> bool {
        if v == s.pick {
            return true;
        }
        let V::Inst(i) = v else { return matches!(v, V::Const(_)) };
        let Some(home) = s.shape.home(v) else { return false };
        let inside = s.inside.contains(&home);
        if !inside {
            // Made before the loop, by lanes that are together still (or were
            // where the value was read).
            let at = if s.inside.contains(&at) { s.head } else { at };
            if home == s.head || !s.shape.together(home, at) {
                return false;
            }
        }
        if depth > 64 {
            return false;
        }
        if !s.seen.insert(i) {
            return true;
        }
        if let Some((own, _)) = self.first_or_own(v) {
            // What the wave asked its first lane is the wave's; in the body,
            // where the read goes, the lane's own must be.
            return !inside || self.same(s, own, home, depth + 1);
        }
        let stored = s.stored;
        let mut all = |of: &[V]| of.iter().all(|&x| self.same(s, x, home, depth + 1));
        match &self.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => all(&[*a, *b]),
            Op::Cast(_, a) | Op::Extract(a, _) => all(&[*a]),
            Op::Select(a, b, c) => all(&[*a, *b, *c]),
            // Which way a lane came does not matter where all ways bring the
            // same.
            Op::Phi(ways) if inside => ways.iter().all(|w| self.made_alike(w.0, ways[0].0, 0)) && all(&[ways[0].0]),
            // A counter of a loop around this one.
            Op::Phi(ways) => s.shape.loops.contains_key(&home) && ways.len() == 2 && ways.iter().all(|w| self.same(s, w.0, w.1, depth + 1)),
            Op::Call(_, args) => {
                let name = self.op_name(i).unwrap_or("");
                let starts = |of: &[&str]| of.iter().any(|k| name.starts_with(k));
                if starts(&["waveActiveOp.", "waveActiveBit."]) {
                    !inside
                } else if starts(&["rawBufferLoad.", "bufferLoad."]) {
                    self.unordered(args[1]) == Some(false) && (!stored || self.host_tables.contains(&args[1])) && all(&args[1..])
                } else {
                    let known = ["createHandleFromHeap", "createHandleFromBinding", "annotateHandle", "legacyF16ToF32", "legacyF32ToF16"].contains(&name)
                        || starts(&["cbufferLoadLegacy.", "unary.", "unaryBits.", "binary.", "tertiary.", "dot"]);
                    known && !self.derives(i) && all(&args[1..])
                }
            }
            _ => false,
        }
    }

    fn take_lamps(&mut self, l: &Lamps) {
        let (hit, i32t) = (V::Inst(l.hit), self.insts[l.hit as usize].ty);
        let (minus, code) = (self.i32(u32::MAX), self.i32(32));
        let mut add = |ty: Ty, op: Op| {
            self.insts.push(Inst { ty, op });
            self.insts.len() as u32 - 1
        };
        let less = add(i32t, Op::Bin(Bin::Add, hit, minus));
        let next = add(i32t, Op::Bin(Bin::And, hit, V::Inst(less)));
        let left = add(i32t, Op::Phi(vec![(l.mine, l.before), (V::Inst(next), l.latch)]));
        let own = add(l.low_ty, Op::Call(l.low, vec![code, hit]));
        self.insts[l.hit as usize].op = Op::Bin(Bin::And, l.all, V::Inst(left));
        self.blocks[l.latch].body.extend([less, next]);
        self.blocks[l.head].phis.push(left);
        self.blocks[l.body].body.insert(0, own);

        let yes = self.bool(true);
        for &h in &l.handles {
            if let Op::Call(_, args) = &mut self.insts[h as usize].op {
                args[3] = yes;
            }
        }
        // The reads that go, and through them: `select(helper, x, first(x))`.
        let mut instead: HashMap<V, V> = l.firsts.iter().map(|&i| (V::Inst(i), self.first_of(V::Inst(i)).expect("a read of the first lane"))).collect();
        instead.insert(l.pick, V::Inst(own));
        for &b in &l.inside {
            for n in 0..self.blocks[b].phis.len() + self.blocks[b].body.len() {
                let block = &self.blocks[b];
                let i = if n < block.phis.len() { block.phis[n] } else { block.body[n - block.phis.len()] };
                if i == own {
                    continue;
                }
                map_operands(&mut self.insts[i as usize].op, |mut v| {
                    while let Some(&to) = instead.get(&v) {
                        v = to;
                    }
                    v
                });
            }
        }
        for &b in &l.inside {
            self.blocks[b].body.retain(|i| !l.firsts.contains(i));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Const, TypeDef};
    use super::*;

    /// A program with the loop, or with one thing in it that must keep the
    /// pass away.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Form {
        Compute,
        /// Its helper lanes answer the reads of the first lane themselves.
        Pixel,
        /// The body asks for what the head made of the lamp's number.
        HeadMade,
        /// ... for the round's number.
        Round,
        /// ... for the lane's lamps that the round found.
        Hit,
        /// ... for the first lane's own number.
        Lane,
        /// The body stores.
        Stores,
        /// A round without the lamp changes a join.
        OtherJoin,
        /// The loop is left after 8 rounds.
        Early,
        /// ... or when the lane's sum says so.
        SumLeaves,
        /// Entered with no lamps, too.
        Unguarded,
        /// Left after 40 rounds, whether lamps are left or not.
        CounterAlone,
        /// One branch goes on, as the title's pixel programs do: while a lamp
        /// is left and the rounds are not done.
        OneWayOut,
        /// While a lamp is left or fewer than 40 rounds are done.
        EitherGoesOn,
        /// What follows reads the sum as the last round began with it.
        Began,
        /// ... or what the block after the body makes of that sum.
        BeganMade,
        /// ... of the sum as the round left it, which is the same.
        SummedMade,
        /// The body's first block has a join (of its one way in).
        BodyJoin,
        /// The first lane is asked for what a buffer holds, in a program that
        /// writes buffers.
        StoresFirst,
        /// And in one that writes none.
        ReadsFirst,
    }

    /// Two words of 32 lamps, one after the other: a loop over the words
    /// around the loop over the lamps, as in the title's programs.
    fn program(form: Form) -> Module {
        let mut m = Module::default();
        let (i1, i8t, i32t, void) = (m.int(1), m.int(8), m.int(32), m.void());
        let i8p = m.ptr(i8t);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let properties = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let mut function = |name: &str, ret: Ty, args: &[Ty], attr: Attr| {
            let ty = m.func_ty(ret, args.to_vec());
            m.ptr(ty);
            m.function(name, ty, Some(attr), false)
        };
        let input = function("dx.op.loadInput.i32", i32t, &[i32t, i32t], Attr::ReadNone);
        let union = function("dx.op.waveActiveBit.i32", i32t, &[i32t, i32t, i8t], Attr::NoUnwind);
        let first = function("dx.op.waveReadLaneFirst.i32", i32t, &[i32t, i32t], Attr::NoUnwind);
        let helper = function("dx.op.isHelperLane.i1", i1, &[i32t], Attr::ReadOnly);
        let low = function("dx.op.unaryBits.i32", i32t, &[i32t, i32t], Attr::ReadNone);
        let heap = function("dx.op.createHandleFromHeap", handle, &[i32t, i32t, i1, i1], Attr::ReadNone);
        let annotate = function("dx.op.annotateHandle", handle, &[i32t, handle, properties], Attr::ReadNone);
        let read = function("dx.op.rawBufferLoad.i32", i32t, &[i32t, handle, i32t], Attr::ReadOnly);
        // (A lane's results, not a buffer's, in one form.)
        let store = if form == Form::ReadsFirst { "dx.op.storeOutput.i32" } else { "dx.op.rawBufferStore.i32" };
        let store = function(store, void, &[i32t, i32t], Attr::NoUnwind);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let k: Vec<V> = (0..33).map(|n| m.i32(n)).collect();
        let (no, or) = (m.bool(false), m.i8(1));
        let [c118, c120, c139, c216, c218, c221] = [118, 120, 139, 216, 218, 221].map(|n| m.i32(n));
        let shown = [m.i32(11), k[0]];
        let read_only = m.aggregate(properties, &shown);

        let [entry, word, guard, before, head, body, odd, even, joined, skip, after, latch, done, exit] = std::array::from_fn(|_| m.new_block());
        let ask = |m: &mut Module, b: usize, x: V| {
            let asked = m.call(b, first, vec![c118, x]);
            if form != Form::Pixel {
                return asked;
            }
            let own = m.call(b, helper, vec![c221]);
            m.select(b, own, x, asked)
        };
        m.terminate(entry, Term::Br(word));
        // The loop over the words.
        let (count, total) = (m.phi(word, i32t), m.phi(word, i32t));
        let mine = m.call(word, input, vec![k[4], count]);
        let any = m.call(word, union, vec![c120, mine, or]);
        m.terminate(word, Term::Br(guard));
        let none = m.cmp(guard, pred::EQ, any, k[0]);
        if form == Form::Unguarded {
            let never = m.cmp(guard, pred::EQ, count, k[7]);
            m.terminate(guard, Term::CondBr(never, done, before));
        } else {
            m.terminate(guard, Term::CondBr(none, done, before));
        }
        m.terminate(before, Term::Br(head));
        // The loop over the lamps.
        let (round, sum, other, rem) = (m.phi(head, i32t), m.phi(head, i32t), m.phi(head, i32t), m.phi(head, i32t));
        let all = ask(&mut m, head, rem);
        let pick = m.call(head, low, vec![k[32], all]);
        let small = m.bin(head, Bin::And, pick, k[31]);
        let bit = m.bin(head, Bin::Shl, k[1], small);
        let hit = m.bin(head, Bin::And, bit, mine);
        let has = m.cmp(head, pred::NE, k[0], hit);
        m.terminate(head, Term::CondBr(has, body, skip));
        // The body: two reads by the lamp's number, one of the second's two
        // ways to its address.
        let words = m.bin(body, Bin::Shl, count, k[5]);
        let number = match form {
            Form::HeadMade => small,
            Form::BodyJoin => {
                let join = m.phi(body, i32t);
                m.set_phi(join, vec![(pick, head)]);
                join
            }
            _ => pick,
        };
        let lamp = m.bin(body, Bin::Add, words, number);
        let asked = ask(&mut m, body, lamp);
        let raw = m.call(body, heap, vec![c218, asked, no, no]);
        let view = m.call(body, annotate, vec![c216, raw, read_only]);
        let one = m.call(body, read, vec![c139, view, asked]);
        let is_odd = m.bin(body, Bin::And, one, k[1]);
        let is_odd = m.cmp(body, pred::NE, is_odd, k[0]);
        let is_odd = m.bin(body, Bin::And, is_odd, has);
        m.terminate(body, Term::CondBr(is_odd, odd, even));
        let mut ways = Vec::new();
        for b in [odd, even] {
            let address = m.bin(b, Bin::Add, lamp, k[3]);
            ways.push((address, b));
            m.terminate(b, Term::Br(joined));
        }
        let address = m.phi(joined, i32t);
        m.set_phi(address, ways);
        let address = ask(&mut m, joined, address);
        let mut two = m.call(joined, read, vec![c139, view, address]);
        let more = match form {
            Form::Round => Some(round),
            Form::Hit => Some(hit),
            Form::Lane => {
                let own = m.call(joined, input, vec![k[4], k[2]]);
                Some(ask(&mut m, joined, own))
            }
            Form::StoresFirst | Form::ReadsFirst => Some(ask(&mut m, joined, one)),
            _ => None,
        };
        if let Some(more) = more {
            two = m.bin(joined, Bin::Xor, two, more);
        }
        if form == Form::Stores {
            m.call(joined, store, vec![k[5], two]);
        }
        let times = m.bin(joined, Bin::Mul, sum, k[31]);
        let new = m.bin(joined, Bin::Add, times, two);
        m.terminate(joined, Term::Br(after));
        m.terminate(skip, Term::Br(after));
        // After it.
        let (summed, others) = (m.phi(after, i32t), m.phi(after, i32t));
        m.set_phi(summed, vec![(sum, skip), (new, joined)]);
        m.set_phi(others, vec![(if form == Form::OtherJoin { k[0] } else { other }, skip), (one, joined)]);
        let next = m.bin(after, Bin::Xor, bit, all);
        let left_with = match form {
            Form::Began => sum,
            Form::BeganMade => m.bin(after, Bin::Add, sum, k[1]),
            Form::SummedMade => m.bin(after, Bin::Add, summed, k[1]),
            _ => summed,
        };
        let last = m.cmp(after, pred::EQ, all, bit);
        let one_way = matches!(form, Form::CounterAlone | Form::OneWayOut | Form::EitherGoesOn);
        m.terminate(after, if one_way { Term::Br(latch) } else { Term::CondBr(last, done, latch) });
        let rounds = m.bin(latch, Bin::Add, round, k[1]);
        let most = m.i32(match form {
            Form::Early => 8,
            Form::CounterAlone | Form::EitherGoesOn => 40,
            _ => 16384,
        });
        let mut goes_on = m.cmp(latch, pred::IULT, rounds, most);
        let (yes, not_last) = (m.bool(true), m.bool(true));
        let not_last = m.bin(latch, Bin::Xor, last, not_last);
        if form == Form::OneWayOut {
            goes_on = m.select(latch, not_last, goes_on, no);
        } else if form == Form::EitherGoesOn {
            goes_on = m.select(latch, not_last, yes, goes_on);
        }
        if form == Form::SumLeaves {
            let small = m.cmp(latch, pred::IULT, summed, most);
            goes_on = m.bin(latch, Bin::And, goes_on, small);
        }
        m.terminate(latch, Term::CondBr(goes_on, head, done));
        m.set_phi(round, vec![(k[0], before), (rounds, latch)]);
        m.set_phi(sum, vec![(total, before), (summed, latch)]);
        m.set_phi(other, vec![(k[9], before), (others, latch)]);
        m.set_phi(rem, vec![(any, before), (next, latch)]);
        let (so_far, seen) = (m.phi(done, i32t), m.phi(done, i32t));
        let (mut sums, mut lasts) = (vec![(total, guard), (summed, latch)], vec![(k[8], guard), (others, latch)]);
        if !one_way {
            sums.push((left_with, after));
            lasts.push((others, after));
        }
        m.set_phi(so_far, sums);
        m.set_phi(seen, lasts);
        m.call(done, store, vec![k[6], seen]);
        let counted = m.bin(done, Bin::Add, count, k[1]);
        let more = m.cmp(done, pred::IULT, counted, k[2]);
        m.terminate(done, Term::CondBr(more, word, exit));
        m.set_phi(count, vec![(k[0], entry), (counted, done)]);
        m.set_phi(total, vec![(k[17], entry), (so_far, done)]);
        m.call(exit, store, vec![k[7], so_far]);
        m.terminate(exit, Term::Ret);
        m
    }

    /// What one lane of a wave did: its stores, and how often it read.
    #[derive(Debug, PartialEq)]
    struct Did {
        stored: Vec<Vec<u64>>,
        reads: usize,
        /// The rounds in which the lane ran a body.
        bodies: Vec<usize>,
    }

    /// Runs one lane whose lamps are `mine` in a wave whose lamps are `all`.
    /// A read of the first lane gives the lane's own: what is asked is the
    /// same in every lane but for [`Form::Lane`], which is not run.
    fn run(m: &Module, mine: [u32; 2], all: [u32; 2]) -> Did {
        let mut made: Vec<Option<u64>> = vec![None; m.insts.len()];
        let mut did = Did { stored: Vec::new(), reads: 0, bodies: Vec::new() };
        let (mut words, mut heads) = (0, 0);
        let get = |made: &[Option<u64>], v: V| match v {
            V::Inst(i) => made[i as usize].expect("made before it is read"),
            V::Const(c) => match m.consts[c as usize].1 {
                Const::Int(x) => x as u64 & mask(m.int_bits(m.consts[c as usize].0).expect("an integer")),
                // (A view's properties.)
                _ => 0,
            },
            _ => panic!("not a number"),
        };
        let (mut b, mut from) = (0, usize::MAX);
        loop {
            let block = &m.blocks[b];
            let joined: Vec<(u32, u64)> = block
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(ways) = &m.insts[p as usize].op else { panic!("a join") };
                    (p, get(&made, ways.iter().find(|w| w.1 == from).expect("a value for the way taken").0))
                })
                .collect();
            joined.into_iter().for_each(|(p, x)| made[p as usize] = Some(x));
            for &i in &block.body {
                let whole = m.int_bits(m.insts[i as usize].ty).map_or(!0, mask);
                let value = match &m.insts[i as usize].op {
                    Op::Bin(op, x, y) => {
                        let (x, y) = (get(&made, *x), get(&made, *y));
                        match op {
                            Bin::Add => x.wrapping_add(y),
                            Bin::Mul => x.wrapping_mul(y),
                            Bin::And => x & y,
                            Bin::Xor => x ^ y,
                            Bin::Shl => x << (y & 31),
                            _ => panic!("no such arithmetic here"),
                        }
                    }
                    Op::Cmp(p, x, y) => {
                        let (x, y) = (get(&made, *x), get(&made, *y));
                        u64::from(match *p {
                            pred::EQ => x == y,
                            pred::NE => x != y,
                            pred::IULT => x < y,
                            _ => panic!("no such comparison here"),
                        })
                    }
                    Op::Select(c, x, y) => get(&made, if get(&made, *c) != 0 { *x } else { *y }),
                    Op::Call(f, args) => {
                        let args: Vec<u64> = args.iter().map(|&v| get(&made, v)).collect();
                        match m.funcs[*f as usize].name.as_str() {
                            "dx.op.loadInput.i32" => u64::from(mine[args[1] as usize]),
                            "dx.op.waveActiveBit.i32" => {
                                words += 1;
                                u64::from(all[words - 1])
                            }
                            "dx.op.waveReadLaneFirst.i32" => args[1],
                            "dx.op.isHelperLane.i1" => 0,
                            "dx.op.unaryBits.i32" => u64::from(if args[1] == 0 { u32::MAX } else { args[1].trailing_zeros() }),
                            "dx.op.createHandleFromHeap" => {
                                did.bodies.push(heads);
                                args[1]
                            }
                            "dx.op.annotateHandle" => args[1],
                            "dx.op.rawBufferLoad.i32" => {
                                did.reads += 1;
                                (args[1] * 1000 + args[2]).wrapping_mul(0x9E37_79B9) >> 7
                            }
                            _ => {
                                did.stored.push(args);
                                0
                            }
                        }
                    }
                    _ => panic!("no such instruction here"),
                };
                made[i as usize] = Some(value & whole);
            }
            from = b;
            b = match block.term {
                Some(Term::Br(t)) => t,
                Some(Term::CondBr(c, t, f)) => {
                    // (The heads' rounds are told by their only shift of 1.)
                    heads += usize::from(block.body.iter().any(|&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Shl, one, _) if m.int_value(one) == Some(1))));
                    if get(&made, c) != 0 { t } else { f }
                }
                _ => return did,
            };
        }
    }

    use super::super::mask;

    fn random(state: &mut u32) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        *state
    }

    /// Every lane of many waves stores what it did, by as many reads; and the
    /// wave runs the body in as many rounds as its busiest lane has lamps, no
    /// longer in as many as its lanes have together.
    #[test]
    fn a_lane_does_its_own_lamps_in_the_same_order() {
        for form in [Form::Compute, Form::Pixel, Form::ReadsFirst, Form::OneWayOut, Form::SummedMade] {
            let old = program(form);
            let mut new = program(form);
            assert_eq!(new.own_lamps(), 1, "{form:?}");
            assert_eq!(super::super::check::ssa(&new), Ok(()));
            assert!(new.blocks.iter().flat_map(|b| &b.body).filter(|&&i| new.op_name(i) == Some("waveReadLaneFirst.i32")).count() == 1, "the head's alone");
            let mut state = 0x2545_F491u32;
            let (mut rounds_before, mut rounds_after) = (0, 0);
            for wave in 0..200 {
                let mut lanes = [[0u32; 2]; 8];
                for lane in &mut lanes {
                    for word in lane {
                        // Few lamps, many, all, and the highest alone.
                        *word = match wave % 5 {
                            0 => random(&mut state) & random(&mut state) & random(&mut state),
                            1 => random(&mut state),
                            2 => random(&mut state) & 0x8000_0001,
                            3 => 1 << (random(&mut state) & 31),
                            _ => random(&mut state) | random(&mut state),
                        };
                    }
                }
                let all = [0, 1].map(|w| lanes.iter().fold(0, |sum, l| sum | l[w]));
                let (mut before, mut after) = (HashSet::new(), HashSet::new());
                for mine in lanes {
                    let (was, is) = (run(&old, mine, all), run(&new, mine, all));
                    assert_eq!((was.stored, was.reads), (is.stored, is.reads), "{form:?}: {mine:x?} of {all:x?}");
                    // Each lamp once.
                    assert_eq!((was.bodies.len(), is.bodies.len()), (lamps_of(mine), lamps_of(mine)));
                    before.extend(was.bodies);
                    after.extend(is.bodies);
                }
                rounds_before += before.len();
                rounds_after += after.len();
            }
            assert!(rounds_after < rounds_before, "{rounds_before} -> {rounds_after}");
        }
    }

    fn lamps_of(mine: [u32; 2]) -> usize {
        (mine[0].count_ones() + mine[1].count_ones()) as usize
    }

    /// The lamp's texture is each lane's own now, and says so.
    #[test]
    fn the_lamps_handles_are_marked() {
        let marks = |m: &Module| -> Vec<Option<i64>> {
            let all = m.blocks.iter().flat_map(|b| &b.body);
            all.filter_map(|&i| m.call_of(V::Inst(i), "createHandleFromHeap", 218)).map(|args| m.int_value(args[2])).collect()
        };
        let mut m = program(Form::Compute);
        assert_eq!(marks(&m), [Some(0)]);
        m.own_lamps();
        assert_eq!(marks(&m), [Some(-1)]);
    }

    /// Each condition on its own keeps the pass away, and the module as it was.
    #[test]
    fn a_loop_that_knows_its_round_is_left() {
        use Form::*;
        let mut taken = Vec::new();
        for form in [HeadMade, Round, Hit, Lane, Stores, OtherJoin, Early, SumLeaves, Unguarded, CounterAlone, EitherGoesOn, Began, BeganMade, BodyJoin, StoresFirst] {
            let mut m = program(form);
            let was = format!("{:?}{:?}", m.insts, m.blocks);
            if m.own_lamps() != 0 || format!("{:?}{:?}", m.insts, m.blocks) != was {
                taken.push(form);
            }
        }
        assert!(taken.is_empty(), "{taken:?}");
    }

    /// The programs above are ones: the plain one has the types it says.
    #[test]
    fn the_test_program_is_whole() {
        for form in [Form::Compute, Form::Pixel, Form::Early] {
            let m = program(form);
            assert_eq!(super::super::check::ssa(&m), Ok(()));
            assert!(m.types.iter().any(|t| matches!(t, TypeDef::Struct(Some(n), _) if n == "dx.types.Handle")));
        }
    }
}
