//! `Options::last_step` (mac, `VICTORY_LAST_STEP=1`): what a round of a loop
//! works out of where it ends, the next does not work out again of where it
//! starts.
//!
//! The fog's programs step along a ray and ask each round in which slice of
//! the volume the step starts and in which it ends, by a logarithm each:
//!
//! ```text
//! loop { near = join(start, far);  far = ..;  a = slice(near);  b = slice(far);  .. }
//! ```
//!
//! From the second round on `a` is the last round's `b`. With this a join at the
//! loop's top brings it, and only the first round's is worked out, before the
//! loop.
//!
//! Exact, and by the program's own shape, not by its name:
//!
//! - `a` and `b` are made alike, but for the one being of the join's value and the
//!   other of what the join gets from the round; all else in them is the same in
//!   every round (made outside the loop, of constants, or read at a constant
//!   place of a view that is only read);
//! - both stand in one block that every whole round comes to once, or that a
//!   condition made outside the loop leads to in every round or in none. That
//!   condition then also decides whether the first round's is worked out, so
//!   nothing is read that the program does not read;
//! - it is a logarithm or an exponential, or a sine or the like, that is saved.
//!
//! Mac: the idea is larp's (larp-macos 7ee22266, GPL-3.0; its forms of two fog
//! programs carry the slice's number along); nothing of its shaders is taken,
//! this is a rule over what the lowering made of any program.

//!
//! What it costs. A value of the join's has its like looked for among what its
//! block makes, and two values are compared part by part. Asked of every two
//! in a block of thousands that is a table of hundreds of millions of pairs: a
//! compute program of 13 842 instructions took minutes and gigabytes that way,
//! and the port's worker stood on it for a whole run. So only those made as the
//! value is are asked ([`Shapes`]: two that are alike have one shape, and a
//! block's values are found by theirs), and all the looking is counted
//! ([`WORK`]): a program that takes more is left as it was, and says so
//! (`switched::gave_up`).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use super::super::{Cast, Inst, MdDef, Module, Op, Term, TypeDef, V, for_each_operand, successors};
use super::{Tree, map_operands};

/// How deep an expression is looked into.
const DEEP: u32 = 64;

/// How much looking through one program's loops may cost: an instruction
/// passed over is 1, two values compared are [`PAIR`]. Past it the program is
/// left as it was.
const WORK: u64 = 1 << 26;

/// What comparing two values costs of [`WORK`].
const PAIR: u64 = 64;

#[cfg(test)]
thread_local! {
    /// Another limit than [`WORK`], and the most one program's pass has cost on
    /// this thread since it was last asked.
    static WORK_HERE: Cell<Option<u64>> = const { Cell::new(None) };
    static COST: Cell<u64> = const { Cell::new(0) };
}

/// The most the pass has cost for one program on this thread since the last
/// call, for the tool that lists it (`both_forms_tests::every_program_made`).
#[cfg(test)]
pub(crate) fn most_cost() -> u64 {
    COST.replace(0)
}

/// `n` of what is left; nothing is left once more is asked than there is.
fn take(left: &Cell<u64>, n: u64) {
    left.set(left.get().saturating_sub(n));
}

/// A number for `of`: the same in every run.
fn number<T: Hash>(of: &T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    of.hash(&mut h);
    h.finish()
}

/// A loop with one way in and one way back.
struct Loop {
    head: usize,
    /// The block before it, and the one that goes back.
    from: usize,
    back: usize,
    blocks: HashSet<usize>,
}

/// What to carry along.
struct Carry {
    at: Loop,
    /// The block both stand in.
    block: usize,
    /// The condition that leads to it, and which way; `None`: every round comes.
    only_if: Option<(V, bool)>,
    /// The join, and what it starts from.
    join: u32,
    start: V,
    /// What is worked out of the join, and what is the same of the round's.
    pairs: Vec<(u32, V)>,
}

/// The module's shape, and what is asked again and again.
struct Asked<'m> {
    m: &'m Module,
    home: &'m [usize],
    within: &'m HashSet<usize>,
    /// Whether an instruction is the same in every round.
    still: HashMap<u32, bool>,
    /// The join and what it gets from the round.
    join: V,
    next: V,
    same: HashMap<(V, V), bool>,
    /// What is left of [`WORK`].
    left: &'m Cell<u64>,
}

/// What a value of a loop is made of that [`Asked::still`] does not hold the
/// same in every round: nothing, one such value (a join, a read, a call), or
/// more than one. A value has its like ([`Asked::alike`]) only if it is the
/// join alone: whatever else there is in it would have to be the same value in
/// its like, and the same in every round.
#[derive(Clone, Copy, PartialEq)]
enum Changing {
    Nothing,
    One(u32),
    More,
}

/// What values are made of, as numbers. Two values that [`Asked::alike`] holds
/// alike have the same: the one's taken with what the join gets from the round
/// in the join's place, the other's as it is. (Not the other way: two of one
/// shape may still differ, in what is not the same in every round and past
/// [`DEEP`].)
struct Shapes<'m> {
    m: &'m Module,
    /// Per instruction, its operation without its operands; no round of the pass
    /// changes it.
    kinds: &'m mut HashMap<u32, u64>,
    /// Per instruction: as it is; and, for those in which the join alone
    /// changes, with the join's value taken for the round's.
    plain: HashMap<u32, u64>,
    joined: HashMap<u32, u64>,
    /// Per instruction of the loop that is looked into: what it is made of that
    /// is not the same in every round.
    changing: HashMap<u32, Changing>,
    /// The join, and the shape of what it gets from the round.
    join: Option<u32>,
    next: u64,
    /// What the join gets from the round with what is made of that the same
    /// way: the like of a value made of the join is one of these.
    of_next: HashSet<u32>,
    left: &'m Cell<u64>,
}

