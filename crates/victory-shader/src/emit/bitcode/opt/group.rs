//! Mac, tests only: a whole thread group run by a small interpreter, for the
//! passes that change where a group waits ([`super::meet`]). [`super::check`]
//! runs one thread, to which a barrier is an effect like any other.
//!
//! The group's threads are the lanes of host waves of 32, flat thread ids in
//! order. A wave runs one block at a time, for its lanes that are furthest
//! behind (a loop before what follows it), as a GPU does whose lanes meet
//! again where their ways join. Wave operations see the lanes in the block.
//! A wave stops at a barrier; when each of them has, they all go on.
//! Group-shared memory is kept exactly, so a wave that did not wait reads
//! what is not there yet: the waves run in turn, first to last or
//! last to first ([`Group::run`]'s `back`), and the two orders show both.
//! What reads of the title's memory give depends on their operands alone, or
//! ([`Group::apart`]) at some places on the wave that reads, too: as if
//! something wrote there between the two halves' reads, which [`super::same`]
//! takes not to happen in what a program can only read.
//!
//! What a thread did is the list of its effects outside group-shared memory.
//! A barrier only some lanes of a wave reach, or one wave and not another,
//! is a fault: on the GPU it may never end.

use std::collections::{HashMap, HashSet};

use super::super::{Module, Op, Term, Ty, TypeDef, V, for_each_operand, successors};
use super::Effect;
use super::check::{Event, constant, fit, hash, name_word, pure, small};

/// Lanes of a host wave.
const WAVE: usize = 32;

/// Blocks a wave runs before the group is stopped.
const MAX_BLOCKS: u32 = 6000;

/// [`MAX_BLOCKS`], or what a tool gives instead (`CAPTURE_SCAN_BLOCKS`) for
/// programs that seldom end within it.
fn most_blocks() -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("CAPTURE_SCAN_BLOCKS").map_or(MAX_BLOCKS, |n| n.parse().expect("CAPTURE_SCAN_BLOCKS")))
}

/// What a group did.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Did {
    /// The effects of each thread, in order.
    pub threads: Vec<Vec<Event>>,
    /// Of [`Group::marking`]: the bits each thread set in a buffer without
    /// reading what was there, which are not among its effects.
    pub marks: Vec<std::collections::BTreeSet<Vec<u64>>>,
    /// Why the group could not go on.
    pub fault: Option<String>,
    /// Stopped at [`MAX_BLOCKS`].
    pub cut: bool,
    /// Barriers the group met at.
    pub met: u32,
    /// How often its lanes ran the block [`From::body`], together.
    pub bodies: u32,
    /// Numbers its lanes read of memory, and how many of those were not 0.
    pub read: (u64, u64),
    /// What each instruction of [`KEPT`] gave each thread, in order.
    pub values: std::collections::BTreeMap<(u32, usize), Vec<u64>>,
}

impl Did {
    /// Whether what it read was not all alike nothing: where it was, that two
    /// forms do the same says little.
    pub fn saw(&self) -> bool {
        self.read.0 == 0 || self.read.1 * 10 >= self.read.0
    }
}

const NOWHERE: usize = usize::MAX;

thread_local! {
    /// Texture reads are among what a thread does, in order, with where they
    /// read: for a pass that leaves them all. What it makes wrong is then told
    /// where it is asked with, though little of it may come to a store.
    pub(super) static WATCHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// And what these instructions give, for a pass that leaves them their
    /// numbers and what they stand for ([`Did::values`]).
    pub(super) static KEPT: std::cell::RefCell<HashSet<u32>> = std::cell::RefCell::new(HashSet::new());
}

struct Wave {
    /// The block each lane runs next, and the one it came from; [`NOWHERE`]
    /// for one that ended.
    at: Vec<usize>,
    from: Vec<usize>,
    /// The blocks a lane has run since the last that did more than branch on.
    path: Vec<Vec<usize>>,
    /// Where the wave waits: the block, the place after the barrier.
    waits: Option<(usize, usize)>,
    blocks: u32,
}

