//! [`FLAT`](super::FLAT) and [`JOIN`](super::JOIN): fewer branches.
//!
//! The host pays for a branch whether its lanes agree or not: the condition
//! made a mask, the mask kept and restored, a jump each way, and a copy for
//! every value that joins behind it. The console's code branches round a few
//! instructions because it does not (it skips them for nothing).
//!
//! - `flatten`: a branch round a few instructions that may as well run is
//!   gone: they run, and what joined is chosen. Only arithmetic, and reads
//!   that every way there has shown to be safe: a buffer read at a constant
//!   offset no further than one made before through the same handle. (The
//!   others may only be safe under the condition: a handle that is not
//!   there, an index past the end.)
//! - `split_joins`: where two ways join only to part again on the same
//!   condition, each goes on its own way. What stands between is run on
//!   both.
//!
//! Exact: the same effects with the same operands in the same order. What a
//! pixel asks of its neighbours (a derivative, a texture's level by one) keeps
//! its place, or it would have other neighbours there; and what such a thing
//! reads is still made for all of them at once.
//!
//! From the WinMac port's request #611 (6907a377, itar3, GPL-3.0-or-later), taken
//! on 26 December 2026, with that last rule added; its `FLAT` is 256 there, 1024 here, where 256 is
//! [`SKIPS`](super::SKIPS). A freeze of the GPU was seen there with both on an
//! M4 Max, whose tester had it on the port's main line as well (`iogpu=3`): not
//! known to be from these. Neither is on by default.

use std::collections::{HashMap, HashSet};

use super::super::{Bin, Cast, Inst, Module, Op, Term, TypeDef, V, for_each_operand, successors};
use super::{Effect, Tree, map_operands};

/// What the instructions a branch goes round may cost together (a jump there and back is six).
const MOST: u32 = 10;
/// What stands between two branches on one condition and is written twice, at most.
const TWICE: usize = 16;

/// Which blocks dominate which: the tree's numbers going in and out.
struct Order {
    into: Vec<usize>,
    out: Vec<usize>,
}

impl Order {
    fn new(tree: &Tree, blocks: usize) -> Self {
        let (mut into, mut out) = (vec![usize::MAX; blocks], vec![0; blocks]);
        let (mut n, mut stack) = (0, vec![(0usize, 0usize)]);
        into[0] = 0;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            if let Some(&c) = tree.children[b].get(k) {
                n += 1;
                into[c] = n;
                stack.push((c, 0));
            } else {
                out[b] = n;
                stack.pop();
            }
        }
        Order { into, out }
    }

    /// Whether every way to `b` goes through `a` (itself included).
    fn over(&self, a: usize, b: usize) -> bool {
        self.into[a] != usize::MAX && self.into[b] != usize::MAX && self.into[a] <= self.into[b] && self.into[b] <= self.out[a]
    }
}