impl Shapes<'_> {
    /// From here on the values are another loop's, of the blocks `blocks`;
    /// `within`: what those make, each after what it is made of; `home`: the
    /// block of each instruction.
    fn for_loop(&mut self, home: &[usize], blocks: &HashSet<usize>, within: impl Iterator<Item = u32>) {
        let m = self.m;
        self.changing.clear();
        self.join = None;
        for i in within {
            if !self.open(i) {
                continue;
            }
            let mut all = Changing::Nothing;
            for_each_operand(&m.insts[i as usize].op, |v| {
                let V::Inst(j) = v else { return };
                let one = match self.changing.get(&j) {
                    Some(&changing) => changing,
                    // (Made before the loop.)
                    None if home[j as usize] != usize::MAX && !blocks.contains(&home[j as usize]) => Changing::Nothing,
                    None => Changing::One(j),
                };
                all = match (all, one) {
                    (Changing::Nothing, one) | (one, Changing::Nothing) => one,
                    (Changing::One(a), Changing::One(b)) if a == b => all,
                    _ => Changing::More,
                };
            });
            self.changing.insert(i, all);
        }
    }

    /// From here on the shapes are another join's of that loop, which gets `next`
    /// from the round; `within` as in [`Shapes::for_loop`].
    fn for_join(&mut self, join: u32, next: V, within: impl Iterator<Item = u32>) {
        let m = self.m;
        self.joined.clear();
        self.join = Some(join);
        self.next = self.shape(next, false);
        self.of_next = match m.bare(next) {
            V::Inst(i) => HashSet::from([i]),
            _ => HashSet::new(),
        };
        for i in within {
            let mut of_next = false;
            for_each_operand(&m.insts[i as usize].op, |v| of_next |= matches!(v, V::Inst(j) if self.of_next.contains(&j)));
            if of_next && self.open(i) {
                self.of_next.insert(i);
            }
        }
    }

    /// Whether the join alone changes in `i` from round to round.
    fn of_join_alone(&self, i: u32) -> bool {
        self.join.is_some_and(|join| self.changing.get(&i) == Some(&Changing::One(join)))
    }

    /// Whether what `i` is made of is looked into, as [`Asked::alike`] and
    /// [`Asked::still`] do.
    fn open(&self, i: u32) -> bool {
        self.m.plain(i) || matches!(self.m.insts[i as usize].op, Op::Extract(..)) || self.m.read_of_constants(i)
    }

    /// The operation of `i` without its operands, as [`Asked::alike`] compares it.
    fn kind(&mut self, i: u32) -> u64 {
        if let Some(&kind) = self.kinds.get(&i) {
            return kind;
        }
        let mut op = self.m.insts[i as usize].op.clone();
        map_operands(&mut op, |_| V::Const(0));
        let kind = number(&format!("{op:?}"));
        self.kinds.insert(i, kind);
        kind
    }

    /// The shape of `v` (not a renaming of another's bits), if it is known yet.
    fn known(&self, v: V, joined: bool) -> Option<u64> {
        match v {
            V::Inst(i) if joined && Some(i) == self.join => Some(self.next),
            V::Inst(i) if joined && self.of_join_alone(i) => self.joined.get(&i).copied(),
            V::Inst(i) => self.plain.get(&i).copied(),
            _ => Some(number(&(0u8, v))),
        }
    }

    /// The shape of `v`; `joined`: with what the join gets from the round in the
    /// join's place. (By a list of what is still to do, not by calls: a chain of
    /// values may be thousands long.)
    fn shape(&mut self, v: V, joined: bool) -> u64 {
        let m = self.m;
        let v = m.bare(v);
        let mut work = vec![v];
        while let Some(&top) = work.last() {
            if self.left.get() == 0 {
                return 0;
            }
            let V::Inst(i) = top else {
                work.pop();
                continue;
            };
            if self.known(top, joined).is_some() {
                work.pop();
                continue;
            }
            take(self.left, 1);
            // What is not made of the join is the same either way. (And what more
            // than the join changes in is not asked about.)
            let of_join = joined && self.of_join_alone(i);
            if joined && !of_join {
                self.shape(top, false);
                work.pop();
                continue;
            }
            // And what is not looked into is itself. (What is made of the join is.)
            if !self.open(i) {
                self.plain.insert(i, number(&(0u8, top)));
                work.pop();
                continue;
            }
            let mut of = Vec::new();
            for_each_operand(&m.insts[i as usize].op, |v| of.push(m.bare(v)));
            let shapes: Vec<Option<u64>> = of.iter().map(|&v| self.known(v, joined)).collect();
            if shapes.iter().all(Option::is_some) {
                let shape = number(&(1u8, m.insts[i as usize].ty.0, self.kind(i), shapes));
                if of_join { &mut self.joined } else { &mut self.plain }.insert(i, shape);
                work.pop();
            } else {
                work.extend(of.into_iter().zip(shapes).filter(|s| s.1.is_none()).map(|s| s.0));
            }
        }
        self.known(v, joined).unwrap_or(0)
    }
}

impl Module {
    /// Carries such values along. How many; none, and the program as it was,
    /// where there is more to look through than [`WORK`].
    pub(crate) fn last_step(&mut self) -> usize {
        #[cfg(test)]
        let work = WORK_HERE.get().unwrap_or(WORK);
        #[cfg(not(test))]
        let work = WORK;
        let left = Cell::new(work);
        let mut kinds = HashMap::new();
        let mut before: Option<Module> = None;
        let mut carried = 0;
        loop {
            let found = self.to_carry(&mut kinds, &left);
            if left.get() == 0 {
                if let Some(before) = before {
                    *self = before;
                }
                crate::emit::switched::gave_up(crate::emit::switched::LAST_STEP);
                carried = 0;
                break;
            }
            let Some(c) = found else { break };
            if before.is_none() {
                before = Some(self.clone());
            }
            carried += c.pairs.len();
            self.carry_along(&c);
        }
        #[cfg(test)]
        COST.set(COST.get().max(work - left.get()));
        carried
    }

