//! `Options::number_chains` (mac, `VICTORY_NUMBER_CHAINS=1`): a number compared
//! with one constant after another is looked up in a table.
//!
//! The console's compiler makes a chain of a `switch`: "is it 1? is it 2? ...",
//! a branch after each, every hit giving a register a constant and going to one
//! and the same place. The light tiles' programs have such chains of 25 (a
//! material's number, one for the wave, to the bits of what it needs). Neither
//! the translation nor Apple's converter makes anything else of it: a wave
//! goes down the chain as far as its number.
//!
//! What is taken: at least [`MIN_LINKS`] blocks in a row, each going to the next
//! on a miss and with no other way in, that do nothing but compare the same
//! 32-bit integer with a constant; the hits, through empty blocks or none, all
//! go to one block; the numbers lie within [`SPAN`] of the least; and what a
//! hit brings to each join there is a 32-bit constant, or the same value for
//! every hit. Then one test (is the number in the span, and its bit set in a
//! constant) goes to a block that reads the joins' values from a constant
//! table, or to where the last miss went. A number that hit nothing goes where
//! it went.
//!
//! The same values for every number. The table is read only where the number is
//! one of its own, so never past its end.

use super::{Bin, Module, Op, Term, Ty, TypeDef, V, for_each_operand, opt::map_operands, pred, successors};

/// The fewest comparisons worth a table.
pub(crate) const MIN_LINKS: usize = 8;
/// The numbers a table may span: the bits of the test's constant.
const SPAN: u32 = 32;

/// One comparison of a chain.
#[derive(Clone, Copy)]
struct Link {
    block: usize,
    /// The comparison, whether it holds on a hit, and what it compares.
    compare: u32,
    equal: bool,
    number: V,
    with: u32,
    /// Where a hit and a miss go.
    hit: usize,
    miss: usize,
}

struct Chain {
    links: Vec<Link>,
    /// Where every hit ends.
    join: usize,
    /// The block a link's hit comes to `join` from.
    from: Vec<usize>,
}

impl Module {
    /// Looks the chains of comparisons up in tables. How many it took.
    pub(crate) fn tabulate_number_chains(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let mut taken = 0;
        let live = self.live();
        let reached = self.reached();
        let mut ways_in = vec![0u32; self.blocks.len()];
        for b in (0..self.blocks.len()).filter(|&b| reached[b]) {
            for &s in successors(self.blocks[b].term).iter() {
                ways_in[s] += 1;
            }
        }
        // A chain's first block is one no link misses to.
        let links: Vec<Option<Link>> = (0..reached.len()).map(|b| if reached[b] { self.link(b) } else { None }).collect();
        let mut follows = vec![false; links.len()];
        for link in links.iter().flatten() {
            let next = link.miss;
            follows[next] |= ways_in[next] == 1
                && links[next].is_some_and(|n| n.number == link.number)
                && self.only_compares(next, links[next].expect("a link").compare, &live);
        }
        for first in (0..links.len()).filter(|&b| links[b].is_some() && !follows[b]) {
            let mut chain = Vec::new();
            let mut at = first;
            while let Some(link) = links[at] {
                chain.push(link);
                at = link.miss;
                if !follows[at] {
                    break;
                }
            }
            if let Some(chain) = self.chain(chain, &live, &ways_in)
                && self.tabulate(&chain, &live)
            {
                taken += 1;
            }
        }
        taken
    }

    /// Block `b`'s branch as a comparison of an integer with a constant.
    fn link(&self, b: usize) -> Option<Link> {
        let Some(Term::CondBr(V::Inst(compare), t, f)) = self.blocks[b].term else { return None };
        let Op::Cmp(p, x, y) = self.insts[compare as usize].op else { return None };
        let equal = match p {
            pred::EQ => true,
            pred::NE => false,
            _ => return None,
        };
        let (number, with) = match (self.int_value(x), self.int_value(y)) {
            (Some(k), None) => (y, k),
            (None, Some(k)) => (x, k),
            _ => return None,
        };
        let (hit, miss) = if equal { (t, f) } else { (f, t) };
        let whole = self.types[self.type_of(number).0 as usize] == TypeDef::Int(32);
        (whole && hit != miss).then_some(Link { block: b, compare, equal, number, with: with as u32, hit, miss })
    }

