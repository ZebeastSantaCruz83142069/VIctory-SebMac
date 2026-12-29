//! `Options::joint_arms` (mac, `VICTORY_JOINT_GUARDS`): texture reads that
//! several selects take, each on a condition of its own, go behind a branch on
//! whether any of those conditions holds.
//!
//! A filter reads four neighbours at once and adds each under its own test
//! (its weight is not 0, its texel is of the same surface):
//!
//! ```text
//! g = <gather>                       br (c0 | c1 | c2 | c3), arm, join
//! s0 = select(c0, g.0 .., 0)    =>   arm:  g = <gather> ..; br join
//! s1 = select(c1, g.1 .., 0) ..      join: g' = phi [g, arm], [0, b]
//!                                          s0 = select(c0, g'.0 .., 0) ..
//! ```
//!
//! `guarded_work` moves what one condition guards; here no single one does.
//! The selects stay as they are: where none of the conditions holds none of
//! them takes what was read, so what stands in for it does not matter. Exact,
//! by the same rules of what may move as there: nothing with an effect or that
//! looks at other lanes, and no read past a store, atomic or barrier.
//!
//! That a history nothing of which counts need not be read is an idea of
//! vodka-macos's own form of the program 34fb51b8a0312e82; this is a rule over
//! any translated program, and none of that shader is taken.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::{Bin, Module, Op, Term, TypeDef, V, for_each_operand};
use super::Effect;
use super::guarded_work::TEXTURE;

/// The least a moved arm must cost ([`Module::arm_cost`]'s units): two reads,
/// and what takes them apart.
pub(super) const LEAST: u32 = 24;
/// The conditions of one branch, the instructions behind it, and the branches of one program.
const MAX_CONDS: usize = 8;
const MAX_MEMBERS: usize = 512;
const MAX_GATES: usize = 64;
/// Past so many blocks none is added.
const MAX_BLOCKS: usize = 8192;

/// Reads whose results the same selects' conditions guard, by their places in
/// the block's body.
#[derive(Clone)]
struct Joint {
    /// Each condition, and what it is where the select takes what was read.
    conds: Vec<(V, bool)>,
    /// What goes behind the branch.
    members: BTreeSet<usize>,
    /// The selects, and which side of each is read behind the branch.
    ends: BTreeMap<usize, (V, bool)>,
    /// What must come before the branch, though it stands behind its place.
    hoist: BTreeSet<usize>,
}

/// One block: where each instruction stands and which others of the block read it.
struct Local<'a> {
    body: &'a [u32],
    at: HashMap<u32, usize>,
    users: Vec<Vec<usize>>,
    /// Whether a join, a branch or another block reads it.
    outside: &'a [bool],
}

impl Module {
    /// Runs the pass; returns how many branches it added.
    pub(crate) fn joint_arms(&mut self) -> usize {
        self.joint_arms_of(LEAST)
    }

    /// [`Module::joint_arms`] for arms that cost `least` or more (tests: 1,
    /// and then round any read).
    pub(super) fn joint_arms_of(&mut self, least: u32) -> usize {
        self.joint_arms_told(least, &mut Vec::new())
    }

    /// Each branch's conditions, and which way each has the read taken, to `told`.
    pub(super) fn joint_arms_told(&mut self, least: u32, told: &mut Vec<(V, bool)>) -> usize {
        let effects = self.effects();
        let mut gates = 0;
        let mut b = 0;
        let mut outside = self.read_outside();
        // (New blocks go to the end, and are looked at there.)
        while b < self.blocks.len() && self.blocks.len() < MAX_BLOCKS && gates < MAX_GATES {
            let Some(joint) = self.best_joint(b, &outside, &effects, least) else {
                b += 1;
                continue;
            };
            told.extend(&joint.conds);
            self.split_joint(b, &joint);
            outside = self.read_outside();
            gates += 1;
        }
        gates
    }