pub(super) struct Group<'a> {
    m: &'a Module,
    seed: u64,
    size: [u32; 3],
    effects: Vec<Effect>,
    /// What runs in each block.
    body: Vec<Vec<u32>>,
    live: Vec<bool>,
    order: Vec<usize>,
    /// Per thread: each instruction's value, and whether it has one.
    vals: Vec<Vec<Option<u64>>>,
    shared: HashMap<u64, u64>,
    /// Of how many places of the title's memory one gives each wave a value
    /// of its own (0: none does).
    apart: u64,
    /// A pixel program: its lanes have inputs of their own.
    pixel: bool,
    /// Blocks a wave runs before the group is stopped.
    most: u32,
    from: Option<&'a From>,
    did: Did,
    /// Bits set are kept apart ([`Did::marks`]).
    marking: bool,
    /// Whether a value is read by anything.
    read: Vec<bool>,
    kept: HashSet<u32>,
}

/// Where a run begins that is about a loop over lamps ([`super::own_lamps`]),
/// which made-up inputs seldom lead to: before the loop, each lane with lamps
/// of its own and the wave with those of all its lanes. What the program made
/// before is made up, the same in every lane.
pub(super) struct From {
    pub block: usize,
    /// The loop's blocks, and what of each round goes on to the next: a lane
    /// that leaves tells it as an effect, since made-up inputs may not
    /// bring it to one of the program's own.
    pub around: HashSet<usize>,
    pub sums: Vec<V>,
    /// What a lane does for a lamp begins there.
    pub body: usize,
    pub mine: V,
    pub all: V,
    /// About no loop, but a block made-up inputs do not lead to ([`From::at`]):
    /// what was made before differs by lanes, by fours or by waves, and the
    /// run ends where the group's threads would meet.
    pub plain: bool,
}

impl From {
    pub(super) fn at(block: usize) -> Self {
        let none = V::Const(u32::MAX);
        Self { block, around: HashSet::new(), sums: Vec::new(), body: NOWHERE, mine: none, all: none, plain: true }
    }
}

/// Whether `dx.op.<short>` reads the title's memory through a view (not a
/// constant buffer, which nothing writes while a program runs).
fn views_memory(short: &str) -> bool {
    let kind = short.split('.').next().unwrap_or(short);
    matches!(kind, "rawBufferLoad" | "bufferLoad" | "textureLoad") || kind.starts_with("sample") || kind.starts_with("textureGather")
}

impl<'a> Group<'a> {
    pub(super) fn run(m: &'a Module, seed: u64, size: [u32; 3], back: bool) -> Did {
        Self::apart(m, seed, size, back, 0)
    }

    /// [`Group::run`] where one in `apart` places of the title's memory gives
    /// each wave another value.
    pub(super) fn apart(m: &'a Module, seed: u64, size: [u32; 3], back: bool, apart: u64) -> Did {
        Self::go(m, seed, size, back, apart, false, most_blocks(), None, None)
    }

    /// [`Group::run`] for [`super::judge`]: of a pixel program, too, whose lanes
    /// have inputs of their own, for up to `most` blocks a wave, and
    /// not from the program's beginning if `from` says so.
    pub(super) fn judged(m: &'a Module, seed: u64, size: [u32; 3], back: bool, pixel: bool, most: u32, from: Option<&'a From>) -> Did {
        Self::go(m, seed, size, back, 0, pixel, most, from, None)
    }

    /// [`Group::judged`] of a compute program from its beginning, with the bits
    /// it only sets kept apart ([`Did::marks`]); with `turned`, of lanes that
    /// part the others go first.
    pub(super) fn marking(m: &'a Module, seed: u64, size: [u32; 3], back: bool, turned: bool, most: u32) -> Did {
        Self::go(m, seed, size, back, 0, false, most, None, Some(turned))
    }