impl Module {
    /// A raw buffer read at a constant offset: its handle and where it ends.
    fn plain_read(&self, i: u32) -> Option<(V, i64)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad.") || args.len() < 5 {
            return None;
        }
        // (A structured view's second coordinate would be a byte offset of its own.)
        let (at, mask) = (self.int_value(args[2])?, self.int_value(args[4])? as u32 & 15);
        (self.int_value(args[3]).is_none() && at >= 0).then_some((args[1], at + 4 * i64::from(32 - mask.leading_zeros())))
    }

    /// What `i` costs where it runs for nothing; `None`: it may not.
    fn spare(&self, i: u32, read: &HashMap<V, i64>) -> Option<u32> {
        let inst = &self.insts[i as usize];
        match &inst.op {
            // A division by nothing must not be made.
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..) if self.int_bits(inst.ty).is_some() => None,
            Op::Bin(..) | Op::Select(..) => Some(1),
            Op::Cast(Cast::Bitcast, _) | Op::Extract(..) => Some(0),
            Op::Cast(..) | Op::Cmp(..) => Some(1),
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.strip_prefix("dx.op.")?;
                // (A derivative is taken with the lanes beside it that are here.)
                if self.derivative(i) {
                    return None;
                }
                if ["unary.", "binary.", "tertiary.", "legacyF"].iter().any(|n| name.starts_with(n)) {
                    return Some(1);
                }
                let (handle, end) = self.plain_read(i)?;
                (*read.get(&handle)? >= end).then_some(2)
            }
            _ => None,
        }
    }

    /// [`super::FLAT`]. Returns whether a branch went.
    pub(super) fn flatten(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let mut parent = vec![usize::MAX; self.blocks.len()];
        for &b in &tree.order {
            for &c in &tree.children[b] {
                parent[c] = b;
            }
        }
        // How far each block has read through each handle.
        let reads: Vec<Vec<(V, i64)>> =
            self.blocks.iter().map(|b| b.body.iter().filter_map(|&i| self.plain_read(i)).collect()).collect();
        let mut preds: Vec<usize> = tree.preds.iter().map(Vec::len).collect();
        let mut changed = false;
        // Inner branches first: what is left of them may then go with the outer.
        for &b in tree.order.iter().rev() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            let way = |s: usize, m: &Module| match m.blocks[s].term {
                Some(Term::Br(j)) if s != b && j != s && preds[s] == 1 && m.blocks[s].phis.is_empty() => Some(j),
                _ => None,
            };
            let (join, sides) = match (way(t, self), way(f, self)) {
                (Some(j), Some(k)) if j == k && t != f => (j, vec![t, f]),
                (Some(j), _) if j == f => (j, vec![t]),
                (_, Some(j)) if j == t => (j, vec![f]),
                _ => continue,
            };
            if join == b {
                continue;
            }
            let body: Vec<u32> = sides.iter().flat_map(|&s| self.blocks[s].body.iter().copied()).collect();
            let mut read: HashMap<V, i64> = HashMap::new();
            if body.iter().any(|&i| self.plain_read(i).is_some()) {
                let mut x = b;
                while x != usize::MAX {
                    for &(h, end) in &reads[x] {
                        let e = read.entry(h).or_insert(end);
                        *e = end.max(*e);
                    }
                    x = parent[x];
                }
            }
            let Some(cost) = body.iter().try_fold(0, |n, &i| Some(n + self.spare(i, &read)?)) else {
                continue;
            };
            if cost > MOST {
                continue;
            }
            self.blocks[b].body.extend(&body);
            for &s in &sides {
                self.blocks[s].body.clear();
                self.blocks[s].term = None;
                preds[s] = 0;
            }
            let from = |s: usize| if sides.contains(&s) { s } else { b };
            let (from_t, from_f) = (from(t), from(f));
            for n in 0..self.blocks[join].phis.len() {
                let p = self.blocks[join].phis[n] as usize;
                let Op::Phi(incoming) = &self.insts[p].op else {
                    continue;
                };
                let of = |s: usize| incoming.iter().find(|x| x.1 == s).map(|x| x.0);
                let (Some(x), Some(y)) = (of(from_t), of(from_f)) else {
                    unreachable!("a join has a value for each way in");
                };
                let v = if x == y || self.is_undef(y) {
                    x
                } else if self.is_undef(x) {
                    y
                } else {
                    self.select(b, c, x, y)
                };
                if let Op::Phi(incoming) = &mut self.insts[p].op {
                    incoming.retain(|x| x.1 != from_t && x.1 != from_f);
                    incoming.push((v, b));
                }
            }
            self.blocks[b].term = Some(Term::Br(join));
            preds[join] -= 1;
            changed = true;
        }
        changed
    }

    fn is_undef(&self, v: V) -> bool {
        matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, super::super::Const::Undef))
    }

    /// Whether what `i` gives or does may depend on which lanes run it together.
    fn sees_lanes(&self, effects: &[Effect], i: u32) -> bool {
        let Op::Call(f, _) = &self.insts[i as usize].op else {
            return false;
        };
        let name = &self.funcs[*f as usize].name;
        effects[*f as usize] == Effect::Lanes
            || ["barrier", "sample", "calculateLOD", "discard"].iter().any(|n| name.starts_with(&format!("dx.op.{n}")))
            || self.derivative(i)
    }

    /// Whether `i` is one of the derivatives.
    fn derivative(&self, i: u32) -> bool {
        matches!(&self.insts[i as usize].op, Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.unary.")
            && args.first().and_then(|&a| self.int_value(a)).is_some_and(|op| (83..=86).contains(&op)))
    }

    /// What something reads that sees the lanes beside ([`Module::sees_lanes`]):
    /// itself, as other bits or as a part, and what logic on conditions there is
    /// made of. A neighbour that never came to the reader's block still gives the value its
    /// registers hold (`need.rs`, `crowd`), so that has to be made for all at once.
    fn asked_of_neighbours(&self, effects: &[Effect]) -> HashSet<u32> {
        let mut asked = HashSet::new();
        let mut work = Vec::new();
        for &i in self.blocks.iter().flat_map(|b| &b.body) {
            if self.sees_lanes(effects, i) {
                for_each_operand(&self.insts[i as usize].op, |v| work.push(v));
            }
        }
        while let Some(v) = work.pop() {
            let V::Inst(i) = v else { continue };
            if !asked.insert(i) {
                continue;
            }
            let inst = &self.insts[i as usize];
            let logic = self.int_bits(inst.ty) == Some(1) && matches!(inst.op, Op::Bin(..) | Op::Select(..));
            if logic || matches!(inst.op, Op::Cast(..) | Op::Extract(..)) {
                for_each_operand(&inst.op, |v| work.push(v));
            }
        }
        asked
    }

    /// [`super::JOIN`]. Returns whether a join went.
    pub(super) fn split_joins(&mut self) -> bool {
        let mut changed = false;
        // One at a time: each changes who dominates whom.
        for _ in 0..200 {
            if !self.split_a_join() {
                break;
            }
            changed = true;
        }
        changed
    }

    fn split_a_join(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let order = Order::new(&tree, self.blocks.len());
        let effects = self.effects();
        // Where each condition is known: the block one side of a branch on it leads to alone.
        let mut known: HashMap<V, Vec<(usize, bool)>> = HashMap::new();
        for &b in &tree.order {
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term
                && t != f
            {
                for (s, holds) in [(t, true), (f, false)] {
                    if tree.preds[s].len() == 1 {
                        known.entry(c).or_default().push((s, holds));
                    }
                }
            }
        }
        let asked = self.asked_of_neighbours(&effects);
        'next: for &j in &tree.order {
            let Some(Term::CondBr(c, t, f)) = self.blocks[j].term else {
                continue;
            };
            // Made on each way by itself, it would not be in the registers of a neighbour that went the other.
            if self.blocks[j].phis.iter().chain(&self.blocks[j].body).any(|i| asked.contains(i)) {
                continue;
            }
            if t == f || t == j || f == j || tree.preds[j].len() < 2 || self.blocks[j].body.len() > TWICE {
                continue;
            }
            // Made here, it cannot have been known on the way.
            if let V::Inst(i) = c
                && (self.blocks[j].body.contains(&i) || self.blocks[j].phis.contains(&i))
            {
                continue;
            }
            let fine = |&i: &u32| match self.class(&effects, i) {
                // (Beside its neighbours on the one way alone, a pixel would be given another level.)
                Effect::Pure | Effect::Reads => !self.sees_lanes(&effects, i) && !matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Ptr(..)),
                _ => false,
            };
            if !self.blocks[j].body.iter().all(fine) {
                continue;
            }
            // What each way in knows.
            let mut ways: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
            for &p in &tree.preds[j] {
                if order.over(j, p) {
                    continue 'next;
                }
                let holds = match self.blocks[p].term {
                    Some(Term::CondBr(d, x, y)) if d == c && x != y => Some(x == j),
                    _ => known.get(&c).and_then(|k| k.iter().find(|k| order.over(k.0, p)).map(|k| k.1)),
                };
                let Some(holds) = holds else {
                    continue 'next;
                };
                ways[usize::from(!holds)].push(p);
            }
            if ways.iter().any(Vec::is_empty) {
                continue;
            }
            // Where the two sides meet again: the only block beside them that reads what is made here must be one
            // both lead to.
            let side = |b: usize| -> Option<usize> {
                [t, f].iter().position(|&s| tree.preds[s].len() == 1 && order.over(s, b))
            };
            let mut meet = None;
            for &b in &tree.children[j] {
                if (b == t || b == f) && tree.preds[b].len() == 1 {
                    continue;
                }
                if meet.replace(b).is_some() {
                    continue 'next;
                }
            }
            // From the two sides of one branch, the lanes of a side are together again before they go on. Otherwise
            // only the join brought them together, and nothing behind it may look at the other lanes.
            let one = tree.order.iter().any(|&d| {
                let Some(Term::CondBr(e, x, y)) = self.blocks[d].term else {
                    return false;
                };
                e == c && x != y && [x, y].iter().zip(&ways).all(|(&s, ways)| {
                    ways.iter().all(|&p| if p == d { s == j } else { tree.preds[s].len() == 1 && order.over(s, p) })
                })
            });
            if !one {
                let alone = |b: usize| self.blocks[b].body.iter().all(|&i| !self.sees_lanes(&effects, i));
                if !tree.order.iter().all(|&b| side(b).is_none() || alone(b)) {
                    continue;
                }
            }
            // Per way into the meeting block: the side it comes from.
            let mut comes: Vec<(usize, usize)> = Vec::new();
            if let Some(k) = meet {
                for &p in &tree.preds[k] {
                    if order.over(k, p) {
                        // A loop starts there: what is made here would have to go round.
                        continue 'next;
                    }
                    let n = if p == j { usize::from(k != t) } else if let Some(n) = side(p) { n } else { continue 'next };
                    comes.push((p, n));
                }
            }
            self.split(j, [t, f], &ways, meet, &comes, &tree, &order);
            return true;
        }
        false
    }

    #[expect(clippy::too_many_arguments, reason = "one step of split_a_join")]
    fn split(&mut self, j: usize, to: [usize; 2], ways: &[Vec<usize>; 2], meet: Option<usize>, comes: &[(usize, usize)], tree: &Tree, order: &Order) {
        let made: Vec<u32> = self.blocks[j].phis.iter().chain(&self.blocks[j].body).copied().collect();
        let mut twin = [0usize; 2];
        let mut maps: [HashMap<V, V>; 2] = [HashMap::new(), HashMap::new()];
        for n in 0..2 {
            let b = self.new_block();
            twin[n] = b;
            for &i in &self.blocks[j].phis.clone() {
                let Inst { ty, op: Op::Phi(incoming) } = self.insts[i as usize].clone() else {
                    unreachable!("a join")
                };
                let v = self.phi(b, ty);
                self.set_phi(v, incoming.into_iter().filter(|x| ways[n].contains(&x.1)).collect());
                maps[n].insert(V::Inst(i), v);
            }
            for &i in &self.blocks[j].body.clone() {
                let mut inst = self.insts[i as usize].clone();
                map_operands(&mut inst.op, |v| maps[n].get(&v).copied().unwrap_or(v));
                let new = self.insts.len() as u32;
                self.insts.push(inst);
                self.blocks[b].body.push(new);
                maps[n].insert(V::Inst(i), V::Inst(new));
            }
            self.blocks[b].term = Some(Term::Br(to[n]));
            for &p in &ways[n] {
                match &mut self.blocks[p].term {
                    Some(Term::Br(s)) if *s == j => *s = b,
                    Some(Term::CondBr(_, x, y)) => {
                        for s in [x, y] {
                            if *s == j {
                                *s = b;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        // Joins both sides lead to: the way from here is now from one of the two.
        for n in 0..2 {
            for &p in &self.blocks[to[n]].phis.clone() {
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    for x in incoming.iter_mut().filter(|x| x.1 == j) {
                        x.1 = twin[n];
                        x.0 = maps[n].get(&x.0).copied().unwrap_or(x.0);
                    }
                }
            }
        }
        // Everything else that reads them: the side's own, or where both sides meet, a join of the two.
        let mine: std::collections::HashSet<V> = made.iter().map(|&i| V::Inst(i)).collect();
        let side = |b: usize| [0, 1].into_iter().find(|&n| tree.preds[to[n]].len() == 1 && order.over(to[n], b));
        let mut joined: HashMap<V, V> = HashMap::new();
        for b in tree.order.iter().copied().filter(|&b| b != j) {
            let here: Vec<u32> = self.blocks[b].phis.iter().chain(&self.blocks[b].body).copied().collect();
            for i in here {
                let mut found = Vec::new();
                if let Op::Phi(incoming) = &self.insts[i as usize].op {
                    for (n, x) in incoming.iter().enumerate().filter(|(_, x)| mine.contains(&x.0)) {
                        found.push((Some(n), x.0, x.1));
                    }
                } else {
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        if mine.contains(&v) {
                            found.push((None, v, b));
                        }
                    });
                }
                for (n, v, at) in found {
                    // (A join whose way in is one of the two twins was seen to above.)
                    let new = self.after_split(v, side(at), &maps, meet, comes, j, &twin, &mut joined);
                    match (&mut self.insts[i as usize].op, n) {
                        (Op::Phi(incoming), Some(n)) => incoming[n].0 = new,
                        (op, _) => map_operands(op, |x| if x == v { new } else { x }),
                    }
                }
            }
            if let Some(Term::CondBr(c, x, y)) = self.blocks[b].term
                && mine.contains(&c)
            {
                let new = self.after_split(c, side(b), &maps, meet, comes, j, &twin, &mut joined);
                self.blocks[b].term = Some(Term::CondBr(new, x, y));
            }
        }
        self.blocks[j].phis.clear();
        self.blocks[j].body.clear();
        self.blocks[j].term = None;
        debug_assert!(successors(self.blocks[j].term).is_empty());
    }

    #[expect(clippy::too_many_arguments, reason = "one step of split")]
    fn after_split(&mut self, v: V, side: Option<usize>, maps: &[HashMap<V, V>; 2], meet: Option<usize>, comes: &[(usize, usize)], j: usize, twin: &[usize; 2], joined: &mut HashMap<V, V>) -> V {
        if let Some(n) = side {
            return maps[n][&v];
        }
        if let Some(&p) = joined.get(&v) {
            return p;
        }
        let k = meet.expect("read beside both sides, so behind where they meet");
        let ty = self.type_of(v);
        let p = self.phi(k, ty);
        self.set_phi(p, comes.iter().map(|&(from, n)| (maps[n][&v], if from == j { twin[n] } else { from })).collect());
        joined.insert(v, p);
        p
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Cast};
    use super::super::{ALL, FLAT, JOIN, check};
    use super::*;

    struct Kit {
        m: Module,
        load: V,
        store: V,
        wave: V,
        handle: V,
        undef: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let (i32t, i8t, void) = (m.int(32), m.int(8), m.void());
        let of = |m: &mut Module, ret, args: Vec<_>| {
            let t = m.func_ty(ret, args);
            m.ptr(t);
            t
        };
        let t = of(&mut m, i32t, vec![i32t, i32t, i32t, i32t, i8t]);
        let load = m.function("dx.op.rawBufferLoad.i32", t, Some(Attr::ReadOnly), false);
        let t = of(&mut m, void, vec![i32t, i32t]);
        let store = m.function("dx.op.bufferStore.i32", t, Some(Attr::NoUnwind), false);
        let t = of(&mut m, i32t, vec![i32t, i32t]);
        let wave = m.function("dx.op.waveReadLaneFirst.i32", t, Some(Attr::ReadOnly), false);
        let t = of(&mut m, void, vec![]);
        m.function("main", t, None, true);
        let (handle, undef) = (m.i32(77), m.undef(i32t));
        Kit { m, load, store, wave, handle, undef }
    }

    impl Kit {
        fn read(&mut self, b: usize, at: V) -> V {
            let (op, mask) = (self.m.i32(139), self.m.i8(1));
            self.m.call(b, self.load, vec![op, self.handle, at, self.undef, mask])
        }
        fn write(&mut self, b: usize, v: V) {
            let op = self.m.i32(69);
            self.m.call(b, self.store, vec![op, v]);
        }
        fn first(&mut self, b: usize, v: V) -> V {
            let op = self.m.i32(118);
            self.m.call(b, self.wave, vec![op, v])
        }
        fn branches(&self) -> usize {
            self.m.written_shape().2
        }
        /// Runs `passes`: the program is as sound as before, and does the same.
        fn pass(&mut self, passes: u32) {
            check::ssa(&self.m).expect("sound before");
            let before = check::before(&mut self.m, passes, None);
            self.m.optimise(passes);
            check::after(&self.m, before, &[], true);
            self.m.write();
        }
        /// `if (x < n) { inside }`, joined with 0; what is behind it stores what joined.
        fn guarded(&mut self, reads: i64, b: usize, inside: impl Fn(&mut Kit, usize, V) -> V) {
            let (at, k) = (self.m.i32(reads as u32), self.m.i32(9));
            let x = self.read(b, at);
            let c = self.m.cmp(b, super::super::pred::IULT, x, k);
            let (t, j, zero, ty) = (self.m.new_block(), self.m.new_block(), self.m.i32(0), self.m.int(32));
            self.m.terminate(b, Term::CondBr(c, t, j));
            let v = inside(self, t, x);
            self.m.terminate(t, Term::Br(j));
            let p = self.m.phi(j, ty);
            self.m.set_phi(p, vec![(v, t), (zero, b)]);
            self.write(j, p);
            self.m.terminate(j, Term::Ret);
        }
    }

    #[test]
    fn a_few_instructions_run_and_what_joined_is_chosen() {
        let mut k = kit();
        let b = k.m.new_block();
        k.guarded(16, b, |k, t, x| k.m.bin(t, Bin::Mul, x, x));
        assert_eq!(k.branches(), 1);
        k.pass(FLAT);
        assert_eq!(k.branches(), 0);
    }

    #[test]
    fn a_read_runs_for_nothing_only_where_one_as_far_was_made() {
        for (at, gone) in [(0, true), (16, true), (20, false)] {
            let mut k = kit();
            let b = k.m.new_block();
            k.guarded(16, b, |k, t, _| {
                let at = k.m.i32(at);
                k.read(t, at)
            });
            k.pass(FLAT);
            assert_eq!(k.branches() == 0, gone, "a read at {at} behind one at 16");
        }
        // At an index of its own: only the condition may say it is there.
        let mut k = kit();
        let b = k.m.new_block();
        k.guarded(16, b, |k, t, x| k.read(t, x));
        k.pass(FLAT);
        assert_eq!(k.branches(), 1);
    }

    #[test]
    fn effects_divisions_and_other_lanes_keep_their_branch() {
        for n in 0..3 {
            let mut k = kit();
            let b = k.m.new_block();
            k.guarded(16, b, |k, t, x| match n {
                0 => {
                    k.write(t, x);
                    x
                }
                1 => k.m.bin(t, Bin::UDiv, x, x),
                _ => k.first(t, x),
            });
            k.pass(FLAT);
            assert_eq!(k.branches(), 1, "case {n}");
        }
    }

    /// `name` (its opcode `code`) of `v`: a value the pixels beside have a say in.
    fn beside(k: &mut Kit, b: usize, name: &str, code: u32, v: V) -> V {
        let i32t = k.m.int(32);
        let ty = k.m.func_ty(i32t, vec![i32t, i32t]);
        k.m.ptr(ty);
        let attr = if name.contains("unary") { Attr::ReadNone } else { Attr::ReadOnly };
        let f = k.m.function(name, ty, Some(attr), false);
        let code = k.m.i32(code);
        k.m.call(b, f, vec![code, v])
    }

    #[test]
    fn what_neighbours_have_a_say_in_keeps_its_place() {
        for (name, code) in [("dx.op.sample.f32", 60), ("dx.op.sampleBias.f32", 61), ("dx.op.calculateLOD.f32", 81), ("dx.op.unary.f32", 83), ("dx.op.unary.f32", 86)] {
            let mut k = twice(false, |k, b, p| beside(k, b, name, code, p));
            k.pass(JOIN);
            assert_eq!(k.branches(), 2, "{name} {code} between two branches");
            let mut k = kit();
            let b = k.m.new_block();
            k.guarded(16, b, |k, t, x| beside(k, t, name, code, x));
            k.pass(FLAT);
            assert_eq!(k.branches(), 1, "{name} {code} behind a branch");
        }
        // On one side alone, but of what was made for both: a neighbour on the other has it in its registers.
        for (name, code) in [("dx.op.sample.f32", 60), ("dx.op.unary.f32", 83)] {
            for (what, cast, left) in [("above", false, 1), ("the join", false, 2), ("its body", false, 2), ("its body", true, 2), ("the side", false, 1)] {
                let mut k = twice(false, |k, b, p| k.m.bin(b, Bin::Add, p, p));
                let blocks = &k.m.blocks;
                let of = V::Inst(match what {
                    "above" => blocks[0].body[0],
                    "the join" => blocks[3].phis[0],
                    "its body" => blocks[3].body[0],
                    _ => blocks[5].body[0],
                });
                let float = k.m.float();
                let of = if cast { k.m.cast(5, Cast::Bitcast, of, float) } else { of };
                let v = beside(&mut k, 5, name, code, of);
                k.write(5, v);
                k.pass(JOIN);
                assert_eq!(k.branches(), left, "{name} {code} of {what}, cast {cast}");
            }
        }
        // The same of a part of what was read there for both.
        for (asks, left) in [(true, 2), (false, 1)] {
            let mut k = twice(false, |k, b, p| {
                let i32t = k.m.int(32);
                let four = k.m.named_struct("four", vec![i32t; 4]);
                let ty = k.m.func_ty(four, vec![i32t, i32t]);
                k.m.ptr(ty);
                let f = k.m.function("dx.op.bufferLoad.i32", ty, Some(Attr::ReadOnly), false);
                let code = k.m.i32(68);
                let row = k.m.call(b, f, vec![code, p]);
                k.m.extract(b, row, 1)
            });
            let row = V::Inst(k.m.blocks[3].body[0]);
            let part = k.m.extract(5, row, 0);
            let v = if asks { beside(&mut k, 5, "dx.op.sample.f32", 60, part) } else { part };
            k.write(5, v);
            k.pass(JOIN);
            assert_eq!(k.branches(), left, "a part, asked of neighbours: {asks}");
        }
        // (Any other of the kind may.)
        let mut k = twice(false, |k, b, p| beside(k, b, "dx.op.unary.f32", 6, p));
        k.pass(JOIN);
        assert_eq!(k.branches(), 1);
        let mut k = kit();
        let b = k.m.new_block();
        k.guarded(16, b, |k, t, x| beside(k, t, "dx.op.unary.f32", 6, x));
        k.pass(FLAT);
        assert_eq!(k.branches(), 0);
    }

    /// `if (c) a else b; join; between; if (c) d else e; join`, and what was made between is read in both and behind.
    fn twice(other: bool, between: impl Fn(&mut Kit, usize, V) -> V) -> Kit {
        let mut k = kit();
        let ty = k.m.int(32);
        let bs: Vec<usize> = (0..7).map(|_| k.m.new_block()).collect();
        let (at, nine) = (k.m.i32(0), k.m.i32(9));
        let x = k.read(bs[0], at);
        let c = k.m.cmp(bs[0], super::super::pred::IULT, x, nine);
        let d = k.m.cmp(bs[0], super::super::pred::SLT, x, nine);
        k.m.terminate(bs[0], Term::CondBr(c, bs[1], bs[2]));
        let (mut a, seven) = (Vec::new(), k.m.i32(7));
        for (b, op) in [(bs[1], Bin::Mul), (bs[2], Bin::Xor)] {
            let v = k.m.bin(b, op, x, seven);
            k.write(b, v);
            k.m.terminate(b, Term::Br(bs[3]));
            a.push((v, b));
        }
        let p = k.m.phi(bs[3], ty);
        k.m.set_phi(p, a);
        let y = between(&mut k, bs[3], p);
        k.m.terminate(bs[3], Term::CondBr(if other { d } else { c }, bs[4], bs[5]));
        let mut a = Vec::new();
        for (b, op) in [(bs[4], Bin::Add), (bs[5], Bin::Sub)] {
            let v = k.m.bin(b, op, y, p);
            let v = k.first(b, v);
            k.write(b, v);
            k.m.terminate(b, Term::Br(bs[6]));
            a.push((v, b));
        }
        let q = k.m.phi(bs[6], ty);
        k.m.set_phi(q, a);
        let v = k.m.bin(bs[6], Bin::Xor, q, y);
        k.write(bs[6], v);
        k.m.terminate(bs[6], Term::Ret);
        k
    }

    #[test]
    fn ways_that_part_again_on_the_same_condition_do_not_join() {
        let sum = |k: &mut Kit, b, p| k.m.bin(b, Bin::Add, p, p);
        let mut k = twice(false, sum);
        assert_eq!(k.branches(), 2);
        k.pass(JOIN);
        assert_eq!(k.branches(), 1);
        k.pass(ALL);
        // On another condition they do.
        let mut k = twice(true, sum);
        k.pass(JOIN);
        assert_eq!(k.branches(), 2);
    }

    #[test]
    fn what_all_lanes_do_together_is_not_done_on_each_way() {
        let mut k = twice(false, |k, b, p| k.first(b, p));
        k.pass(JOIN);
        assert_eq!(k.branches(), 2);
        let mut k = twice(false, |k, b, p| {
            k.write(b, p);
            p
        });
        k.pass(JOIN);
        assert_eq!(k.branches(), 2);
    }
}