    /// What to carry next, if anything. With nothing `left`, what it gives means
    /// nothing.
    fn to_carry(&self, kinds: &mut HashMap<u32, u64>, left: &Cell<u64>) -> Option<Carry> {
        take(left, self.insts.len() as u64);
        if left.get() == 0 {
            return None;
        }
        let mut shapes = Shapes { m: self, kinds, plain: HashMap::new(), joined: HashMap::new(), changing: HashMap::new(), join: None, next: 0, of_next: HashSet::new(), left };
        // What reads each value, and what each block makes by its shape and in
        // the block's order: made when first asked for.
        let mut read_by: Option<Vec<Vec<u32>>> = None;
        let mut shaped: HashMap<usize, HashMap<u64, Vec<u32>>> = HashMap::new();
        let tree = self.dominator_tree();
        let mut number = vec![usize::MAX; self.blocks.len()];
        let mut above = vec![usize::MAX; self.blocks.len()];
        let mut home = vec![usize::MAX; self.insts.len()];
        for (n, &b) in tree.order.iter().enumerate() {
            number[b] = n;
            tree.children[b].iter().for_each(|&c| above[c] = b);
            self.blocks[b].phis.iter().chain(&self.blocks[b].body).for_each(|&i| home[i as usize] = b);
        }
        let covers = |a: usize, mut b: usize| {
            while b != a && b != usize::MAX {
                b = above[b];
            }
            b == a
        };
        let live = self.live();
        for &head in &tree.order {
            let &[p, q] = tree.preds[head].as_slice() else { continue };
            let (from, back) = match (covers(head, p), covers(head, q)) {
                (false, true) => (p, q),
                (true, false) => (q, p),
                _ => continue,
            };
            let mut blocks = HashSet::from([head]);
            let mut work = vec![back];
            while let Some(b) = work.pop() {
                if blocks.insert(b) {
                    work.extend(&tree.preds[b]);
                }
            }
            let order: Vec<usize> = tree.order.iter().copied().filter(|b| blocks.contains(b)).collect();
            // (Few loops have any.)
            if !order.iter().any(|&b| self.blocks[b].body.iter().any(|&i| self.dear(i))) {
                continue;
            }
            // Only a value in which one join alone changes from round to round
            // has its like, and only one with something dear in it is looked
            // for: the joins that some dear value is made of alone.
            take(left, self.insts.len() as u64);
            if left.get() == 0 {
                return None;
            }
            let within = || order.iter().flat_map(|&b| self.blocks[b].body.iter().copied());
            shapes.for_loop(&home, &blocks, within());
            let alone: HashSet<u32> = within()
                .filter(|&i| self.dear(i))
                .filter_map(|i| match shapes.changing.get(&i) {
                    Some(&Changing::One(join)) => Some(join),
                    _ => None,
                })
                .collect();
            for &join in &self.blocks[head].phis {
                let Op::Phi(ways) = &self.insts[join as usize].op else { continue };
                let way = |b: usize| ways.iter().find(|w| w.1 == b).map(|w| w.0);
                let (Some(start), Some(next)) = (way(from), way(back)) else { continue };
                let V::Inst(gets) = self.bare(next) else { continue };
                // (A join that keeps its value, or gets another's.)
                if home[gets as usize] == usize::MAX || !blocks.contains(&home[gets as usize]) || matches!(self.insts[gets as usize].op, Op::Phi(_)) && home[gets as usize] == head {
                    continue;
                }
                if !alone.contains(&join) {
                    continue;
                }
                take(left, self.insts.len() as u64);
                if left.get() == 0 {
                    return None;
                }
                let made_of = self.made_of_join(&order, join);
                let mut told = false;
                for &block in &order {
                    let near: Vec<u32> = self.blocks[block].body.iter().copied().filter(|&i| live[i as usize] && made_of.get(&i) == Some(&true)).collect();
                    if !near.iter().any(|i| shapes.changing.get(i) == Some(&Changing::One(join))) {
                        continue;
                    }
                    let Some(only_if) = self.comes_each_round(&tree, &home, &covers, &blocks, head, back, block) else { continue };
                    // (What the join gets is not made again after the block.)
                    take(left, blocks.len() as u64);
                    if left.get() == 0 {
                        return None;
                    }
                    let later = self.gone_to_from(block, head, &blocks);
                    if later.contains(&block) || later.contains(&home[gets as usize]) {
                        continue;
                    }
                    if !told {
                        shapes.for_join(join, V::Inst(gets), within());
                        told = true;
                    }
                    // The like of a value made of the join is made of what the join
                    // gets, the same way: a block with none of those has no pair.
                    let likes: Vec<u32> = self.blocks[block].body.iter().copied().filter(|j| shapes.of_next.contains(j)).collect();
                    if likes.is_empty() {
                        continue;
                    }
                    let read_by = read_by.get_or_insert_with(|| {
                        take(left, self.insts.len() as u64);
                        self.read_by()
                    });
                    let shaped = shaped.entry(block).or_insert_with(|| {
                        take(left, self.blocks[block].body.len() as u64);
                        let mut shaped: HashMap<u64, Vec<u32>> = HashMap::new();
                        for &j in &self.blocks[block].body {
                            shaped.entry(shapes.shape(V::Inst(j), false)).or_default().push(j);
                        }
                        shaped
                    });
                    let mut asked = Asked { m: self, home: &home, within: &blocks, still: HashMap::new(), join: V::Inst(join), next: V::Inst(gets), same: HashMap::new(), left };
                    let pairs = self.pairs(&mut asked, &mut shapes, shaped, &likes, read_by, block, &near);
                    if left.get() == 0 {
                        return None;
                    }
                    if !pairs.is_empty() {
                        return Some(Carry { at: Loop { head, from, back, blocks: blocks.clone() }, block, only_if, join, start, pairs });
                    }
                }
            }
        }
        None
    }