    #[allow(clippy::too_many_arguments)]
    fn go(m: &'a Module, seed: u64, size: [u32; 3], back: bool, apart: u64, pixel: bool, most: u32, from: Option<&'a From>, marking: Option<bool>) -> Did {
        let threads = size.iter().product::<u32>() as usize;
        let live = m.live();
        let mut read = vec![false; m.insts.len()];
        for (_, inst) in m.insts.iter().enumerate().filter(|(i, _)| live[*i]) {
            for_each_operand(&inst.op, |v| {
                if let V::Inst(j) = v {
                    read[j as usize] = true;
                }
            });
        }
        let mut g = Group {
            m,
            seed,
            size,
            effects: m.effects(),
            body: (m.blocks.iter()).map(|b| b.body.iter().copied().filter(|i| live[*i as usize]).collect()).collect(),
            order: order(m, marking == Some(true)),
            live,
            vals: vec![vec![None; m.insts.len()]; threads],
            shared: HashMap::new(),
            apart,
            pixel,
            most,
            from,
            did: Did { threads: vec![Vec::new(); threads], marks: vec![Default::default(); threads], ..Did::default() },
            marking: marking.is_some(),
            read,
            kept: KEPT.with_borrow(Clone::clone),
        };
        if let Some(&From { mine: V::Inst(mine), all: V::Inst(all), .. }) = from {
            for wave in 0..threads.div_ceil(WAVE) {
                let lanes = wave * WAVE..threads.min((wave + 1) * WAVE);
                let mut sum = 0;
                for t in lanes.clone() {
                    // Any lamps, few, or one; alone or alike by fours.
                    let one = |n: u64| hash(seed, &[16, n, (t / [1, 4][(seed >> 2 & 1) as usize]) as u64]) & 0xFFFF_FFFF;
                    let lamps = match seed % 3 {
                        0 => one(0),
                        1 => one(0) & one(1) & one(2),
                        _ => 1 << (one(0) & 31),
                    };
                    g.vals[t][mine as usize] = Some(lamps);
                    sum |= lamps;
                }
                for t in lanes {
                    g.vals[t][all as usize] = Some(if sum == 0 { 1 } else { sum });
                }
            }
        }
        let begin = from.map_or(0, |f| f.block);
        let mut waves: Vec<Wave> = (0..threads.div_ceil(WAVE))
            .map(|w| {
                let n = WAVE.min(threads - w * WAVE);
                Wave { at: vec![begin; n], from: vec![NOWHERE; n], path: vec![Vec::new(); n], waits: None, blocks: 0 }
            })
            .collect();
        loop {
            for k in 0..waves.len() {
                let w = if back { waves.len() - 1 - k } else { k };
                if let Err(why) = g.wave(w, &mut waves[w]) {
                    g.did.fault = Some(why);
                    return g.did;
                }
                if g.did.cut {
                    return g.did;
                }
            }
            let Some(first) = waves.iter().find_map(|w| w.waits) else {
                return g.did;
            };
            if let Some(w) = waves.iter().position(|w| w.waits != Some(first)) {
                g.did.fault = Some(format!("wave {w} is at {:?}, another waits at {first:?}", waves[w].waits));
                return g.did;
            }
            g.did.met += 1;
        }
    }

    fn value(&self, t: usize, v: V) -> Result<u64, String> {
        match v {
            V::Inst(i) => match self.vals[t][i as usize] {
                Some(x) => Ok(x),
                None if self.from.is_some() => {
                    let who = if self.from.is_some_and(|f| f.plain) { (t / [1, 4, WAVE][(self.seed & 15) as usize % 3]) as u64 } else { 0 };
                    Ok(self.made(self.m.insts[i as usize].ty, small(self.seed, hash(self.seed, &[15, u64::from(i), who]))))
                }
                None => Err(format!("%{i} read before it ran")),
            },
            V::Const(c) => Ok(constant(self.m, c, self.seed)),
            V::Global(g) => Ok(hash(self.seed, &[1, u64::from(g)])),
            V::Func(f) => Ok(hash(self.seed, &[2, u64::from(f)])),
        }
    }