    /// Per instruction: whether something beside its own block's body reads it.
    fn read_outside(&self) -> Vec<bool> {
        let mut home = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            blk.body.iter().for_each(|&i| home[i as usize] = b);
        }
        let mut outside = vec![false; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(u) = v {
                        outside[u as usize] = true;
                    }
                });
            }
            for &i in &blk.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(u) = v {
                        outside[u as usize] |= home[u as usize] != b;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), ..)) = blk.term {
                outside[u as usize] = true;
            }
        }
        outside
    }

    /// The dearest arm of block `b` that several conditions guard.
    fn best_joint(&self, b: usize, outside: &[bool], effects: &[Effect], least: u32) -> Option<Joint> {
        let body = &self.blocks[b].body;
        self.blocks[b].term?;
        let reads: Vec<usize> = (0..body.len())
            .filter(|&p| self.class(effects, body[p]) == Effect::Reads)
            .filter(|&p| self.arm_cost(body[p]).is_some_and(|c| c == TEXTURE || least < LEAST))
            .collect();
        if reads.is_empty() {
            return None;
        }
        let at: HashMap<u32, usize> = body.iter().enumerate().map(|(p, &i)| (i, p)).collect();
        let mut users = vec![Vec::new(); body.len()];
        for (p, &i) in body.iter().enumerate() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(u) = v
                    && let Some(&q) = at.get(&u)
                    && users[q].last() != Some(&p)
                {
                    users[q].push(p);
                }
            });
        }
        let local = Local { body, at, users, outside };
        let mut found: Vec<Joint> = Vec::new();
        for r in reads {
            let Some(one) = self.joint_of(r, &local) else { continue };
            let same = |j: &Joint| j.conds.len() == one.conds.len() && one.conds.iter().all(|c| j.conds.contains(c));
            if let Some(j) = found.iter_mut().find(|j| same(j)) {
                let mut both = j.clone();
                both.members.extend(&one.members);
                both.ends.extend(&one.ends);
                if both.ends.keys().all(|e| !both.members.contains(e)) && self.one_side_each(&both, &local) {
                    *j = both;
                    continue;
                }
            }
            found.push(one);
        }
        let mut best: Option<(u32, Joint)> = None;
        for joint in found {
            if let Some((cost, joint)) = self.placed(joint, &local, effects)
                && cost >= least
                && best.as_ref().is_none_or(|b| cost > b.0)
            {
                best = Some((cost, joint));
            }
        }
        best.map(|b| b.1)
    }

    /// Whether what `joint` moves is read by its selects on the one side alone.
    fn one_side_each(&self, joint: &Joint, local: &Local<'_>) -> bool {
        let moved = |v: V| matches!(v, V::Inst(i) if local.at.get(&i).is_some_and(|p| joint.members.contains(p)));
        joint.ends.iter().all(|(&e, &(_, when))| match self.insts[local.body[e] as usize].op {
            Op::Select(c, t, f) => !moved(c) && if when { !moved(f) } else { !moved(t) },
            _ => false,
        })
    }

    /// What the read at `r` leads to, up to selects that take it on one side:
    /// all of it, in this block, with no effect; and the selects have more
    /// than one condition.
    fn joint_of(&self, r: usize, local: &Local<'_>) -> Option<Joint> {
        let mut joint = Joint { conds: Vec::new(), members: BTreeSet::from([r]), ends: BTreeMap::new(), hoist: BTreeSet::new() };
        let mut todo = vec![r];
        while let Some(p) = todo.pop() {
            let v = V::Inst(local.body[p]);
            if local.outside[local.body[p] as usize] {
                return None;
            }
            for &u in &local.users[p] {
                if joint.members.contains(&u) {
                    continue;
                }
                let inst = &self.insts[local.body[u] as usize];
                if let Op::Select(c, t, f) = inst.op
                    && c != v
                    && (t == v) != (f == v)
                    && !joint.ends.contains_key(&u)
                    && matches!(self.types[inst.ty.0 as usize], TypeDef::Int(_) | TypeDef::Float)
                {
                    joint.ends.insert(u, (c, t == v));
                    continue;
                }
                // (A select both sides of which come from the read is of the arm.)
                joint.ends.remove(&u);
                self.arm_cost(local.body[u])?;
                joint.members.insert(u);
                if joint.members.len() > MAX_MEMBERS {
                    return None;
                }
                todo.push(u);
            }
        }
        for c in joint.ends.values() {
            if !joint.conds.contains(c) {
                joint.conds.push(*c);
            }
        }
        let some_always = joint.conds.iter().any(|&(c, when)| joint.conds.contains(&(c, !when)));
        let fine = (2..=MAX_CONDS).contains(&joint.conds.len()) && !some_always && self.one_side_each(&joint, local);
        fine.then_some(joint)
    }

    /// `joint` with what nothing else reads of what leads to it, and with what
    /// has to come before its branch; and its cost. `None`: it cannot stand
    /// there.
    fn placed(&self, mut joint: Joint, local: &Local<'_>, effects: &[Effect]) -> Option<(u32, Joint)> {
        let place = *joint.ends.keys().next()?;
        let class = |p: usize| self.class(effects, local.body[p]);
        let last = *joint.members.last()?;
        for p in (0..last).rev() {
            if !joint.members.contains(&p)
                && !joint.ends.contains_key(&p)
                && !local.outside[local.body[p] as usize]
                && !local.users[p].is_empty()
                && local.users[p].iter().all(|u| joint.members.contains(u))
                && class(p) == Effect::Pure
                && self.arm_cost(local.body[p]).is_some()
            {
                joint.members.insert(p);
            }
        }
        // The conditions, and what the arm reads of others: made before the branch.
        let mut todo: Vec<V> = joint.conds.iter().map(|c| c.0).collect();
        for &p in &joint.members {
            for_each_operand(&self.insts[local.body[p] as usize].op, |v| todo.push(v));
        }
        while let Some(v) = todo.pop() {
            let V::Inst(i) = v else { continue };
            let Some(&p) = local.at.get(&i) else { continue };
            if joint.members.contains(&p) || p < place || joint.hoist.contains(&p) {
                continue;
            }
            // (A select of the arm's own, or what must stay where it is.)
            if joint.ends.contains_key(&p) || self.arm_cost(i).is_none() || !matches!(class(p), Effect::Pure | Effect::Reads) {
                return None;
            }
            joint.hoist.insert(p);
            for_each_operand(&self.insts[i as usize].op, |v| todo.push(v));
        }
        // What is made before the branch must not read the arm.
        let early = |v: V| !matches!(v, V::Inst(i) if local.at.get(&i).is_some_and(|p| joint.members.contains(p)));
        let mut clean = joint.conds.iter().all(|c| early(c.0));
        for &p in &joint.hoist {
            for_each_operand(&self.insts[local.body[p] as usize].op, |v| clean &= early(v));
        }
        if !clean {
            return None;
        }
        // No read changes places with a store.
        let moved = || joint.members.iter().chain(&joint.hoist).copied().chain([place]);
        let (from, to) = (moved().min()?, moved().max()?);
        if (from..=to).any(|p| class(p) == Effect::Writes) {
            return None;
        }
        let cost = joint.members.iter().filter_map(|&p| self.arm_cost(local.body[p])).sum();
        Some((cost, joint))
    }

    /// Splits `b` where `joint`'s first select stands.
    fn split_joint(&mut self, b: usize, joint: &Joint) {
        let place = *joint.ends.keys().next().expect("a select");
        let body = std::mem::take(&mut self.blocks[b].body);
        let join = self.split_end(b);
        let arm = self.new_block();
        let of = |from: &dyn Fn(usize) -> bool| -> Vec<u32> {
            (0..body.len()).filter(|&p| from(p)).map(|p| body[p]).collect()
        };
        let mut head = of(&|p| p < place && !joint.members.contains(&p));
        head.extend(joint.hoist.iter().map(|&p| body[p]));
        self.blocks[b].body = head;
        self.blocks[arm].body = joint.members.iter().map(|&p| body[p]).collect();
        self.blocks[join].body = of(&|p| p >= place && !joint.members.contains(&p) && !joint.hoist.contains(&p));
        let mut any: Option<V> = None;
        for &(c, when) in &joint.conds {
            let holds = if when {
                c
            } else {
                let yes = self.bool(true);
                self.bin(b, Bin::Xor, c, yes)
            };
            any = Some(any.map_or(holds, |a| self.bin(b, Bin::Or, a, holds)));
        }
        self.terminate(b, Term::CondBr(any.expect("conditions"), arm, join));
        self.terminate(arm, Term::Br(join));
        // What the selects read of the arm, or nothing.
        let mut joins: HashMap<V, V> = HashMap::new();
        for (&e, &(_, when)) in &joint.ends {
            let Op::Select(c, t, f) = self.insts[body[e] as usize].op else { unreachable!("a select") };
            let read = if when { t } else { f };
            let joined = if let Some(&j) = joins.get(&read) {
                j
            } else {
                let ty = self.type_of(read);
                let none = if matches!(self.types[ty.0 as usize], TypeDef::Float) { self.f32(0) } else { self.int_const(ty, 0) };
                let j = self.phi(join, ty);
                self.set_phi(j, vec![(read, arm), (none, b)]);
                joins.insert(read, j);
                j
            };
            self.insts[body[e] as usize].op = if when { Op::Select(c, joined, f) } else { Op::Select(c, t, joined) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Term, V, pred};
    use super::super::check;

    /// How the program below differs from the plain one.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum But {
        Nothing,
        /// Each condition is made right before its select.
        Late,
        /// The other side of the selects takes what was read.
        Else,
        /// A store between the reads and the selects.
        Store,
        /// One read's result is stored as well.
        Shared,
        /// The last condition looks at what was read.
        Circular,
        /// All selects have one condition.
        One,
    }

    /// The four neighbours of one read, as a gather gives them.
    fn gathered(but: But) -> Module {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let four = m.named_struct("dx.types.ResRet.i32", vec![i32t; 4]);
        let (rty, gty, wty, main_ty) =
            (m.func_ty(i32t, vec![i32t, i32t]), m.func_ty(four, vec![i32t, i32t]), m.func_ty(void, vec![i32t, i32t]), m.func_ty(void, vec![]));
        for t in [rty, gty, wty, main_ty] {
            m.ptr(t);
        }
        let plain = m.function("dx.op.bufferLoad.i32", rty, Some(Attr::ReadOnly), false);
        let reads = m.function("dx.op.textureGather.i32", gty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", wty, Some(Attr::NoUnwind), false);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let n = [0, 1, 2, 3, 4].map(|n| m.i32(n));
        let x: Vec<V> = (0..5).map(|k| m.call(b, plain, vec![n[0], n[k]])).collect();
        let cond = |m: &mut Module, k: usize, got: V| match but {
            But::One => m.cmp(b, pred::SLT, x[0], x[1]),
            But::Circular if k == 3 => m.cmp(b, pred::SLT, got, x[4]),
            _ => m.cmp(b, pred::SLT, x[k], x[k + 1]),
        };
        let mut c = Vec::new();
        if but == But::One {
            let one = cond(&mut m, 0, x[0]);
            c = vec![one; 4];
        } else if !matches!(but, But::Late | But::Circular) {
            c = (0..4).map(|k| cond(&mut m, k, x[0])).collect();
        }
        let got: Vec<Vec<V>> = (0..2)
            .map(|g| {
                let r = m.call(b, reads, vec![x[g], n[g]]);
                (0..4).map(|k| m.extract(b, r, k)).collect()
            })
            .collect();
        if but == But::Store {
            m.call(b, writes, vec![n[0], x[0]]);
        }
        let mut sum = x[4];
        for k in 0..4 {
            let c = if c.is_empty() { cond(&mut m, k, got[0][0]) } else { c[k] };
            for from in &got {
                let part = if but == But::Else { m.select(b, c, n[0], from[k]) } else { m.select(b, c, from[k], n[0]) };
                sum = m.bin(b, Bin::Add, sum, part);
            }
        }
        m.call(b, writes, vec![n[1], sum]);
        if but == But::Shared {
            m.call(b, writes, vec![n[2], got[0][2]]);
            m.call(b, writes, vec![n[2], got[1][2]]);
        }
        m.terminate(b, Term::Ret);
        m
    }

    #[test]
    fn a_gather_no_neighbour_of_which_counts_is_not_made() {
        for (but, made) in [
            (But::Nothing, 1),
            (But::Late, 1),
            (But::Else, 1),
            (But::Store, 0),
            (But::Shared, 0),
            // (The other gather still may, but alone costs too little.)
            (But::Circular, 0),
            (But::One, 0),
        ] {
            let mut m = gathered(but);
            check::ssa(&m).expect("sound before");
            assert_eq!(m.joint_arms(), made, "{but:?}");
            check::ssa(&m).unwrap_or_else(|e| panic!("{but:?}: {e}"));
            assert_eq!(m.blocks.len(), 1 + 2 * made);
            if made == 1 {
                let name = |i: &u32| matches!(&m.insts[*i as usize].op, super::Op::Call(f, _) if m.funcs[*f as usize].name.contains("Gather"));
                assert_eq!(m.blocks.iter().map(|b| b.body.iter().filter(|i| name(i)).count()).collect::<Vec<_>>(), [0, 0, 2]);
            }
            m.write();
        }
    }
}