    /// Per instruction made of `join` by plain arithmetic: whether something dear
    /// is among it.
    fn made_of_join(&self, order: &[usize], join: u32) -> HashMap<u32, bool> {
        let mut made: HashMap<u32, bool> = HashMap::from([(join, false)]);
        for &i in order.iter().flat_map(|&b| &self.blocks[b].body).filter(|&&i| self.plain(i)) {
            let mut of: Option<bool> = None;
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(j) = v
                    && let Some(&dear) = made.get(&j)
                {
                    of = Some(of.unwrap_or(false) || dear);
                }
            });
            if let Some(dear) = of {
                made.insert(i, dear || self.dear(i));
            }
        }
        made
    }

    /// Whether `block` is come to once in every round that goes back to the
    /// top; or, by a condition made outside the loop, in every one or none.
    #[allow(clippy::too_many_arguments)]
    fn comes_each_round(&self, tree: &Tree, home: &[usize], covers: &dyn Fn(usize, usize) -> bool, within: &HashSet<usize>, head: usize, back: usize, block: usize) -> Option<Option<(V, bool)>> {
        if covers(block, back) {
            return Some(None);
        }
        let &[before] = tree.preds[block].as_slice() else { return None };
        if block == head || !covers(before, back) {
            return None;
        }
        let Some(Term::CondBr(c, yes, no)) = self.blocks[before].term else { return None };
        let outside = match c {
            V::Inst(i) => home[i as usize] != usize::MAX && !within.contains(&home[i as usize]),
            _ => true,
        };
        (outside && yes != no).then_some(Some((c, yes == block)))
    }

    /// The loop's blocks gone to from `block` before the top is come to again.
    fn gone_to_from(&self, block: usize, head: usize, within: &HashSet<usize>) -> HashSet<usize> {
        let mut found = HashSet::new();
        let mut work = vec![block];
        while let Some(b) = work.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if s != head && within.contains(&s) && found.insert(s) {
                    work.push(s);
                }
            }
        }
        found
    }

    /// What of `near`, in `block`, has its like of the round's own value there:
    /// the whole of each such expression, not its parts.
    /// `shaped`: what the block makes, by its shape and in the block's order
    /// (only one of a value's own shape can be its like); `likes`: what of it
    /// is made of what the join gets from the round (only one of those can);
    /// `read_by`: [`Module::read_by`].
    #[allow(clippy::too_many_arguments)]
    fn pairs(&self, asked: &mut Asked<'_>, shapes: &mut Shapes<'_>, shaped: &HashMap<u64, Vec<u32>>, likes: &[u32], read_by: &[Vec<u32>], block: usize, near: &[u32]) -> Vec<(u32, V)> {
        take(asked.left, (near.len() + likes.len()) as u64);
        // (Two that are alike are of one type and one operation.)
        let mut kinds: HashSet<(u32, u64)> = HashSet::new();
        for &j in likes {
            if let V::Inst(j) = self.bare(V::Inst(j)) {
                kinds.insert((self.insts[j as usize].ty.0, shapes.kind(j)));
            }
        }
        let mut pairs: Vec<(u32, V)> = Vec::new();
        let mut gone: HashSet<u32> = HashSet::new();
        for &i in near.iter().rev() {
            // (Read by what goes anyway, and by nothing else: nothing in another
            // block, or in none, reads it.)
            let r = &read_by[i as usize];
            if !r.is_empty() && r.iter().all(|&r| asked.home[r as usize] == block && gone.contains(&r)) {
                gone.insert(i);
                continue;
            }
            let ty = self.insts[i as usize].ty;
            if !matches!(self.types[ty.0 as usize], TypeDef::Int(_) | TypeDef::Float) || matches!(self.insts[i as usize].op, Op::Cast(Cast::Bitcast, _)) {
                continue;
            }
            if !shapes.of_join_alone(i) || !kinds.contains(&(ty.0, shapes.kind(i))) {
                continue;
            }
            let shape = shapes.shape(V::Inst(i), true);
            let like = shaped.get(&shape).into_iter().flatten().copied().find(|&j| j != i && self.insts[j as usize].ty == ty && asked.alike(V::Inst(i), V::Inst(j), 0));
            if asked.left.get() == 0 {
                return Vec::new();
            }
            if let Some(j) = like {
                pairs.push((i, V::Inst(j)));
                gone.insert(i);
            }
        }
        pairs
    }

    /// What reads each value: per instruction, the joins and instructions of
    /// every block that it is an operand of, once for each time.
    fn read_by(&self) -> Vec<Vec<u32>> {
        let mut read_by = vec![Vec::new(); self.insts.len()];
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(j) = v {
                        read_by[j as usize].push(i);
                    }
                });
            }
        }
        read_by
    }

    /// `v` as it was before its bits were called something else.
    fn bare(&self, mut v: V) -> V {
        while let V::Inst(i) = v
            && let Op::Cast(Cast::Bitcast, of) = self.insts[i as usize].op
        {
            v = of;
        }
        v
    }

    /// An operation that takes a GPU many cycles: `dx.op.unary.f32`'s cosine to
    /// hyperbolic tangent, exponential and logarithm.
    fn dear(&self, i: u32) -> bool {
        self.unary_op(i).is_some_and(|op| (12..=21).contains(&op) || op == 23)
    }

    fn unary_op(&self, i: u32) -> Option<i64> {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.unary.f32" => self.int_value(args[0]),
            _ => None,
        }
    }

    /// A buffer read at a place that is one number, through a view the program
    /// can only read through.
    fn read_of_constants(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return false };
        let name = &self.funcs[*f as usize].name;
        if !["dx.op.rawBufferLoad.", "dx.op.cbufferLoadLegacy."].iter().any(|n| name.starts_with(n)) || !self.read_only_view(args[1]) {
            return false;
        }
        args[2..].iter().all(|&v| match v {
            // (The lowering adds up a view's offset and the instruction's.)
            V::Inst(j) => matches!(self.insts[j as usize].op, Op::Bin(_, V::Const(_), V::Const(_))),
            _ => true,
        })
    }

    /// Whether instruction `i` only computes, of its operands alone.
    fn plain(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) => true,
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or("");
                // (Its operations from 83 on are the derivatives.)
                self.unary_op(i).is_some_and(|op| op < 83) || ["binary.", "tertiary.", "isSpecialFloat.", "legacyF16ToF32", "legacyF32ToF16"].iter().any(|n| name.starts_with(n))
            }
            _ => false,
        }
    }

    /// Lays the joins, and the first round's values before the loop.
    fn carry_along(&mut self, c: &Carry) {
        let Loop { head, from, back, ref blocks } = c.at;
        // Before the loop: the condition's block if there is one, the values',
        // and the one that goes on to the loop.
        let work = self.new_block();
        let after = if c.only_if.is_some() { self.new_block() } else { work };
        let first = if let Some((cond, when)) = c.only_if {
            let first = self.new_block();
            self.blocks[first].term = Some(if when { Term::CondBr(cond, work, after) } else { Term::CondBr(cond, after, work) });
            self.blocks[work].term = Some(Term::Br(after));
            first
        } else {
            work
        };
        self.blocks[after].term = Some(Term::Br(head));
        match &mut self.blocks[from].term {
            Some(Term::Br(to)) => *to = first,
            Some(Term::CondBr(_, yes, no)) => [yes, no].into_iter().filter(|to| **to == head).for_each(|to| *to = first),
            _ => {}
        }
        for p in self.blocks[head].phis.clone() {
            if let Op::Phi(ways) = &mut self.insts[p as usize].op {
                ways.iter_mut().filter(|w| w.1 == from).for_each(|w| w.1 = after);
            }
        }
        let mut inside: HashSet<u32> = HashSet::new();
        for &b in blocks {
            inside.extend(self.blocks[b].phis.iter().chain(&self.blocks[b].body));
        }
        let mut made: HashMap<u32, V> = HashMap::from([(c.join, c.start)]);
        let joins = self.joins_after(c);
        let mut instead: HashMap<u32, V> = HashMap::new();
        for &(near, far) in &c.pairs {
            let ty = self.insts[near as usize].ty;
            let mut start = self.made_again(work, near, &inside, &mut made);
            let carried = self.phi(head, ty);
            if c.only_if.is_some() {
                let zero = if self.types[ty.0 as usize] == TypeDef::Float { self.f32(0) } else { self.int_const(ty, 0) };
                let met = self.phi(after, ty);
                self.set_phi(met, vec![(start, work), (zero, first)]);
                start = met;
            }
            // What the round made reaches the way back through these; a round
            // that made none keeps the value, which nothing reads then.
            let met: HashMap<usize, V> = joins.0.iter().map(|&(b, _)| (b, self.phi(b, ty))).collect();
            let at_end_of = |mut b: usize| loop {
                if b == c.block {
                    return far;
                }
                if b == head {
                    return carried;
                }
                if let Some(&v) = met.get(&b) {
                    return v;
                }
                b = joins.1[&b];
            };
            for (b, preds) in &joins.0 {
                self.set_phi(met[b], preds.iter().map(|&p| (at_end_of(p), p)).collect());
            }
            self.set_phi(carried, vec![(start, after), (at_end_of(back), back)]);
            instead.insert(near, carried);
        }
        let new = |v: V| match v {
            V::Inst(i) => instead.get(&i).copied().unwrap_or(v),
            _ => v,
        };
        self.blocks[c.block].body.retain(|i| !instead.contains_key(i));
        self.insts.iter_mut().for_each(|i| map_operands(&mut i.op, new));
        for blk in &mut self.blocks {
            if let Some(Term::CondBr(v, ..)) = &mut blk.term {
                *v = new(*v);
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = new(*v);
            }
        }
    }

    /// The loop's blocks where ways from the block and past it meet, with
    /// what leads to each; and each of the loop's blocks' next one above.
    #[allow(clippy::type_complexity)]
    fn joins_after(&self, c: &Carry) -> (Vec<(usize, Vec<usize>)>, HashMap<usize, usize>) {
        let tree = self.dominator_tree();
        let mut above: HashMap<usize, usize> = HashMap::new();
        for &b in &tree.order {
            above.extend(tree.children[b].iter().map(|&s| (s, b)));
        }
        let mut edges: HashMap<usize, Vec<usize>> = HashMap::new();
        for &j in &tree.order {
            if j == c.at.head || !c.at.blocks.contains(&j) || tree.preds[j].len() < 2 {
                continue;
            }
            for &p in &tree.preds[j] {
                let mut at = p;
                while at != above[&j] {
                    edges.entry(at).or_default().push(j);
                    at = above[&at];
                }
            }
        }
        let (mut found, mut work) = (Vec::new(), vec![c.block]);
        while let Some(b) = work.pop() {
            for &j in edges.get(&b).into_iter().flatten() {
                if !found.contains(&j) {
                    found.push(j);
                    work.push(j);
                }
            }
        }
        (found.into_iter().map(|j| (j, tree.preds[j].clone())).collect(), above)
    }

    /// Instruction `i` at the end of block `b`, with what it is made of that the
    /// loop has.
    fn made_again(&mut self, b: usize, i: u32, inside: &HashSet<u32>, made: &mut HashMap<u32, V>) -> V {
        if let Some(&v) = made.get(&i) {
            return v;
        }
        if !inside.contains(&i) {
            return V::Inst(i);
        }
        let Inst { ty, mut op } = self.insts[i as usize].clone();
        let mut of = Vec::new();
        for_each_operand(&op, |v| of.push(v));
        for v in &mut of {
            if let V::Inst(j) = *v {
                *v = self.made_again(b, j, inside, made);
            }
        }
        let mut of = of.into_iter();
        map_operands(&mut op, |_| of.next().expect("as many operands"));
        let new = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        self.blocks[b].body.push(new);
        made.insert(i, V::Inst(new));
        V::Inst(new)
    }
}