    /// Runs wave `w` until it waits or ends.
    fn wave(&mut self, w: usize, wave: &mut Wave) -> Result<(), String> {
        let m = self.m;
        let first = w * WAVE;
        loop {
            // Where to go on: after the barrier, or at the block furthest behind.
            let (b, start) = match wave.waits.take() {
                Some(at) => at,
                None => {
                    let Some(&b) = wave.at.iter().filter(|b| **b != NOWHERE).min_by_key(|b| self.order[**b]) else {
                        return Ok(());
                    };
                    wave.blocks += 1;
                    if wave.blocks > self.most {
                        self.did.cut = true;
                        return Ok(());
                    }
                    let lanes: Vec<usize> = (0..wave.at.len()).filter(|l| wave.at[*l] == b).collect();
                    if self.from.is_some_and(|f| f.body == b) {
                        self.did.bodies += lanes.len() as u32;
                    }
                    for l in lanes {
                        self.joins(first + l, b, wave.from[l], &wave.path[l])?;
                    }
                    (b, 0)
                }
            };
            let lanes: Vec<usize> = (0..wave.at.len()).filter(|l| wave.at[*l] == b).collect();
            for k in start..self.body[b].len() {
                let i = self.body[b][k];
                if self.barrier(i) {
                    if self.from.is_some_and(|f| f.plain) {
                        self.did.cut = true;
                        return Ok(());
                    }
                    if lanes.len() != wave.at.len() {
                        return Err(format!("{} of {} lanes at the barrier %{i} of block {b}", lanes.len(), wave.at.len()));
                    }
                    wave.waits = Some((b, k + 1));
                    return Ok(());
                }
                self.step(first, &lanes, i)?;
            }
            let blk = &m.blocks[b];
            let on = blk.phis.is_empty() && matches!(blk.term, Some(Term::Br(_)));
            for &l in &lanes {
                let to = match blk.term {
                    None => return Err(format!("block {b} has no terminator")),
                    Some(Term::Ret) => {
                        self.did.threads[first + l].push(("ret".into(), Vec::new()));
                        NOWHERE
                    }
                    Some(Term::Br(t)) => t,
                    Some(Term::CondBr(c, t, f)) => {
                        if self.value(first + l, c)? & 1 != 0 { t } else { f }
                    }
                };
                if let Some(from) = self.from
                    && from.around.contains(&b)
                    && !from.around.contains(&to)
                {
                    let sums = from.sums.iter().map(|&v| self.value(first + l, v)).collect::<Result<_, _>>()?;
                    self.did.threads[first + l].push(("the loop's sums".into(), sums));
                }
                if !on {
                    wave.path[l].clear();
                }
                wave.path[l].push(b);
                wave.from[l] = b;
                wave.at[l] = to;
            }
        }
    }

    fn joins(&mut self, t: usize, b: usize, from: usize, path: &[usize]) -> Result<(), String> {
        let m = self.m;
        let mut joined = Vec::new();
        for &p in &m.blocks[b].phis {
            let Op::Phi(incoming) = &m.insts[p as usize].op else {
                return Err(format!("%{p} among the joins is no join"));
            };
            let live = self.live[p as usize];
            let found = path.iter().rev().find_map(|&q| incoming.iter().find(|x| x.1 == q));
            let x = match found {
                Some(&(v, _)) => self.value(t, v),
                // (Where the run begins: made up.)
                None if self.from.is_some() && path.is_empty() => self.value(t, V::Inst(p)),
                None => Err(format!("join %{p} has no value from block {from}")),
            };
            match x {
                Ok(x) => joined.push((p, Some(x))),
                Err(_) if !live => joined.push((p, None)),
                Err(e) => return Err(e),
            }
        }
        for (p, x) in joined {
            if let Some(x) = x
                && self.kept.contains(&p)
            {
                self.did.values.entry((p, t)).or_default().push(x);
            }
            if !self.given(p) {
                self.vals[t][p as usize] = x;
            }
        }
        Ok(())
    }

    /// Whether instruction `i` is a barrier the group's threads meet at.
    fn barrier(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.m.insts[i as usize].op else {
            return false;
        };
        self.m.funcs[*f as usize].name == "dx.op.barrier"
            && args.get(1).and_then(|&a| self.m.int_value(a)).is_some_and(|mode| mode & 1 != 0)
    }

