//! `Options::first_cascade` (mac, `VICTORY_FIRST_CASCADE=1`): the search for the
//! first cascade of the sun's shadow that holds a point ends when it is found.
//!
//! The title's compiler works out where the point lies in every cascade, sets
//! a bit of a mask for each that holds it, takes the lowest bit set
//! (`firstbitlow`) and chooses among what it worked out by that number:
//!
//! ```text
//! mask = 8;                 if (inside(p0)) mask |= 1;
//! p1 = ..;                  if (inside(p1)) mask |= 2;
//! p2 = ..;                  if (inside(p2)) mask |= 4;
//! p3 = ..;                  n = firstbitlow(mask);
//! p = n == 1 ? p1 : p0;     p = n == 2 ? p2 : p;     p = n == 3 ? p3 : p;
//! ```
//!
//! On the console all lanes go through all of it anyway. Here a lane whose
//! mask has a bit below the next one leaves for the end: no later bit can be
//! the lowest, and what was not worked out is a 0 nothing chooses.
//!
//! Exact, and by the program's own shape, not by its name:
//!
//! - the mask only gains bits, each above those before it, so that
//!   `firstbitlow` of what a lane leaves with is that of the whole mask;
//! - what is skipped is read after the end only as the side of a `select` taken
//!   where `n` is a number the lane has not; whatever else is read there is
//!   worked out before the way out, or there is no way out;
//! - nothing on the way stores, meets other lanes or takes a derivative;
//! - all ways lead from the first to the end, and none back.
//!
//! A way out that skips no read of memory is not made.
//!
//! Mac: the idea is larp's (larp-macos 7ee22266, commit 408a6127, GPL-3.0; its
//! forms of two fog programs look for the cascade in a loop); nothing of its
//! shaders is taken, this is a rule over what the lowering made of any program.

use std::collections::{HashMap, HashSet};

use super::super::{Bin, Block, Module, Op, Term, TypeDef, V, for_each_operand, pred, successors};
use super::map_operands;

/// `dx.op.unaryBits.i32`'s "first bit from the low end".
const FIRST_BIT_LOW: i64 = 32;
/// Blocks between the first way out and the end, at most.
const BLOCKS: usize = 64;
/// Of a value nothing reads.
const NEVER: u32 = u32::MAX;

/// A way out: where `mask` has a bit of `low`, the lowest bit set is `top` or
/// one below it.
#[derive(Clone, Copy, Debug)]
struct Exit {
    mask: u32,
    low: u32,
    top: u32,
}

/// The blocks from the first way out to the end.
struct Region {
    /// In an order in which each comes after those that lead to it. The last
    /// is the end's (of its body, what stands before `firstbitlow`).
    blocks: Vec<usize>,
    /// How many instructions of the first block's body come before the last one
    /// there that may not move: they are no part of this.
    before: usize,
    /// Those every way goes through.
    trunk: HashSet<usize>,
    /// Its instructions in that order: the instruction, the number of its block in
    /// `blocks`, and whether it is a join.
    insts: Vec<(u32, usize, bool)>,
    /// Per instruction: its place in `insts`.
    place: HashMap<u32, usize>,
}

/// Where the instructions go, for the ways out decided on.
struct Plan {
    exits: Vec<Exit>,
    /// Per instruction of [`Region::insts`]: the block (its number) and how many
    /// ways out of that block come before it; and how many come before it in all.
    to: Vec<((usize, usize), usize)>,
}

impl Module {
    /// Ends such searches early. How many.
    pub(crate) fn first_cascade(&mut self) -> usize {
        let reached = self.reached();
        let bodies = self.blocks.iter().zip(reached).filter(|(_, r)| *r).flat_map(|(b, _)| &b.body);
        let chosen: Vec<u32> = bodies.copied().filter(|&i| self.first_bit_low(i).is_some()).collect();
        chosen.into_iter().filter(|&i| self.leave_early(i)).count()
    }