    /// Whether block `b` is `compare` and nothing else that is written.
    fn only_compares(&self, b: usize, compare: u32, live: &[bool]) -> bool {
        let block = &self.blocks[b];
        let mut written = block.phis.iter().chain(&block.body).filter(|&&i| live[i as usize]);
        written.next() == Some(&compare) && written.next().is_none()
    }

    /// The longest start of `links` whose hits all go to one block.
    fn chain(&self, mut links: Vec<Link>, live: &[bool], ways_in: &[u32]) -> Option<Chain> {
        let end = |link: &Link| {
            let hit = &self.blocks[link.hit];
            match hit.term {
                // Nothing but the way to the join.
                Some(Term::Br(join)) if ways_in[link.hit] == 1 && hit.phis.iter().chain(&hit.body).all(|&i| !live[i as usize]) => (join, link.hit),
                _ => (link.hit, link.block),
            }
        };
        let ends: Vec<(usize, usize)> = links.iter().map(end).collect();
        let join = ends.first()?.0;
        links.truncate(ends.iter().take_while(|e| e.0 == join).count());
        let least = links.iter().map(|l| l.with).min()?;
        let most = links.iter().map(|l| l.with).max()?;
        let last = links.last()?.miss;
        // (The join as the last miss's own target would have two values of
        // the one block; the first block again would be a loop.)
        let plain = links.len() >= MIN_LINKS && most - least < SPAN && last != join && links.iter().all(|l| l.block != join && l.block != last);
        let from = ends[..links.len()].iter().map(|e| e.1).collect();
        plain.then_some(Chain { links, join, from })
    }