    /// Runs instruction `i` in the lanes `lanes` of the wave of thread `first`.
    fn step(&mut self, first: usize, lanes: &[usize], i: u32) -> Result<(), String> {
        let m = self.m;
        let inst = &m.insts[i as usize];
        let mut ops: Vec<V> = Vec::new();
        for_each_operand(&inst.op, |v| ops.push(v));
        let mut args = vec![Vec::with_capacity(ops.len()); lanes.len()];
        for (a, &l) in args.iter_mut().zip(lanes) {
            for &v in &ops {
                a.push(self.value(first + l, v)?);
            }
        }
        let (seed, ty) = (self.seed, inst.ty);
        let fresh = |p: u64| hash(seed, &[7, p]);
        let mut out: Vec<u64> = Vec::with_capacity(lanes.len());
        match &inst.op {
            Op::Extract(V::Inst(j), n) if self.called(*j) == Some("dx.op.waveActiveBallot") => {
                out.extend(args.iter().map(|a| if *n == 0 { a[0] & 0xFFFF_FFFF } else { 0 }));
            }
            // (Made small there: twice over all would be 0.)
            Op::Extract(of, _) => {
                out.extend(args.iter().map(|a| self.made(ty, pure(m, seed, inst, a))));
                if let V::Inst(j) = of
                    && let Op::Call(f, _) = &m.insts[*j as usize].op
                    && self.effects[*f as usize] == Effect::Reads
                {
                    self.did.read.0 += out.len() as u64;
                    self.did.read.1 += out.iter().filter(|x| **x != 0).count() as u64;
                }
            }
            Op::Bin(..) | Op::Cmp(..) | Op::Select(..) | Op::Cast(..) | Op::Gep(..) => {
                out.extend(args.iter().map(|a| pure(m, seed, inst, a)));
            }
            Op::Load(_) => {
                for a in &args {
                    let x = self.shared.get(&a[0]).copied().unwrap_or_else(|| fresh(a[0]));
                    out.push(fit(m, ty, x));
                }
            }
            Op::Store(..) => {
                for a in &args {
                    self.shared.insert(a[0], a[1]);
                    out.push(0);
                }
            }
            Op::AtomicRmw(op, ..) => {
                for a in &args {
                    let old = self.shared.get(&a[0]).copied().unwrap_or_else(|| fit(m, ty, fresh(a[0])));
                    self.shared.insert(a[0], fit(m, ty, hash(seed, &[8, *op as u64, old, a[1]])));
                    out.push(old);
                }
            }
            Op::CmpXchg(..) => {
                for a in &args {
                    let old = self.shared.get(&a[0]).copied().unwrap_or_else(|| fresh(a[0]) & 0xFFFF_FFFF);
                    if old == a[1] {
                        self.shared.insert(a[0], a[2]);
                    }
                    out.push(hash(seed, &[9, old, u64::from(old == a[1])]));
                }
            }
            Op::Phi(_) => return Err(format!("join %{i} in a block's body")),
            Op::Call(f, _) => {
                let name = &m.funcs[*f as usize].name;
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                match self.effects[*f as usize] {
                    Effect::Lanes => out = self.lanes(short, lanes, &args)?,
                    Effect::Writes => {
                        for (a, &l) in args.iter().zip(lanes) {
                            // (An "or" of a buffer's dword, 2, that nothing reads.)
                            if self.marking && short == "atomicBinOp.i32" && a[2] == 2 && !self.read[i as usize] {
                                self.did.marks[first + l].insert(a.clone());
                                out.push(0);
                                continue;
                            }
                            let did = &mut self.did.threads[first + l];
                            did.push((name.clone(), a.clone()));
                            let n = did.len() as u64;
                            let mut w = vec![11, name_word(name), n, (first + l) as u64];
                            w.extend(a);
                            out.push(fit(m, ty, small(seed, hash(seed, &w))));
                        }
                    }
                    e => {
                        let watched = WATCHED.get() && e == Effect::Reads && ["sample", "textureLoad", "textureGather"].iter().any(|k| short.starts_with(k));
                        for (a, &l) in args.iter().zip(lanes) {
                            if watched {
                                self.did.threads[first + l].push((name.clone(), a.clone()));
                            }
                            let t = (first + l) as u32;
                            let [x, y, _] = self.size;
                            let id = |c: u64| match c {
                                0 => t % x,
                                1 => t / x % y,
                                _ => t / x / y,
                            };
                            let bits = a.get(1).copied().unwrap_or(0) as u32;
                            let r = match short {
                                "flattenedThreadIdInGroup.i32" => u64::from(t),
                                "threadIdInGroup.i32" => u64::from(id(a[1])),
                                "groupId.i32" => hash(seed, &[12, a[1]]) >> 58,
                                "threadId.i32" => {
                                    let n = u64::from(self.size[(a[1] as usize).min(2)]);
                                    (hash(seed, &[12, a[1]]) >> 58) * n + u64::from(id(a[1]))
                                }
                                "unaryBits.i32" if a[0] == 31 => u64::from(bits.count_ones()),
                                "unaryBits.i32" if a[0] == 32 => u64::from(if bits == 0 { u32::MAX } else { bits.trailing_zeros() }),
                                _ => {
                                    let mut w = vec![10, name_word(name)];
                                    w.extend(a);
                                    // (A handle is the same whether marked as each lane's own or not.)
                                    if short == "createHandleFromHeap" {
                                        w.truncate(5);
                                    }
                                    let own = ["loadInput", "evaluate", "attributeAtVertex", "isHelperLane", "sampleIndex", "coverage", "primitiveID"];
                                    if self.pixel && own.iter().any(|n| short.starts_with(n)) {
                                        // By lanes, by fours, or alike in the whole wave.
                                        w.push(u64::from(t) / [1, 4, 32][(seed % 3) as usize]);
                                    }
                                    let mut x = hash(seed, &w);
                                    if self.apart != 0 && views_memory(short) && (x >> 8) % self.apart == 0 {
                                        x = hash(seed, &[14, x, (first / WAVE) as u64]);
                                    }
                                    if e == Effect::Reads { small(seed, x) } else { x }
                                }
                            };
                            out.push(self.made(ty, r));
                        }
                    }
                }
            }
        }
        for (x, &l) in out.into_iter().zip(lanes) {
            if self.kept.contains(&i) {
                self.did.values.entry((i, first + l)).or_default().push(x);
            }
            if !self.given(i) {
                self.vals[first + l][i as usize] = Some(x);
            }
        }
        Ok(())
    }