    /// The mask whose lowest bit instruction `i` finds.
    fn first_bit_low(&self, i: u32) -> Option<u32> {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.unaryBits.i32" && self.int_value(args[0]) == Some(FIRST_BIT_LOW) => match args[1] {
                V::Inst(mask) => Some(mask),
                _ => None,
            },
            _ => None,
        }
    }

    /// The ways out there may be for the choice by `mask`, first to last.
    fn ways_out(&self, mask: u32) -> Vec<Exit> {
        let one_more = |at: u32| -> Option<(V, u32)> {
            let Op::Select(_, t, f) = self.insts[at as usize].op else { return None };
            let with = |more: V, before: V| {
                let V::Inst(more) = more else { return None };
                let Op::Bin(Bin::Or, a, b) = self.insts[more as usize].op else { return None };
                let k = if a == before { b } else if b == before { a } else { return None };
                let (32, k) = self.int_k(k)? else { return None };
                k.is_power_of_two().then(|| (before, k.trailing_zeros()))
            };
            with(t, f).or_else(|| with(f, t))
        };
        let (mut exits, mut at, mut above) = (Vec::new(), mask, 32);
        while let Some((before, bit)) = one_more(at)
            && bit < above
        {
            if above == 32 && bit < 31 {
                exits.push(Exit { mask, low: (2 << bit) - 1, top: bit });
            }
            above = bit;
            let V::Inst(before) = before else { break };
            if bit > 0 {
                exits.push(Exit { mask: before, low: (1 << bit) - 1, top: bit - 1 });
            }
            at = before;
        }
        exits.reverse();
        exits
    }

    /// The blocks from the one that has `first` to the one that has `end`.
    fn region(&self, first: u32, end: u32) -> Option<Region> {
        let tree = self.dominator_tree();
        let (mut number, mut above, mut home) = (vec![usize::MAX; self.blocks.len()], vec![usize::MAX; self.blocks.len()], vec![usize::MAX; self.insts.len()]);
        for (n, &b) in tree.order.iter().enumerate() {
            number[b] = n;
            tree.children[b].iter().for_each(|&c| above[c] = b);
            self.blocks[b].phis.iter().chain(&self.blocks[b].body).for_each(|&i| home[i as usize] = b);
        }
        let (from, to) = (home[first as usize], home[end as usize]);
        if from == usize::MAX || to == usize::MAX {
            return None;
        }
        let mut trunk = HashSet::from([to]);
        let mut at = to;
        while at != from {
            at = *above.get(at)?;
            trunk.insert(at);
        }
        // All that is reached from the first without going through the end.
        let (mut blocks, mut work) = (HashSet::from([from, to]), if from == to { vec![] } else { vec![from] });
        while let Some(b) = work.pop() {
            let next = successors(self.blocks[b].term);
            if next.is_empty() || blocks.len() > BLOCKS {
                return None;
            }
            for &s in next.iter() {
                if number[s] <= number[b] {
                    return None;
                }
                if blocks.insert(s) {
                    work.push(s);
                }
            }
        }
        if blocks.iter().any(|&b| b != from && tree.preds[b].iter().any(|p| !blocks.contains(p) || *p == to)) {
            return None;
        }
        let mut blocks: Vec<usize> = blocks.into_iter().collect();
        blocks.sort_by_key(|&b| number[b]);
        // (The end comes last: every way leads to it.)
        if blocks.last() != Some(&to) {
            return None;
        }
        // (A loop whose way back is in here: its joins at the top would read what
        // is worked out below them.)
        if tree.preds[from].iter().any(|p| blocks.contains(p)) {
            return None;
        }
        let body = &self.blocks[from].body;
        let before = body.iter().position(|&i| i == first).map_or(0, |at| body[..at].iter().rposition(|&i| !self.may_move(i)).map_or(0, |k| k + 1));
        let mut insts = Vec::new();
        for (n, &b) in blocks.iter().enumerate() {
            insts.extend(self.blocks[b].phis.iter().map(|&i| (i, n, true)));
            let skipped = if b == from { before } else { 0 };
            insts.extend(self.blocks[b].body.iter().skip(skipped).take_while(|&&i| i != end).map(|&i| (i, n, false)));
        }
        let place = insts.iter().enumerate().map(|(k, i)| (i.0, k)).collect();
        Some(Region { blocks, before, trunk, insts, place })
    }

    /// Whether instruction `i` only computes or reads, alike wherever it stands
    /// between two stores and whichever lanes run it.
    fn may_move(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => true,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or("");
                // (Its operations from 83 on are the derivatives.)
                if name == "unary.f32" {
                    return self.int_value(args[0]).is_some_and(|op| op < 83);
                }
                self.reads_buffer(i)
                    || ["binary.", "tertiary.", "unaryBits.", "isSpecialFloat.", "legacyF16ToF32", "legacyF32ToF16", "createHandleFrom", "annotateHandle"].iter().any(|n| name.starts_with(n))
            }
            _ => false,
        }
    }

    fn reads_buffer(&self, i: u32) -> bool {
        matches!(&self.insts[i as usize].op, Op::Call(f, _) if ["dx.op.rawBufferLoad.", "dx.op.bufferLoad.", "dx.op.cbufferLoadLegacy."].iter().any(|n| self.funcs[*f as usize].name.starts_with(n)))
    }

    /// The search that ends with `end`, a `firstbitlow`, left as soon as it can
    /// be. Whether it can be anywhere.
    fn leave_early(&mut self, end: u32) -> bool {
        let Some(mask) = self.first_bit_low(end) else { return false };
        let mut exits = self.ways_out(mask);
        let Some(first) = exits.first() else { return false };
        let Some(region) = self.region(first.mask, end) else { return false };
        if exits.iter().any(|e| !region.place.contains_key(&e.mask)) || region.insts.iter().any(|&(i, _, join)| !join && !self.may_move(i)) {
            return false;
        }
        let read = self.read_after(&region, end);
        loop {
            if exits.is_empty() {
                return false;
            }
            match self.ways_kept(&region, &read, mask, &exits) {
                Ok(plan) => {
                    self.lay_out(&region, &read, mask, end, &plan);
                    return true;
                }
                Err(n) => drop(exits.remove(n)),
            }
        }
    }

    /// Per instruction: the least number the choice may have where something
    /// after the region reads it ([`NEVER`]: nothing does).
    fn read_after(&self, region: &Region, end: u32) -> Vec<u32> {
        let mut read = vec![NEVER; self.insts.len()];
        let mut by = |v: V, n: u32| {
            if let V::Inst(i) = v
                && region.place.contains_key(&i)
            {
                // (Only a number can be a 0 instead.)
                let number = matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Int(_) | TypeDef::Float);
                read[i as usize] = read[i as usize].min(if number { n } else { 0 });
            }
        };
        let last = region.blocks.last().copied();
        let reached = self.reached();
        for (b, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body).filter(|i| !region.place.contains_key(i) && **i != end) {
                let op = &self.insts[i as usize].op;
                let chosen = match op {
                    Op::Select(c, t, f) => self.asks_for(*c, end).map(|n| (n, *t, *f)),
                    _ => None,
                };
                match chosen {
                    Some((n, t, f)) => {
                        by(t, n);
                        by(f, 0);
                    }
                    None => for_each_operand(op, |v| by(v, 0)),
                }
            }
            if let (Some(Term::CondBr(c, ..)), true) = (blk.term, Some(b) == last || !region.blocks.contains(&b)) {
                by(c, 0);
            }
        }
        for md in &self.mds {
            if let super::super::MdDef::Value(_, v) = md {
                by(*v, 0);
            }
        }
        read
    }

    /// The number `c` compares the choice `end` with, for the same.
    fn asks_for(&self, c: V, end: u32) -> Option<u32> {
        let V::Inst(c) = c else { return None };
        let Op::Cmp(pred::EQ, a, b) = self.insts[c as usize].op else { return None };
        let k = if a == V::Inst(end) { b } else if b == V::Inst(end) { a } else { return None };
        self.int_k(k).filter(|k| k.0 == 32 && k.1 < 32).map(|k| k.1 as u32)
    }

    /// Where everything goes with these ways out; or the number of one there
    /// cannot be, or that saves nothing.
    fn ways_kept(&self, region: &Region, read: &[u32], mask: u32, exits: &[Exit]) -> Result<Plan, usize> {
        let at = |i: u32| region.place[&i];
        // The ways out that come before place `k`, those before whole block `n`.
        let block_of = |e: &Exit| region.insts[at(e.mask)].1;
        let before_end_of = |n: usize| exits.iter().filter(|e| block_of(e) <= n).count();
        // What is needed by a lane that did not take the first `n` ways out.
        let left = |n: usize| if n == 0 { 0 } else { exits[n - 1].top + 1 };
        let mut need: Vec<u32> = region.insts.iter().map(|i| read[i.0 as usize]).collect();
        for (n, e) in exits.iter().enumerate() {
            need[at(e.mask)] = need[at(e.mask)].min(left(n));
        }
        let all = if exits.last().is_some_and(|e| e.mask == mask) { exits.len() - 1 } else { exits.len() };
        need[at(mask)] = need[at(mask)].min(left(all));
        for (n, &b) in region.blocks[..region.blocks.len() - 1].iter().enumerate() {
            if let Some(Term::CondBr(V::Inst(c), ..)) = self.blocks[b].term
                && let Some(&k) = region.place.get(&c)
            {
                need[k] = need[k].min(left(before_end_of(n)));
            }
        }
        for k in (0..region.insts.len()).rev() {
            if need[k] == NEVER {
                continue;
            }
            let n = need[k];
            for_each_operand(&self.insts[region.insts[k].0 as usize].op, |v| {
                if let V::Inst(i) = v
                    && let Some(&o) = region.place.get(&i)
                {
                    need[o] = need[o].min(n);
                }
            });
        }
        let mut to = Vec::with_capacity(region.insts.len());
        for (k, &(_, block, join)) in region.insts.iter().enumerate() {
            // The first way out taken by lanes that need it: it stands before.
            let bound = exits.iter().position(|e| need[k] != NEVER && e.top >= need[k]);
            let here = before_end_of(block);
            let first_here = exits.iter().filter(|e| block_of(e) < block).count();
            to.push(match bound {
                _ if join => {
                    if let Some(e) = bound.filter(|&e| e < first_here) {
                        return Err(e);
                    }
                    ((block, 0), first_here)
                }
                Some(e) if e < first_here => {
                    // From a later block: one that every lane came to.
                    if !region.trunk.contains(&region.blocks[block]) {
                        return Err(e);
                    }
                    let its = block_of(&exits[e]);
                    ((its, e - exits.iter().filter(|x| block_of(x) < its).count()), e)
                }
                Some(e) if e < here => ((block, e - first_here), e),
                _ => ((block, here - first_here), here),
            });
        }
        for n in 0..exits.len() {
            let saves = |(k, t): (usize, &((usize, usize), usize))| t.1 == n + 1 && need[k] != NEVER && self.reads_buffer(region.insts[k].0);
            if !to.iter().enumerate().any(saves) {
                return Err(n);
            }
        }
        Ok(Plan { exits: exits.to_vec(), to })
    }

    /// Splits the blocks at the ways out and puts everything in its place.
    fn lay_out(&mut self, region: &Region, read: &[u32], mask: u32, end: u32, plan: &Plan) {
        let old = self.insts.len();
        let last = region.blocks.len() - 1;
        let mut parts: Vec<Vec<Vec<u32>>> = vec![vec![Vec::new()]; region.blocks.len()];
        let block_of = |e: &Exit| region.insts[region.place[&e.mask]].1;
        parts[0][0].extend(&self.blocks[region.blocks[0]].body[..region.before]);
        plan.exits.iter().for_each(|e| parts[block_of(e)].push(Vec::new()));
        for (&(i, _, join), &((block, part), _)) in region.insts.iter().zip(&plan.to) {
            if !join {
                parts[block][part].push(i);
            }
        }
        // What follows the search, in a block of its own.
        let after = self.new_block();
        let b = region.blocks[last];
        let from = self.blocks[b].body.iter().position(|&i| i == end).expect("the end");
        let rest = self.blocks[b].body.split_off(from);
        self.blocks[after] = Block { phis: Vec::new(), body: rest, term: self.blocks[b].term.replace(Term::Br(after)) };
        self.comes_from(after, b);
        let mut left_from = Vec::new();
        let mut exits = plan.exits.iter();
        let mut end_of_search = b;
        for (&b, parts) in region.blocks.iter().zip(parts) {
            let count = parts.len();
            let (mut at, term) = (b, self.blocks[b].term);
            for (n, part) in parts.into_iter().enumerate() {
                self.blocks[at].body = part;
                if n + 1 == count {
                    break;
                }
                let e = exits.next().expect("as many as parts");
                let (low, zero) = (self.i32(e.low), self.i32(0));
                let found = self.bin(at, Bin::And, V::Inst(e.mask), low);
                let found = self.cmp(at, pred::NE, found, zero);
                let next = self.new_block();
                self.terminate(at, Term::CondBr(found, after, next));
                left_from.push((at, V::Inst(e.mask)));
                at = next;
            }
            if at != b {
                self.blocks[at].term = term;
                self.comes_from(at, b);
            }
            end_of_search = at;
        }
        // What is read there of the search: a lane that left early has the
        // mask it left with, and a 0 for what it did not work out.
        let mut instead: HashMap<u32, V> = HashMap::new();
        for (&(i, ..), &(_, before)) in region.insts.iter().zip(&plan.to) {
            if i != mask && (read[i as usize] == NEVER || before == 0) {
                continue;
            }
            let ty = self.insts[i as usize].ty;
            let zero = if self.types[ty.0 as usize] == TypeDef::Float { self.f32(0) } else { self.int_const(ty, 0) };
            let mut ways = vec![(V::Inst(i), end_of_search)];
            for (n, &(b, had)) in left_from.iter().enumerate() {
                ways.push((if i == mask { had } else if before <= n { V::Inst(i) } else { zero }, b));
            }
            let phi = self.phi(after, ty);
            self.set_phi(phi, ways);
            instead.insert(i, phi);
        }
        let new = |v: V| match v {
            V::Inst(i) => instead.get(&i).copied().unwrap_or(v),
            _ => v,
        };
        for i in (0..old as u32).filter(|i| !region.place.contains_key(i)) {
            map_operands(&mut self.insts[i as usize].op, new);
        }
        let inside: HashSet<usize> = region.blocks.iter().copied().collect();
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            // (Not in the search: its blocks, and the parts made of them, which
            // came after `after`.)
            if let (Some(Term::CondBr(c, ..)), true) = (&mut blk.term, b <= after && !inside.contains(&b)) {
                *c = new(*c);
            }
        }
        for md in &mut self.mds {
            if let super::super::MdDef::Value(_, v) = md {
                *v = new(*v);
            }
        }
    }

    /// The blocks `b` goes on to now were gone to by `was`.
    fn comes_from(&mut self, b: usize, was: usize) {
        for &s in successors(self.blocks[b].term).iter() {
            for &p in &self.blocks[s].phis {
                if let Op::Phi(ways) = &mut self.insts[p as usize].op {
                    ways.iter_mut().filter(|w| w.1 == was).for_each(|w| w.1 = b);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V, pred};
    use super::super::check;
    use super::super::group::{Group, differs};

    /// What is different in a program.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum With {
        Nothing,
        /// Each cascade's measure is made on two ways that meet.
        Branches,
        /// Cascade 1's place is read whatever was chosen.
        PlaceRead,
        /// So is what its two ways meet in.
        MeetingRead,
        /// The last bit is below the one before.
        BitsTurned,
        /// Something is stored during the search.
        Store,
        /// The numbers chosen by are one too low.
        ChosenBelow,
    }

    /// A search of four cascades, as the fog's programs have it.
    fn program(with: With) -> Module {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let mut function = |name: &str, ret, args: Vec<_>, attr| {
            let ty = m.func_ty(ret, args);
            m.ptr(ty);
            m.function(name, ty, Some(attr), false)
        };
        let id = function("dx.op.flattenedThreadIdInGroup.i32", i32t, vec![i32t], Attr::ReadNone);
        let read = function("dx.op.rawBufferLoad.f32", f32t, vec![i32t; 2], Attr::ReadOnly);
        let bits = function("dx.op.unaryBits.i32", i32t, vec![i32t; 2], Attr::ReadNone);
        let store = function("dx.op.rawBufferStore.i32", void, vec![i32t; 2], Attr::NoUnwind);
        let mut b = m.new_block();
        let [c96, c139, first_low] = [96, 139, 32].map(|k| m.i32(k));
        let id = m.call(b, id, vec![c96]);
        let point = m.call(b, read, vec![c139, id]);
        let edge = m.f32(1.0f32.to_bits());
        let sevens = m.i32(7);
        let odd = m.bin(b, Bin::And, id, sevens);
        let zero = m.i32(0);
        let odd = m.cmp(b, pred::EQ, odd, zero);
        let mut mask = m.i32(8);
        let (mut places, mut measures) = (Vec::new(), Vec::new());
        for n in 0..4 {
            let at = m.i32(1000 + 16 * n);
            let row = m.call(b, read, vec![c139, at]);
            let place = m.bin(b, Bin::Mul, row, point);
            let place = m.cast(b, Cast::Bitcast, place, i32t);
            places.push(place);
            let place = m.cast(b, Cast::Bitcast, place, f32t);
            let mut measure = m.bin(b, Bin::Add, place, point);
            if matches!(with, With::Branches | With::MeetingRead) {
                let (then, on) = (m.new_block(), m.new_block());
                m.terminate(b, Term::CondBr(odd, then, on));
                let more = m.bin(then, Bin::Mul, measure, place);
                m.terminate(then, Term::Br(on));
                let met = m.phi(on, f32t);
                m.set_phi(met, vec![(measure, b), (more, then)]);
                (measure, b) = (met, on);
            }
            measures.push(measure);
            if n == 1 && with == With::Store {
                m.call(b, store, vec![zero, id]);
            }
            if n < 3 {
                let bit = match (with, n) {
                    (With::BitsTurned, 1) => 4,
                    (With::BitsTurned, 2) => 2,
                    _ => 1 << n,
                };
                let bit = m.i32(bit);
                let inside = m.cmp(b, pred::OGT, edge, measure);
                let more = m.bin(b, Bin::Or, bit, mask);
                mask = m.select(b, inside, more, mask);
            }
        }
        let n = m.call(b, bits, vec![first_low, mask]);
        let (mut place, mut measure) = (places[0], measures[0]);
        for k in 1..4u32 {
            let by = m.i32(k - u32::from(with == With::ChosenBelow));
            let this = m.cmp(b, pred::EQ, by, n);
            place = m.select(b, this, places[k as usize], place);
            measure = m.select(b, this, measures[k as usize], measure);
        }
        let measure = m.cast(b, Cast::Bitcast, measure, i32t);
        for v in [n, place, measure] {
            m.call(b, store, vec![id, v]);
        }
        if with == With::PlaceRead {
            m.call(b, store, vec![id, places[1]]);
        }
        if with == With::MeetingRead {
            let v = m.cast(b, Cast::Bitcast, measures[1], i32t);
            m.call(b, store, vec![id, v]);
        }
        m.terminate(b, Term::Ret);
        m
    }

    fn ways_out(m: &Module) -> Vec<i64> {
        let reached = m.reached();
        let blocks = m.blocks.iter().zip(reached).filter(|(_, r)| *r);
        let masked = blocks.filter_map(|(b, _)| {
            let Some(Term::CondBr(V::Inst(c), ..)) = b.term else { return None };
            let Op::Cmp(pred::NE, V::Inst(x), _) = m.insts[c as usize].op else { return None };
            let Op::Bin(Bin::And, _, k) = m.insts[x as usize].op else { return None };
            m.int_value(k)
        });
        let mut low: Vec<i64> = masked.collect();
        low.sort();
        low
    }

    const SEEDS: u64 = 60;

    fn first_difference(old: &Module, new: &Module) -> Option<String> {
        check::SEEDS.into_iter().chain(1..SEEDS).find_map(|seed| {
            let run = |m: &Module| Group::run(m, seed, [32, 2, 1], false);
            differs(&run(old), &run(new))
        })
    }

    /// The same number, place and measure in every thread; and a way out after
    /// each cascade but the last, or as many as what is read allows.
    #[test]
    fn every_thread_finds_the_cascade_it_did() {
        // (Cascade 1 is worked out before the first way out where its place is
        // read, which then saves nothing; and a meeting stays where it is.)
        for (with, ways) in [
            (With::Nothing, vec![1, 3, 7]),
            (With::Branches, vec![1, 3, 7]),
            (With::PlaceRead, vec![3, 7]),
            (With::MeetingRead, vec![3, 7]),
        ] {
            let (old, mut new) = (program(with), program(with));
            assert_eq!(new.first_cascade(), 1, "{with:?}");
            assert_eq!(ways_out(&new), ways, "{with:?}");
            assert_eq!(check::ssa(&new), Ok(()), "{with:?}");
            assert_eq!(first_difference(&old, &new), None, "{with:?}");
            new.write();
            // Once is enough.
            assert_eq!(new.first_cascade(), 0, "{with:?}");
        }
    }

    /// Not where the bits do not come lowest first, where something is stored on the
    /// way; and where a lane that leaves could choose what it skipped, it
    /// does not leave.
    #[test]
    fn a_lane_leaves_only_with_all_it_needs() {
        assert_eq!(program(With::Store).first_cascade(), 0);
        for with in [With::BitsTurned, With::ChosenBelow] {
            let (old, mut new) = (program(with), program(with));
            new.first_cascade();
            assert_eq!(check::ssa(&new), Ok(()));
            assert_eq!(first_difference(&old, &new), None, "{with:?}");
        }
    }

    /// The interpreter tells a way out taken too soon.
    #[test]
    fn a_way_out_too_soon_is_seen() {
        let old = program(With::Branches);
        let mut new = old.clone();
        assert_eq!(new.first_cascade(), 1);
        // (Bit 3 is in every mask: all lanes leave there.)
        let wrong = [9, 11, 15].map(|k| new.i32(k));
        let mut spoiled = 0;
        for i in 0..new.insts.len() {
            let Op::Bin(Bin::And, a, k) = new.insts[i].op else { continue };
            let Some(n) = [1, 3, 7].iter().position(|&low| new.int_value(k) == Some(low)) else { continue };
            // (The thread's own `and` with 7 is not of a mask.)
            if !matches!(a, V::Inst(m) if matches!(new.insts[m as usize].op, Op::Select(..))) {
                continue;
            }
            let mut bad = new.clone();
            bad.insts[i].op = Op::Bin(Bin::And, a, wrong[n]);
            assert!(first_difference(&old, &bad).is_some(), "{n}");
            spoiled += 1;
        }
        assert_eq!(spoiled, 3);
    }
}