    /// Puts the table in `chain`'s place, or leaves everything as it is.
    fn tabulate(&mut self, chain: &Chain, live: &[bool]) -> bool {
        let Chain { links, join, from } = chain;
        let (first, last) = (links[0], links[links.len() - 1]);
        let i32t = self.int(32);
        // What each hit brings to each join: one value, or constants.
        // (`Unread`: the join is not written.)
        enum Brought {
            Unread(Ty),
            One(V),
            Numbers(Vec<u32>),
        }
        let mut brought = Vec::new();
        for &p in &self.blocks[*join].phis {
            if !live[p as usize] {
                brought.push(Brought::Unread(self.insts[p as usize].ty));
                continue;
            }
            let Op::Phi(incoming) = &self.insts[p as usize].op else { return false };
            let values: Option<Vec<V>> = from.iter().map(|f| incoming.iter().find(|x| x.1 == *f).map(|x| x.0)).collect();
            let Some(values) = values else { return false };
            if values.iter().all(|v| *v == values[0]) {
                brought.push(Brought::One(values[0]));
                continue;
            }
            let numbers: Option<Vec<u32>> = values.iter().map(|&v| self.int_value(v).map(|k| k as u32)).collect();
            match numbers {
                Some(numbers) if self.insts[p as usize].ty == i32t => brought.push(Brought::Numbers(numbers)),
                _ => return false,
            }
        }

        // The test, where the first comparison was made.
        let head = first.block;
        let least = links.iter().map(|l| l.with).min().expect("a link");
        let mut known = 0u32;
        // (The first comparison with a number is the one that decides.)
        let mut decides = [None; SPAN as usize];
        for (n, link) in links.iter().enumerate() {
            let at = (link.with - least) as usize;
            known |= 1 << at;
            decides[at].get_or_insert(n);
        }
        let constant = self.i32(least);
        let index = if least == 0 { first.number } else { self.bin(head, Bin::Sub, first.number, constant) };
        let (span, low, one, zero, bits) = (self.i32(SPAN), self.i32(SPAN - 1), self.i32(1), self.i32(0), self.i32(known));
        let within = self.cmp(head, pred::IULT, index, span);
        let shift = self.bin(head, Bin::And, index, low);
        let bit = self.bin(head, Bin::LShr, bits, shift);
        let bit = self.bin(head, Bin::And, bit, one);
        let set = self.cmp(head, pred::NE, bit, zero);
        let ours = self.bin(head, Bin::And, within, set);

        // The table's block.
        let table = self.new_block();
        let length = 32 - known.leading_zeros();
        let mut values = Vec::new();
        for b in brought {
            values.push(match b {
                Brought::Unread(ty) => self.undef(ty),
                Brought::One(v) => v,
                Brought::Numbers(numbers) => {
                    let elements: Vec<V> = (0..length as usize).map(|at| self.i32(decides[at].map_or(0, |n| numbers[n]))).collect();
                    let array = self.array(length, i32t);
                    let init = self.aggregate(array, &elements);
                    let global = self.constant_global(&format!("numbers{}", self.globals.len()), init);
                    let at = self.element(table, global, index);
                    self.load(table, at)
                }
            });
        }
        self.terminate(table, Term::Br(*join));
        self.terminate(head, Term::CondBr(ours, table, last.miss));

        // The joins: one way in for all the hits; and for the last miss, from
        // the head.
        for (n, value) in values.into_iter().enumerate() {
            let p = self.blocks[*join].phis[n];
            if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                incoming.retain(|x| !from.contains(&x.1));
                incoming.push((value, table));
            }
        }
        for n in 0..self.blocks[last.miss].phis.len() {
            let p = self.blocks[last.miss].phis[n];
            if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                incoming.iter_mut().filter(|x| x.1 == last.block).for_each(|x| x.1 = head);
            }
        }

        // The comparisons are known where nothing hit, and made in the head
        // for whoever reads them elsewhere.
        for link in &links[1..] {
            for b in [link.block, link.hit] {
                if b != *join {
                    self.blocks[b].phis.clear();
                    self.blocks[b].body.clear();
                    self.blocks[b].term = Some(Term::Ret);
                }
            }
        }
        if first.hit != *join {
            self.blocks[first.hit].phis.clear();
            self.blocks[first.hit].body.clear();
            self.blocks[first.hit].term = Some(Term::Ret);
        }
        // (What a miss makes of `!=` and of `==`.)
        let missed = [self.bool(true), self.bool(false)];
        let is_miss = |v: V| links.iter().find(|l| v == V::Inst(l.compare)).map(|l| missed[usize::from(l.equal)]);
        // (Its only way in was the last comparison.)
        if self.reached_from(last.miss) == [head] {
            for n in 0..self.blocks[last.miss].body.len() {
                let i = self.blocks[last.miss].body[n];
                map_operands(&mut self.insts[i as usize].op, |v| is_miss(v).unwrap_or(v));
            }
        }
        let mut read = vec![false; self.insts.len()];
        for block in &self.blocks {
            for &i in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(i) = v {
                        read[i as usize] = true;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                read[i as usize] = true;
            }
        }
        let made: Vec<u32> = links[1..].iter().map(|l| l.compare).filter(|&i| read[i as usize]).collect();
        self.blocks[head].body.extend(made);
        true
    }

    /// The reached blocks that branch to `b`.
    fn reached_from(&self, b: usize) -> Vec<usize> {
        let reached = self.reached();
        (0..self.blocks.len()).filter(|&p| reached[p] && successors(self.blocks[p].term).contains(&b)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Const};
    use super::*;

    /// What a hit brings in the light tiles' programs, by number (the chain
    /// asks in this order).
    const HITS: [(u32, u32); 25] = [
        (1, 1), (2, 4), (3, 2), (4, 64), (5, 16), (6, 128), (7, 8), (8, 4096), (9, 512), (10, 16384), (11, 32768), (12, 98304), (28, 262_144),
        (29, 8224), (13, 5), (14, 32769), (15, 98305), (16, 3), (17, 4097), (18, 12), (19, 44), (20, 10), (21, 1058), (22, 1570), (23, 576),
    ];

    /// What to spoil of a chain, or to make another way.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Form {
        Plain,
        /// The hits branch to the join themselves, on `==`.
        Direct,
        /// One hit stores something.
        Works,
        /// One link has another way in.
        Entered,
        /// One hit brings a value that is no constant.
        Computed,
    }

    /// A program of a lane mask, a number and a kept value: the chain where
    /// the lane is on, the last miss's block reading every comparison made
    /// before it, the join and what it stores (a comparison of the chain too,
    /// where `read_after`).
    fn program(hits: &[(u32, u32)], form: Form, read_after: bool) -> Module {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let get = m.func_ty(i32t, vec![i32t]);
        m.ptr(get);
        let input = m.function("dx.op.loadInput.i32", get, Some(Attr::ReadNone), false);
        let put = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(put);
        let store = m.function("dx.op.bufferStore.i32", put, Some(Attr::NoUnwind), false);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let entry = m.new_block();
        let k: Vec<V> = (0..4).map(|n| m.i32(n)).collect();
        let on = m.call(entry, input, vec![k[0]]);
        let number = m.call(entry, input, vec![k[1]]);
        let kept = m.call(entry, input, vec![k[2]]);
        let off = m.cmp(entry, pred::EQ, on, k[0]);
        let (skip, join) = (m.new_block(), m.new_block());
        let blocks: Vec<usize> = hits.iter().map(|_| m.new_block()).collect();
        let tail = m.new_block();
        m.terminate(entry, Term::CondBr(off, skip, blocks[0]));
        if form == Form::Entered {
            let which = m.cmp(skip, pred::EQ, kept, k[1]);
            m.terminate(skip, Term::CondBr(which, blocks[3], join));
        } else {
            m.terminate(skip, Term::Br(join));
        }
        let (mut same, mut flags) = (vec![(kept, skip)], vec![(kept, skip)]);
        let mut compares = Vec::new();
        for (n, &(with, bits)) in hits.iter().enumerate() {
            let (with, mut value) = (m.i32(with), m.i32(bits));
            let next = blocks.get(n + 1).copied().unwrap_or(tail);
            let from = if form == Form::Direct {
                let c = m.cmp(blocks[n], pred::EQ, number, with);
                compares.push((c, true));
                m.terminate(blocks[n], Term::CondBr(c, join, next));
                blocks[n]
            } else {
                let c = m.cmp(blocks[n], pred::NE, with, number);
                compares.push((c, false));
                let hit = m.new_block();
                m.terminate(blocks[n], Term::CondBr(c, next, hit));
                if form == Form::Works && n == 4 {
                    m.call(hit, store, vec![k[3], value]);
                }
                m.terminate(hit, Term::Br(join));
                hit
            };
            if form == Form::Computed && n == 4 {
                value = on;
            }
            same.push((kept, from));
            flags.push((value, from));
        }
        // As the lowering guards what is behind the chain: by every miss.
        let i1 = m.int(1);
        let yes = m.bool(true);
        let four = m.i32(24);
        let mut all = m.cmp(tail, pred::NE, number, four);
        for &(c, equal) in &compares {
            let missed = if equal { m.bin(tail, Bin::Xor, c, yes) } else { c };
            all = m.bin(tail, Bin::And, missed, all);
        }
        let (a, b) = (m.i32(33280), m.i32(32832));
        let rest = m.select(tail, all, a, b);
        m.terminate(tail, Term::Br(join));
        same.push((number, tail));
        flags.push((rest, tail));
        let ways: Vec<usize> = flags.iter().map(|x| x.1).collect();
        // (Nothing reads the last: each hit's own block's number.)
        let (first, second, unread) = (m.phi(join, i32t), m.phi(join, i32t), m.phi(join, i32t));
        m.set_phi(unread, ways.iter().map(|&b| (if b == skip || b == tail { kept } else if b % 2 == 0 { number } else { on }, b)).collect());
        m.set_phi(first, same);
        m.set_phi(second, flags);
        m.call(join, store, vec![k[0], first]);
        m.call(join, store, vec![k[1], second]);
        if read_after {
            // The comparison reaches the join by a register: a phi, as only
            // the tail has made them all.
            let late = m.phi(join, i1);
            let (c, _) = compares[6];
            m.set_phi(late, ways.into_iter().map(|b| (if b == tail { c } else { yes }, b)).collect());
            let shown = m.select(join, late, k[2], k[3]);
            m.call(join, store, vec![k[2], shown]);
        }
        m.terminate(join, Term::Ret);
        m
    }

    /// What `m` stores for `inputs`, and how many branches it chose at. A read
    /// of a table past its end, or of a value not made yet: a panic.
    fn run(m: &Module, inputs: [u32; 3]) -> (Vec<Vec<u64>>, usize) {
        let mut made: Vec<Option<u64>> = vec![None; m.insts.len()];
        let (mut stored, mut chosen) = (Vec::new(), 0);
        let get = |made: &[Option<u64>], v: V| match v {
            V::Inst(i) => made[i as usize].expect("made before it is read"),
            V::Const(c) => match m.consts[c as usize].1 {
                Const::Int(x) if m.types[m.consts[c as usize].0.0 as usize] == TypeDef::Int(1) => x as u64 & 1,
                Const::Int(x) => u64::from(x as u32),
                // (A join nothing reads.)
                Const::Undef => 0,
                _ => panic!("not an integer"),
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
                    let Op::Phi(incoming) = &m.insts[p as usize].op else { panic!("a join") };
                    let mut ways = incoming.iter().filter(|x| x.1 == from);
                    let v = ways.next().expect("a value for the way taken").0;
                    assert!(ways.next().is_none(), "two values for one way");
                    (p, get(&made, v))
                })
                .collect();
            joined.into_iter().for_each(|(p, x)| made[p as usize] = Some(x));
            for &i in &block.body {
                let whole = |x: u64| u64::from(x as u32);
                let one_bit = m.types[m.insts[i as usize].ty.0 as usize] == TypeDef::Int(1);
                made[i as usize] = Some(match &m.insts[i as usize].op {
                    Op::Bin(op, x, y) => {
                        let (x, y) = (get(&made, *x), get(&made, *y));
                        let r = match op {
                            Bin::Sub => whole(x.wrapping_sub(y)),
                            Bin::And => x & y,
                            Bin::Xor => x ^ y,
                            Bin::LShr => {
                                assert!(y < 32, "a shift past the width");
                                x >> y
                            }
                            _ => panic!("no such arithmetic here"),
                        };
                        if one_bit { r & 1 } else { r }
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
                    // An address: the table, and the place in it.
                    Op::Gep(_, V::Global(g), at) => u64::from(*g) << 32 | get(&made, at[1]),
                    Op::Load(at) => {
                        let at = get(&made, *at);
                        let init = m.globals[(at >> 32) as usize].init.expect("a table");
                        let Const::Aggregate(fields) = &m.consts[init as usize].1 else { panic!("a table") };
                        get(&made, V::Const(*fields.get(at as u32 as usize).expect("within the table")))
                    }
                    Op::Call(f, args) => {
                        let args: Vec<u64> = args.iter().map(|&v| get(&made, v)).collect();
                        if m.funcs[*f as usize].name == "dx.op.loadInput.i32" {
                            u64::from(inputs[args[0] as usize])
                        } else {
                            stored.push(args);
                            0
                        }
                    }
                    _ => panic!("no such instruction here"),
                });
            }
            from = b;
            b = match block.term {
                Some(Term::Br(t)) => t,
                Some(Term::CondBr(c, t, f)) => {
                    chosen += 1;
                    if get(&made, c) != 0 { t } else { f }
                }
                _ => return (stored, chosen),
            };
        }
    }

    /// Every number about the tables' ends, and some far from them.
    fn numbers() -> impl Iterator<Item = u32> {
        (0..100).chain([255, 256, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001]).chain((0..70).map(|n| u32::MAX - n))
    }

    fn same_stores(old: &Module, new: &Module, what: &str) {
        for number in numbers() {
            for on in [0, 1] {
                for kept in [0, 1, 77] {
                    let inputs = [on, number, kept];
                    assert_eq!(run(old, inputs).0, run(new, inputs).0, "{what}: {inputs:?}");
                }
            }
        }
    }

    /// The light tiles' chain: every number stores what it did, and the last
    /// of the chain chooses twice (the lane, the test), not 26 times.
    #[test]
    fn a_chain_is_looked_up() {
        for form in [Form::Plain, Form::Direct] {
            for read_after in [false, true] {
                let old = program(&HITS, form, read_after);
                assert_eq!(run(&old, [1, 23, 0]).1, 26);
                let mut m = program(&HITS, form, read_after);
                assert_eq!(m.tabulate_number_chains(), 1, "{form:?}");
                same_stores(&old, &m, &format!("{form:?}, read after: {read_after}"));
                for number in numbers() {
                    assert!(run(&m, [1, number, 0]).1 <= 2);
                }
                assert!(m.write().len() < old.write().len());
                assert_eq!(super::super::opt::check::ssa(&m), Ok(()));
                // Nothing is left to take.
                assert_eq!(m.tabulate_number_chains(), 0);
            }
        }
    }

    /// Numbers that do not start at 0, that wrap below it, one asked for
    /// twice (the first answer holds), and the most a table spans.
    #[test]
    fn a_table_starts_anywhere() {
        let mut twice: Vec<(u32, u32)> = (3..12).map(|n| (n, n * 7)).collect();
        twice.push((5, 1000));
        let sets = [
            twice,
            (0..32).map(|n| (n, !n)).collect(),
            (40..72).rev().map(|n| (n, n << 20)).collect(),
            (0..9).map(|n| (u32::MAX - 3 * n, n + 1)).collect(),
            (0..8).map(|n| (0x7FFF_FFFC + n, n * n)).collect(),
        ];
        for hits in sets {
            for form in [Form::Plain, Form::Direct] {
                let old = program(&hits, form, true);
                let mut m = program(&hits, form, true);
                assert_eq!(m.tabulate_number_chains(), 1, "{hits:?}");
                same_stores(&old, &m, &format!("{hits:?}, {form:?}"));
                assert_eq!(super::super::opt::check::ssa(&m), Ok(()));
                m.write();
            }
        }
    }

    /// What the rule does not know, it leaves byte for byte: too few, numbers
    /// too far apart, and hits or links in the middle that are more than that.
    #[test]
    fn other_chains_are_left() {
        let few: Vec<(u32, u32)> = HITS[..MIN_LINKS - 1].to_vec();
        let far: Vec<(u32, u32)> = (0..9).map(|n| (n * 5, n)).collect();
        // (Entered at its fourth, 7 are left.)
        let short = &HITS[..10];
        for (hits, form) in [(&few[..], Form::Plain), (&far, Form::Plain), (short, Form::Works), (short, Form::Entered), (short, Form::Computed)] {
            let old = program(hits, form, false);
            let mut m = program(hits, form, false);
            assert_eq!(m.tabulate_number_chains(), 0, "{form:?}");
            assert_eq!(m.write(), old.write(), "{form:?}");
        }
    }

    /// The switch, on a console program with such a chain (the GPU test's): a
    /// shorter translation; and on one without: the same, byte for byte.
    #[test]
    fn a_programs_chain_is_taken_with_the_switch_alone() {
        use crate::emit::{Options, test_programs};
        let made = |number_chains, program: fn(Options) -> Result<crate::emit::HostShader, crate::emit::ShaderError>| {
            program(Options { number_chains, ..Options::default() }).expect("translated").dxil
        };
        let [off, on] = [false, true].map(|n| made(n, test_programs::number_chain));
        assert!(on.len() < off.len(), "{} -> {}", off.len(), on.len());
        assert_eq!(made(true, test_programs::read_and_store), made(false, test_programs::read_and_store));
    }
}