    /// A made-up value of type `ty`. In a run that begins before a loop a
    /// float is a number between -2 and 2: of any bits, many are no numbers
    /// or too large to be summed, and all that follows is the same whatever the
    /// loop did.
    fn made(&self, ty: Ty, x: u64) -> u64 {
        let x = fit(self.m, ty, x);
        if self.from.is_none() || !matches!(self.m.types[ty.0 as usize], TypeDef::Float) {
            return x;
        }
        // (Of a run about one place some are 0, or half of them: a way may be for
        // an angle of nothing alone.)
        if self.from.is_some_and(|f| f.plain) && hash(self.seed, &[20, x]) % [8, 2][(self.seed >> 4 & 1) as usize] == 0 {
            return 0;
        }
        u64::from(((hash(self.seed, &[18, x]) & 0xFF_FFFF) as f32 / 4_194_304.0 - 2.0).to_bits())
    }

    /// Whether the run was given the value of `i` for good.
    fn given(&self, i: u32) -> bool {
        self.from.is_some_and(|f| f.mine == V::Inst(i) || f.all == V::Inst(i))
    }

    fn called(&self, i: u32) -> Option<&str> {
        match &self.m.insts[i as usize].op {
            Op::Call(f, _) => Some(&self.m.funcs[*f as usize].name),
            _ => None,
        }
    }