impl Asked<'_> {
    /// Whether `v` is the same in every round.
    fn still(&mut self, v: V, deep: u32) -> bool {
        let V::Inst(i) = v else { return true };
        if let Some(&known) = self.still.get(&i) {
            return known;
        }
        let home = self.home[i as usize];
        let is = if home == usize::MAX || deep > DEEP {
            false
        } else if !self.within.contains(&home) {
            true
        } else if self.m.plain(i) || matches!(self.m.insts[i as usize].op, Op::Extract(..)) || self.read_of_constants(i) {
            let mut of = Vec::new();
            for_each_operand(&self.m.insts[i as usize].op, |v| of.push(v));
            of.into_iter().all(|v| self.still(v, deep + 1))
        } else {
            false
        };
        self.still.insert(i, is);
        is
    }

    fn read_of_constants(&self, i: u32) -> bool {
        self.m.read_of_constants(i)
    }

    /// Whether `a` of the join's value is what `b` is of the round's.
    fn alike(&mut self, a: V, b: V, deep: u32) -> bool {
        let (a, b) = (self.m.bare(a), self.m.bare(b));
        if a == self.join {
            return b == self.next;
        }
        if a == b {
            return self.still(a, 0);
        }
        let (V::Inst(i), V::Inst(j)) = (a, b) else { return false };
        if let Some(&known) = self.same.get(&(a, b)) {
            return known;
        }
        // (Nothing left: whatever is said now is not used.)
        if self.left.get() < PAIR {
            self.left.set(0);
            return false;
        }
        take(self.left, PAIR);
        let m = self.m;
        let (x, y) = (&m.insts[i as usize], &m.insts[j as usize]);
        let kind = |op: &Op| {
            let mut op = op.clone();
            map_operands(&mut op, |_| V::Const(0));
            format!("{op:?}")
        };
        let either = (m.plain(i) && m.plain(j)) || matches!(x.op, Op::Extract(..)) || (self.read_of_constants(i) && self.read_of_constants(j));
        let is = deep < DEEP && either && x.ty == y.ty && std::mem::discriminant(&x.op) == std::mem::discriminant(&y.op) && kind(&x.op) == kind(&y.op) && {
            let mut of: [Vec<V>; 2] = Default::default();
            for_each_operand(&x.op, |v| of[0].push(v));
            for_each_operand(&y.op, |v| of[1].push(v));
            let [p, q] = of;
            p.len() == q.len() && p.into_iter().zip(q).all(|(p, q)| self.alike(p, q, deep + 1))
        };
        self.same.insert((a, b), is);
        is
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V, pred};
    use super::super::check;
    use super::super::group::{Group, differs};

    /// How many more slices [`With::Long`] has in the block, and how many more
    /// of each of the two [`With::Chains`] has.
    const LONG: u32 = 2000;
    const CHAINS: u32 = 12;

    /// What is different in a program.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum With {
        /// The numbers are made in every round.
        Nothing,
        /// And [`LONG`] more slices of where the round starts, each by a scale
        /// of its own: none has its like.
        Long,
        /// And [`CHAINS`] more of each of the two, each multiplied on and on,
        /// deeper than an expression is looked into: every one is made as every
        /// other is, and each two of them are compared link by link.
        Chains,
        /// Only if a condition from outside the loop holds, or does not.
        If,
        Unless,
        /// Only if a condition made in the round holds.
        IfInside,
        /// The scale is read through a view that is written, too.
        Written,
        /// One of the two is of another scale.
        OtherScale,
        /// The scale is the round's number.
        ScaleOfRound,
        /// The round goes on from another place than it ends at.
        Elsewhere,
        /// The two stand in a loop of their own.
        Inner,
        /// The rounds are left in the middle, too.
        Left,
    }

    /// Steps along a ray: in each round the number of the slice it starts in and of
    /// that it ends in, both stored.
    fn program(with: With) -> Module {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        let mut function = |name: &str, ret, args: Vec<_>, attr| {
            let ty = m.func_ty(ret, args);
            m.ptr(ty);
            m.function(name, ty, Some(attr), false)
        };
        let id = function("dx.op.flattenedThreadIdInGroup.i32", i32t, vec![i32t], Attr::ReadNone);
        let read = function("dx.op.rawBufferLoad.f32", f32t, vec![i32t; 3], Attr::ReadOnly);
        let unary = function("dx.op.unary.f32", f32t, vec![i32t, f32t], Attr::ReadNone);
        let store = function("dx.op.rawBufferStore.i32", void, vec![i32t; 3], Attr::NoUnwind);
        let properties = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ty = m.func_ty(i32t, vec![i32t, i32t, properties]);
        m.ptr(ty);
        let annotate = m.function("dx.op.annotateHandle", ty, Some(Attr::ReadNone), false);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let entry = m.new_block();
        let [zero, one, three, c96, c139, c216, log, scale_at, row] = [0, 1, 3, 96, 139, 216, 23, 576, 16].map(|k| m.i32(k));
        let kind = m.i32(if with == With::Written { 11 | 1 << 12 } else { 11 });
        let kind = m.aggregate(properties, &[kind, zero]);
        let view = m.call(entry, annotate, vec![c216, three, kind]);
        let id = m.call(entry, id, vec![c96]);
        let odd = m.bin(entry, Bin::And, id, one);
        let odd = m.cmp(entry, pred::EQ, odd, zero);
        let rounds = m.bin(entry, Bin::And, id, three);
        let start = m.call(entry, read, vec![c139, view, id]);
        let start = m.cast(entry, Cast::Bitcast, start, i32t);
        let (head, back, out) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(entry, Term::Br(head));
        let round = m.phi(head, i32t);
        let near = m.phi(head, i32t);
        let step = m.bin(head, Bin::Mul, round, row);
        let step = m.bin(head, Bin::Add, step, id);
        let step = m.call(head, read, vec![c139, view, step]);
        let from = m.cast(head, Cast::Bitcast, near, f32t);
        let far = m.bin(head, Bin::Add, from, step);
        let mut on = head;
        if with == With::Left {
            let to = m.new_block();
            let far = m.cast(head, Cast::Bitcast, far, i32t);
            let far = m.bin(head, Bin::And, far, three);
            let leaves = m.cmp(head, pred::EQ, far, one);
            m.terminate(head, Term::CondBr(leaves, out, to));
            on = to;
        }
        let at = m.new_block();
        match with {
            With::If => m.terminate(on, Term::CondBr(odd, at, back)),
            With::Unless => m.terminate(on, Term::CondBr(odd, back, at)),
            With::IfInside => {
                let c = m.bin(on, Bin::And, round, one);
                let c = m.cmp(on, pred::EQ, c, zero);
                m.terminate(on, Term::CondBr(c, at, back));
            }
            _ => m.terminate(on, Term::Br(at)),
        }
        // (The place is a sum of two constants, as the lowering has it.)
        let place = m.bin(at, Bin::Add, scale_at, zero);
        let scale = m.call(at, read, vec![c139, view, place]);
        let scales: Vec<V> = (1..=if with == With::Long { LONG } else { 0 })
            .map(|k| {
                let k = m.i32(4 * k);
                let place = m.bin(at, Bin::Add, scale_at, k);
                m.call(at, read, vec![c139, view, place])
            })
            .collect();
        let mut slice = |of: V, scale: V| {
            let x = m.cast(at, Cast::Bitcast, of, f32t);
            let x = m.bin(at, Bin::Mul, x, scale);
            let x = m.call(at, unary, vec![log, x]);
            let x = m.bin(at, Bin::Mul, scale, x);
            m.cast(at, Cast::Bitcast, x, i32t)
        };
        let [first, second] = match with {
            With::OtherScale => [slice(near, scale), slice(far, step)],
            With::ScaleOfRound => [slice(near, step), slice(far, step)],
            _ => [slice(near, scale), slice(far, scale)],
        };
        let mut more: Vec<V> = scales.into_iter().map(|scale| slice(near, scale)).collect();
        if with == With::Chains {
            let mut chain = |of: V| {
                let x = m.cast(at, Cast::Bitcast, of, f32t);
                let x = m.bin(at, Bin::Mul, x, scale);
                let mut x = m.call(at, unary, vec![log, x]);
                for _ in 0..super::DEEP + 6 {
                    x = m.bin(at, Bin::Mul, scale, x);
                }
                m.cast(at, Cast::Bitcast, x, i32t)
            };
            for _ in 0..CHAINS {
                more.extend([chain(near), chain(far)]);
            }
        }
        for v in [first, second].into_iter().chain(more) {
            m.call(at, store, vec![id, round, v]);
        }
        if with == With::Inner {
            let seen = m.phi(at, i32t);
            let more = m.bin(at, Bin::Add, seen, one);
            let again = m.cmp(at, pred::EQ, more, one);
            m.set_phi(seen, vec![(zero, on), (more, at)]);
            m.terminate(at, Term::CondBr(again, at, back));
        } else {
            m.terminate(at, Term::Br(back));
        }
        let next = m.bin(back, Bin::Add, round, one);
        let goes = if with == With::Elsewhere { m.bin(back, Bin::Add, far, step) } else { far };
        let goes = m.cast(back, Cast::Bitcast, goes, i32t);
        let done = m.cmp(back, pred::EQ, round, rounds);
        m.terminate(back, Term::CondBr(done, out, head));
        m.set_phi(round, vec![(zero, entry), (next, back)]);
        m.set_phi(near, vec![(start, entry), (goes, back)]);
        m.terminate(out, Term::Ret);
        m
    }

    fn logs_in_the_loop(m: &Module) -> usize {
        let tree = m.dominator_tree();
        let live = m.live();
        // (The loop's top is the first block with joins of two rounds.)
        let inside = tree.order.iter().filter(|&&b| b != 0).flat_map(|&b| &m.blocks[b].body).filter(|&&i| live[i as usize] && m.dear(i)).count();
        let before = |b: usize| m.blocks[b].body.iter().filter(|&&i| live[i as usize] && m.dear(i)).count();
        // (Those the pass made stand in blocks after the program's own.)
        inside - (5..m.blocks.len()).filter(|&b| m.blocks[b].phis.is_empty() && !matches!(m.blocks[b].term, Some(Term::CondBr(..)))).map(before).sum::<usize>()
    }

    fn first_difference(old: &Module, new: &Module) -> Option<String> {
        check::SEEDS.into_iter().chain(1..40).find_map(|seed| {
            let run = |m: &Module| Group::run(m, seed, [16, 2, 1], false);
            differs(&run(old), &run(new))
        })
    }

    /// Every thread stores the same numbers in every round; one logarithm of
    /// the two is left in the loop.
    #[test]
    fn every_round_has_the_slices_it_had() {
        for with in [With::Nothing, With::If, With::Unless, With::Left] {
            let (old, mut new) = (program(with), program(with));
            assert_eq!(new.last_step(), 1, "{with:?}");
            assert_eq!(check::ssa(&new), Ok(()), "{with:?}");
            assert_eq!(first_difference(&old, &new), None, "{with:?}");
            if with != With::Left {
                assert_eq!((logs_in_the_loop(&old), logs_in_the_loop(&new)), (2, 1), "{with:?}");
            }
            new.write();
            // Once is enough.
            assert_eq!(new.last_step(), 0, "{with:?}");
        }
    }

    /// Where the two are not of one thing, or a round may come without the
    /// one before having made its own, nothing is carried.
    #[test]
    fn what_the_round_before_did_not_make_is_made() {
        for with in [With::IfInside, With::Written, With::OtherScale, With::ScaleOfRound, With::Elsewhere, With::Inner] {
            assert_eq!(program(with).last_step(), 0, "{with:?}");
        }
    }

    /// The interpreter tells a wrong first value, a wrong carried one, and a
    /// condition turned round.
    #[test]
    fn what_is_carried_wrong_is_seen() {
        for with in [With::Nothing, With::If] {
            let old = program(with);
            let mut new = old.clone();
            let had = new.insts.len();
            assert_eq!(new.last_step(), 1);
            let zero = new.f32(0);
            let mut spoiled = 0;
            for i in had..new.insts.len() {
                if !matches!(new.insts[i].op, Op::Phi(_)) || new.insts[i].ty != new.type_of(zero) {
                    continue;
                }
                let Op::Phi(ways) = new.insts[i].op.clone() else { continue };
                for n in (0..ways.len()).filter(|&n| ways[n].0 != zero && ways[n].0 != V::Inst(i as u32)) {
                    // (What a round without the block passes on nothing reads.)
                    if matches!(ways[n].0, V::Inst(j) if new.blocks[1].phis.contains(&j)) {
                        continue;
                    }
                    let mut bad = new.clone();
                    let Op::Phi(w) = &mut bad.insts[i].op else { unreachable!() };
                    w[n].0 = zero;
                    assert!(first_difference(&old, &bad).is_some(), "{with:?} {i} {n}");
                    spoiled += 1;
                }
            }
            assert!(spoiled >= 2, "{with:?} {spoiled}");
        }
    }

    /// A block of thousands of values that are no one's like is looked through
    /// as a short one is: the one logarithm is carried, and the others stay.
    /// (Asked of every two of them, this took minutes and gigabytes.)
    #[test]
    fn a_long_block_is_looked_through() {
        let (old, mut new) = (program(With::Long), program(With::Long));
        assert_eq!(new.last_step(), 1);
        assert_eq!(check::ssa(&new), Ok(()));
        let run = |m: &Module, seed: u64| Group::run(m, seed, [16, 2, 1], false);
        assert_eq!(check::SEEDS.into_iter().find_map(|seed| differs(&run(&old, seed), &run(&new, seed))), None);
        assert_eq!((logs_in_the_loop(&old), logs_in_the_loop(&new)), (2 + LONG as usize, 1 + LONG as usize));
        assert_eq!(new.last_step(), 0);
    }

    /// What it costs is counted, and a long block costs a small part of what a
    /// program may.
    #[test]
    fn a_long_block_costs_little() {
        super::most_cost();
        assert_eq!(program(With::Nothing).last_step(), 1);
        let short = super::most_cost();
        assert_eq!(program(With::Long).last_step(), 1);
        let long = super::most_cost();
        assert!(short > 0 && short < long && long < super::WORK / 16, "{short} {long}");
    }

    /// Where there is more to look through than a program may take, the
    /// program is left as it was, and that is told.
    #[test]
    fn too_much_to_look_through_leaves_the_program() {
        use crate::emit::switched;
        let old = program(With::Chains);
        let name = [0x5a; 24];
        // With all it may take the pass ends, and tells nothing.
        let mut whole = old.clone();
        super::most_cost();
        switched::begin();
        assert!(whole.last_step() >= 1);
        switched::made(&name);
        let cost = super::most_cost();
        assert_eq!(switched::given_up(&name), 0);
        assert_eq!(check::ssa(&whole), Ok(()));
        assert_eq!(first_difference(&old, &whole), None);
        // The chains compared link by link are most of it: with half, it runs out
        // among them.
        assert!(cost > 64 * super::PAIR * u64::from(CHAINS * CHAINS), "{cost}");
        let mut new = old.clone();
        super::WORK_HERE.set(Some(cost / 2));
        switched::begin();
        let carried = new.last_step();
        super::WORK_HERE.set(None);
        switched::made(&name);
        assert_eq!(carried, 0);
        assert_eq!(switched::given_up(&name), switched::LAST_STEP);
        assert_eq!(switched::of(&name), 0);
        assert!(new.write() == old.write());
    }

    /// And what was carried before it ran out is taken back: with one unit less
    /// than the whole pass takes, the program is as it was; with enough, the
    /// logarithm is carried.
    #[test]
    fn what_was_carried_is_taken_back() {
        let old = program(With::Nothing);
        super::most_cost();
        assert_eq!(old.clone().last_step(), 1);
        let whole = super::most_cost();
        let mut new = old.clone();
        super::WORK_HERE.set(Some(whole - 1));
        let carried = new.last_step();
        super::WORK_HERE.set(Some(whole + 1));
        let enough = old.clone().last_step();
        super::WORK_HERE.set(None);
        assert_eq!((carried, enough), (0, 1));
        assert!(new.write() == old.write());
    }
}