    /// Wave operation `name` in `lanes` for the operands `args` of each.
    fn lanes(&self, name: &str, lanes: &[usize], args: &[Vec<u64>]) -> Result<Vec<u64>, String> {
        let float = name.ends_with(".f32");
        let join = |op: u64, signed: bool, x: u64, y: u64| -> u64 {
            let (a, b) = (x as u32, y as u32);
            u64::from(if float {
                let (a, b) = (f32::from_bits(a), f32::from_bits(b));
                match op {
                    0 => a + b,
                    1 => a * b,
                    2 => a.min(b),
                    _ => a.max(b),
                }
                .to_bits()
            } else {
                match (op, signed) {
                    (0, _) => a.wrapping_add(b),
                    (1, _) => a.wrapping_mul(b),
                    (2, true) => (a as i32).min(b as i32) as u32,
                    (2, false) => a.min(b),
                    (_, true) => (a as i32).max(b as i32) as u32,
                    (_, false) => a.max(b),
                }
            })
        };
        let all = |x: u64| vec![x; lanes.len()];
        let of = |l: u64| lanes.iter().position(|x| *x as u64 == l);
        Ok(match name.split('.').next().unwrap_or(name) {
            "waveGetLaneIndex" => lanes.iter().map(|l| *l as u64).collect(),
            "waveGetLaneCount" => all(WAVE as u64),
            "waveIsFirstLane" => (0..lanes.len()).map(|k| u64::from(k == 0)).collect(),
            "waveReadLaneFirst" => all(args[0][1]),
            "waveReadLaneAt" => {
                let read = |a: &Vec<u64>| of(a[2]).map_or_else(|| hash(self.seed, &[13, a[2]]) & 0xFFFF_FFFF, |k| args[k][1]);
                args.iter().map(read).collect()
            }
            // A lane of its quad: a number of its own if that one is not here.
            "quadReadLaneAt" | "quadOp" => {
                let quad = name.starts_with("quadOp");
                let ask = |(a, l): (&Vec<u64>, &usize)| {
                    let at = if quad { *l as u64 ^ [1, 2, 3][(a[2] % 3) as usize] } else { *l as u64 & !3 | a[2] & 3 };
                    of(at).map_or_else(|| hash(self.seed, &[17, at]) & 0xFFFF_FFFF, |k| args[k][1])
                };
                args.iter().zip(lanes).map(ask).collect()
            }
            "waveActiveBallot" => {
                all(lanes.iter().zip(args).filter(|(_, a)| a[1] & 1 != 0).fold(0, |w, (l, _)| w | 1 << l))
            }
            "waveAnyTrue" => all(u64::from(args.iter().any(|a| a[1] & 1 != 0))),
            "waveAllTrue" => all(u64::from(args.iter().all(|a| a[1] & 1 != 0))),
            "waveActiveAllEqual" => all(u64::from(args.iter().all(|a| a[1] == args[0][1]))),
            "waveActiveOp" => {
                let (op, signed) = (args[0][2], args[0][3] == 0);
                all(args[1..].iter().fold(args[0][1], |x, a| join(op, signed, x, a[1])))
            }
            "waveActiveBit" => {
                let op = args[0][2];
                all(args[1..].iter().fold(args[0][1], |x, a| match op {
                    0 => x & a[1],
                    1 => x | a[1],
                    _ => x ^ a[1],
                }))
            }
            "wavePrefixOp" => {
                let (op, signed) = (args[0][2], args[0][3] == 0);
                if op != 0 {
                    return Err(format!("{name} of operation {op}"));
                }
                let mut sum = 0;
                let mut out = Vec::new();
                for a in args {
                    out.push(sum);
                    sum = join(op, signed, sum, a[1]);
                }
                out
            }
            _ => return Err(format!("{name} is not known here")),
        })
    }
}

/// A place for each block such that every block of a loop comes before what
/// follows the loop, and else a block before those it leads to.
/// With `turned`, of a branch's two ways the other comes first.
fn order(m: &Module, turned: bool) -> Vec<usize> {
    let n = m.blocks.len();
    let mut place = vec![NOWHERE; n];
    let mut next = 0;
    // Regions still to place, the last first: their blocks, and the block they are entered at.
    // (An edge from a block nothing reaches is no way into a loop.)
    let reached = m.reached();
    let mut work: Vec<(Vec<usize>, usize)> = vec![((0..n).filter(|b| reached[*b]).collect(), 0)];
    while let Some((blocks, entry)) = work.pop() {
        if blocks.len() == 1 {
            place[blocks[0]] = next;
            next += 1;
            continue;
        }
        let inside: std::collections::HashSet<usize> = blocks.iter().copied().collect();
        // Tarjan, without the edges back to the entry; components come out last first.
        let (mut num, mut low) = (HashMap::new(), HashMap::new());
        let (mut open, mut comps): (Vec<usize>, Vec<Vec<usize>>) = (Vec::new(), Vec::new());
        let mut done: std::collections::HashSet<usize> = Default::default();
        let mut calls: Vec<(usize, usize)> = vec![(entry, 0)];
        num.insert(entry, 0usize);
        low.insert(entry, 0usize);
        open.push(entry);
        while let Some(&(b, k)) = calls.last() {
            let to = successors(m.blocks[b].term);
            if let Some(&s) = to.get(if turned { to.len().wrapping_sub(k + 1) } else { k }) {
                calls.last_mut().expect("the block").1 += 1;
                if s == entry || !inside.contains(&s) {
                    continue;
                }
                match num.get(&s) {
                    None => {
                        let c = num.len();
                        num.insert(s, c);
                        low.insert(s, c);
                        open.push(s);
                        calls.push((s, 0));
                    }
                    Some(&c) if !done.contains(&s) => {
                        let l = low[&b].min(c);
                        low.insert(b, l);
                    }
                    Some(_) => {}
                }
                continue;
            }
            calls.pop();
            if let Some(&(p, _)) = calls.last() {
                let l = low[&p].min(low[&b]);
                low.insert(p, l);
            }
            if low[&b] == num[&b] {
                let mut comp = Vec::new();
                while let Some(x) = open.pop() {
                    done.insert(x);
                    comp.push(x);
                    if x == b {
                        break;
                    }
                }
                comps.push(comp);
            }
        }
        // `comps` holds the last component first: pushed in that order, the first is placed first.
        for comp in comps {
            // Entered at the block an edge from outside leads to.
            let set: std::collections::HashSet<usize> = comp.iter().copied().collect();
            let into = |x: &usize| blocks.iter().any(|p| !set.contains(p) && successors(m.blocks[*p].term).contains(x));
            let head = comp.iter().copied().find(|x| *x == entry || into(x)).unwrap_or(comp[0]);
            work.push((comp, head));
        }
    }
    place
}

/// The two runs compared: `None` where each thread did the same.
pub(super) fn differs(want: &Did, got: &Did) -> Option<String> {
    if want.fault.is_some() {
        // A program that could not run before cannot be judged.
        return None;
    }
    if let Some(why) = &got.fault {
        return Some(format!("fault: {why}"));
    }
    let cut = want.cut || got.cut;
    for (t, (a, b)) in want.threads.iter().zip(&got.threads).enumerate() {
        let n = if cut { a.len().min(b.len()) } else { a.len().max(b.len()) };
        if let Some(k) = (0..n).find(|k| a.get(*k) != b.get(*k)) {
            return Some(format!("thread {t}, effect {k} of {}/{}: {:?} became {:?}", a.len(), b.len(), a.get(k), b.get(k)));
        }
    }
    // (One that went behind a branch itself is made fewer times: then each of
    // those is one of the old, in their order. Whether a lane should have made
    // it shows in the choice that reads it.)
    for ((i, t), b) in &got.values {
        let a = want.values.get(&(*i, *t)).map_or(&[][..], Vec::as_slice);
        let mut rest = a.iter();
        if let Some(x) = b.iter().find(|x| !rest.any(|y| y == *x))
            && !(cut && b.len() > a.len())
        {
            return Some(format!("thread {t}, %{i}: {x:#x} is none of what it was ({} and {} times)", a.len(), b.len()));
        }
    }
    None
}
