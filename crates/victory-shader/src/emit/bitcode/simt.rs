//! Mac, tests only: a module run by a whole thread group, the lanes of a wave
//! in step as a GPU runs them. For the forms that change which lane does what
//! (`super::pairs`, the halves' hand-overs), whose question is what the group
//! stores, not what one lane does ([`super::opt::check`] asks that).
//!
//! - A wave runs one block at a time for the lanes that are in it. A branch
//!   its lanes disagree on is run one side after the other, and they meet
//!   again at the block every way passes (the immediate post-dominator).
//! - Waves run one after another up to a group barrier, which every lane of
//!   the group must reach; in both orders ([`Ran`]), since a program must not
//!   depend on it. Two waves that touch one dword of group memory between two
//!   barriers, one of them writing another value, are an error.
//! - Wave operations, group memory, raw buffers, counters, integer arithmetic
//!   and bit counts are exact, and so is an `FMad` that comes to the same bits
//!   fused or not. Every other call (a sample, a sine) gives a mix
//!   of its arguments: the same for the same arguments, whoever asks.
//!
//! What a run gives is every store and atomic with its operands, sorted.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use super::opt::check::fnv;
use super::opt::{Effect, effect};
use super::{Bin, Cast, Const, Module, Op, Rmw, Term, TypeDef, V, for_each_operand, pred, successors};

/// The blocks one wave runs before the program counts as one that hangs.
const MAX_BLOCKS: u32 = 200_000;

/// A store or an atomic: its name and its operands.
pub(crate) type Event = (String, Vec<u64>);

/// What a module's group did, its waves run first to last and last to first.
#[derive(Clone, Debug)]
pub(crate) struct Ran {
    pub forward: Result<Vec<Event>, String>,
    pub backward: Result<Vec<Event>, String>,
    /// Group barriers written, and those one wave went through.
    pub barriers: usize,
    pub met: usize,
    /// The declared thread group and wave size.
    pub threads: [u32; 3],
    pub wave: u32,
}

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// What a raw buffer not written holds at these bytes, whichever it is ([`set_words`]).
    static WORDS: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    /// The first row of every constant buffer ([`set_row`]).
    static ROW: Cell<Option<[u32; 4]>> = const { Cell::new(None) };
    static KEPT: RefCell<Vec<((usize, u64), Ran)>> = const { RefCell::new(Vec::new()) };
}

/// Asks [`Shader::finish`](crate::emit::shader) on this thread to run the
/// compute programs it writes, or not.
pub(crate) fn arm(on: bool) {
    ARMED.set(on);
    KEPT.with(|k| k.borrow_mut().clear());
    WORDS.with(|w| w.borrow_mut().clear());
    ROW.set(None);
}

/// Until the next [`arm`]: the dwords (byte, value) every raw buffer holds,
/// for programs that ask of what a buffer says (else a mix of its place).
pub(crate) fn set_words(words: &[(u64, u64)]) {
    WORDS.with(|w| w.borrow_mut().extend(words.iter().copied()));
}

/// Until the next [`arm`]: the first row of every constant buffer (a mesh
/// program's user data; else a mix of its place).
pub(crate) fn set_row(row: [u32; 4]) {
    ROW.set(Some(row));
}

pub(crate) fn armed() -> bool {
    ARMED.get()
}

/// Keeps `ran` for the module written as `bitcode`.
pub(crate) fn keep(ran: Ran, bitcode: &[u8]) {
    KEPT.with(|k| k.borrow_mut().push(((bitcode.len(), fnv(bitcode)), ran)));
}

/// The run of the module in container `dxil`, if it was written since [`arm`].
pub(crate) fn take(dxil: &[u8]) -> Option<Ran> {
    let at = dxil.windows(4).position(|w| w == b"BC\xC0\xDE")?;
    KEPT.with(|k| {
        k.borrow().iter().rev().find(|((len, hash), _)| dxil.get(at..at + len).is_some_and(|b| fnv(b) == *hash)).map(|x| x.1.clone())
    })
}

pub(crate) fn run(m: &Module, threads: [u32; 3], wave: u32) -> Ran {
    let mut met = 0;
    let forward = Group::new(m, threads, wave).run(false, &mut met);
    let backward = Group::new(m, threads, wave).run(true, &mut met);
    let barriers = m.written_calls("dx.op.barrier");
    Ran { forward, backward, barriers, met, threads, wave }
}

/// A value of one lane: a number, or a structure of four.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Val {
    One(u64),
    Four([u64; 4]),
}

fn mix(words: &[u64]) -> u64 {
    let mut h = 0x6A09_E667_F3BC_C908u64;
    for &w in words {
        h ^= w;
        h = h.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = h;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        h = z ^ (z >> 31);
    }
    h
}

fn mask(w: u32) -> u64 {
    if w >= 64 { u64::MAX } else { (1 << w) - 1 }
}

fn signed(w: u32, x: u64) -> i64 {
    let s = 64 - w.min(64);
    ((x << s) as i64) >> s
}

/// Where the lanes of `lanes` go on: at `block`, until `until`.
#[derive(Clone, Copy, Debug)]
struct Frame {
    block: usize,
    until: usize,
    lanes: u64,
}

struct Wave {
    index: u32,
    stack: Vec<Frame>,
    /// The next instruction of the running block (a barrier stops in one);
    /// none: the block is to be entered.
    at: Option<usize>,
    /// Per lane and instruction.
    vals: Vec<Vec<Option<Val>>>,
    /// Per lane: the blocks it came through since the last that did more
    /// than branch on.
    path: Vec<Vec<usize>>,
    blocks: u32,
}

/// Group memory's use of one dword since the last barrier.
#[derive(Default)]
struct Touched {
    readers: Vec<u32>,
    writers: Vec<u32>,
    atomics: Vec<u32>,
}

struct Group<'m> {
    m: &'m Module,
    threads: [u32; 3],
    wave: u32,
    ipdom: Vec<usize>,
    live: Vec<bool>,
    /// Group memory, by address.
    local: HashMap<u64, u64>,
    touched: HashMap<u64, Touched>,
    /// Raw buffers and counters, by handle and address.
    memory: HashMap<(u64, u64), u64>,
    events: Vec<Event>,
}

const NONE: usize = usize::MAX;

impl<'m> Group<'m> {
    fn new(m: &'m Module, threads: [u32; 3], wave: u32) -> Self {
        let n = m.blocks.len();
        // Post-dominators, by the sets they are (the programs are small).
        let succ: Vec<Vec<usize>> = m.blocks.iter().map(|b| successors(b.term).to_vec()).collect();
        let words = n.div_ceil(64).max(1);
        let mut post = vec![vec![u64::MAX; words]; n];
        let only = |b: usize| {
            let mut s = vec![0u64; words];
            s[b / 64] |= 1 << (b % 64);
            s
        };
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..n).rev() {
                let mut new = if succ[b].is_empty() { vec![0; words] } else { vec![u64::MAX; words] };
                for &s in &succ[b] {
                    for (x, y) in new.iter_mut().zip(&post[s]) {
                        *x &= y;
                    }
                }
                for (x, y) in new.iter_mut().zip(only(b)) {
                    *x |= y;
                }
                if new != post[b] {
                    post[b] = new;
                    changed = true;
                }
            }
        }
        let has = |b: usize, p: usize| post[b][p / 64] >> (p % 64) & 1 != 0;
        // The nearest: the one every other of them post-dominates.
        let ipdom = (0..n)
            .map(|b| {
                let all: Vec<usize> = (0..n).filter(|&p| p != b && has(b, p)).collect();
                all.iter().copied().find(|&p| all.iter().all(|&q| has(p, q))).unwrap_or(NONE)
            })
            .collect();
        Group {
            m,
            threads,
            wave,
            ipdom,
            live: m.live(),
            local: HashMap::new(),
            touched: HashMap::new(),
            memory: HashMap::new(),
            events: Vec::new(),
        }
    }

    fn run(mut self, backward: bool, met: &mut usize) -> Result<Vec<Event>, String> {
        let all: u32 = self.threads.iter().product();
        let mut waves: Vec<Wave> = (0..all.div_ceil(self.wave))
            .map(|w| {
                let lanes = (all - w * self.wave).min(self.wave);
                Wave {
                    index: w,
                    stack: vec![Frame { block: 0, until: NONE, lanes: mask(lanes) }],
                    at: None,
                    vals: vec![vec![None; self.m.insts.len()]; lanes as usize],
                    path: vec![Vec::new(); lanes as usize],
                    blocks: 0,
                }
            })
            .collect();
        if backward {
            waves.reverse();
        }
        *met = 0;
        loop {
            let mut stopped = Vec::new();
            for w in &mut waves {
                stopped.push(self.wave(w)?);
            }
            let first = stopped[0];
            if stopped.iter().any(|&s| s != first) {
                return Err(format!("the waves of the group are not at one barrier: {stopped:?}"));
            }
            if first.is_none() {
                self.events.sort();
                return Ok(self.events);
            }
            *met += 1;
            self.touched.clear();
        }
    }

    /// Runs `w` to its next group barrier (that instruction), or to its end.
    fn wave(&mut self, w: &mut Wave) -> Result<Option<u32>, String> {
        let m = self.m;
        while let Some(&frame) = w.stack.last() {
            if frame.lanes == 0 {
                w.stack.pop();
                continue;
            }
            let here: Vec<usize> = (0..64).filter(|l| frame.lanes >> l & 1 != 0).collect();
            let b = frame.block;
            let blk = &m.blocks[b];
            let start = match w.at.take() {
                Some(k) => k,
                None => {
                    w.blocks += 1;
                    if w.blocks > MAX_BLOCKS {
                        return Err("a wave that does not end".into());
                    }
                    self.joins(w, b, &here)?;
                    0
                }
            };
            for (k, &i) in blk.body.iter().enumerate().skip(start) {
                if !self.live[i as usize] {
                    continue;
                }
                if self.waits(i) {
                    let whole = w.stack.iter().fold(0, |x, f| x | f.lanes);
                    if frame.lanes != whole || w.stack.len() != 1 && w.stack[..w.stack.len() - 1].iter().any(|f| f.lanes & !frame.lanes != 0) {
                        return Err(format!("block {b}: a group barrier only some lanes of a wave reach"));
                    }
                    if frame.lanes.count_ones() as usize != w.vals.len() {
                        return Err(format!("block {b}: a group barrier after some lanes have left"));
                    }
                    w.at = Some(k + 1);
                    return Ok(Some(i));
                }
                self.inst(w, i, &here).map_err(|e| format!("block {b}, %{i}: {e}"))?;
            }
            // How each lane leaves.
            let on = blk.phis.is_empty() && matches!(blk.term, Some(Term::Br(_)));
            for &l in &here {
                if !on {
                    w.path[l].clear();
                }
                w.path[l].push(b);
            }
            match blk.term {
                None => return Err(format!("block {b} does not end")),
                Some(Term::Ret) => {
                    for f in &mut w.stack {
                        f.lanes &= !frame.lanes;
                    }
                }
                Some(Term::Br(t)) => Self::go(w, t),
                Some(Term::CondBr(c, t, f)) => {
                    let mut yes = 0u64;
                    for &l in &here {
                        if self.one(w, l, c)? & 1 != 0 {
                            yes |= 1 << l;
                        }
                    }
                    let no = frame.lanes & !yes;
                    if no == 0 {
                        Self::go(w, t);
                    } else if yes == 0 {
                        Self::go(w, f);
                    } else {
                        let j = self.ipdom[b];
                        let top = w.stack.last_mut().expect("the frame");
                        top.block = j;
                        if j == top.until {
                            w.stack.pop();
                        }
                        for (to, lanes) in [(f, no), (t, yes)] {
                            if to != j {
                                w.stack.push(Frame { block: to, until: j, lanes });
                            }
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    fn go(w: &mut Wave, to: usize) {
        let top = w.stack.last_mut().expect("a frame");
        if to == top.until {
            w.stack.pop();
        } else {
            top.block = to;
        }
    }

    fn joins(&self, w: &mut Wave, b: usize, here: &[usize]) -> Result<(), String> {
        for &l in here {
            let mut new = Vec::new();
            for &p in self.m.blocks[b].phis.iter().filter(|&&p| self.live[p as usize]) {
                let Op::Phi(inc) = &self.m.insts[p as usize].op else {
                    return Err(format!("%{p} is no join"));
                };
                let from = w.path[l].iter().rev().find_map(|&q| inc.iter().find(|x| x.1 == q));
                let &(v, _) = from.ok_or_else(|| format!("join %{p} of block {b}: no value from {:?}", w.path[l]))?;
                new.push((p, self.val(w, l, v).map_err(|e| format!("join %{p} of block {b}: {e}"))?));
            }
            for (p, x) in new {
                w.vals[l][p as usize] = Some(x);
            }
        }
        Ok(())
    }

    fn waits(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.m.insts[i as usize].op else { return false };
        self.m.funcs[*f as usize].name == "dx.op.barrier" && self.m.int_value(args[1]).is_none_or(|k| k & 1 != 0)
    }

    fn constant(&self, c: u32) -> Val {
        let (ty, k) = &self.m.consts[c as usize];
        match k {
            Const::Int(x) => Val::One(match self.m.types[ty.0 as usize] {
                TypeDef::Int(b) => *x as u64 & mask(b),
                _ => *x as u64,
            }),
            Const::Float(b) => Val::One(u64::from(*b)),
            Const::Undef => Val::One(0),
            Const::Aggregate(f) => {
                let words: Vec<u64> = f.iter().map(|&f| match self.constant(f) {
                    Val::One(x) => x,
                    Val::Four(x) => mix(&x),
                }).collect();
                Val::One(mix(&words))
            }
        }
    }

    fn val(&self, w: &Wave, lane: usize, v: V) -> Result<Val, String> {
        match v {
            V::Inst(i) => w.vals[lane][i as usize].ok_or_else(|| format!("lane {lane} reads %{i} before it ran")),
            V::Const(c) => Ok(self.constant(c)),
            V::Global(g) => Ok(Val::One((u64::from(g) + 1) << 32)),
            V::Func(f) => Ok(Val::One(u64::from(f))),
        }
    }

    fn one(&self, w: &Wave, lane: usize, v: V) -> Result<u64, String> {
        match self.val(w, lane, v)? {
            Val::One(x) => Ok(x),
            Val::Four(_) => Err("a structure where a number belongs".into()),
        }
    }

    /// Runs instruction `i` in the lanes `here`.
    fn inst(&mut self, w: &mut Wave, i: u32, here: &[usize]) -> Result<(), String> {
        let m = self.m;
        let inst = &m.insts[i as usize];
        let int = |ty: super::Ty| match m.types[ty.0 as usize] {
            TypeDef::Int(b) => Some(b),
            _ => None,
        };
        if let Op::Call(f, args) = &inst.op {
            let func = &m.funcs[*f as usize];
            let name = func.name.strip_prefix("dx.op.").unwrap_or(&func.name).to_owned();
            let out = self.call(w, i, &name, args, here, effect(func))?;
            for (&l, x) in here.iter().zip(out) {
                let x = match (x, &m.types[inst.ty.0 as usize]) {
                    (Val::One(x), TypeDef::Int(b)) => Val::One(x & mask(*b)),
                    (Val::One(x), TypeDef::Float) => Val::One(x & 0xFFFF_FFFF),
                    (x, _) => x,
                };
                w.vals[l][i as usize] = Some(x);
            }
            return Ok(());
        }
        for &l in here {
            let mut args = Vec::new();
            let mut err = None;
            for_each_operand(&inst.op, |v| match self.val(w, l, v) {
                Ok(x) => args.push(x),
                Err(e) => err = err.take().or(Some(e)),
            });
            if let Some(e) = err {
                return Err(e);
            }
            let n = |k: usize| match args[k] {
                Val::One(x) => x,
                Val::Four(x) => mix(&x),
            };
            let r = match &inst.op {
                Op::Bin(op, ..) => {
                    let (x, y) = (n(0), n(1));
                    Val::One(match int(inst.ty) {
                        Some(b) => {
                            let r = match op {
                                Bin::Add => x.wrapping_add(y),
                                Bin::Sub => x.wrapping_sub(y),
                                Bin::Mul => x.wrapping_mul(y),
                                Bin::UDiv => x.checked_div(y).unwrap_or(0),
                                Bin::SDiv | Bin::DivArcp => signed(b, x).checked_div(signed(b, y)).unwrap_or(0) as u64,
                                Bin::URem => x.checked_rem(y).unwrap_or(0),
                                Bin::Shl => if y < u64::from(b) { x << y } else { 0 },
                                Bin::LShr => if y < u64::from(b) { x >> y } else { 0 },
                                Bin::AShr => (signed(b, x) >> y.min(u64::from(b) - 1)) as u64,
                                Bin::And => x & y,
                                Bin::Or => x | y,
                                Bin::Xor => x ^ y,
                            };
                            r & mask(b)
                        }
                        None => {
                            let (x, y) = (f32::from_bits(x as u32), f32::from_bits(y as u32));
                            let r = match op {
                                Bin::Add => x + y,
                                Bin::Sub => x - y,
                                Bin::Mul => x * y,
                                Bin::SDiv | Bin::DivArcp => x / y,
                                _ => x % y,
                            };
                            u64::from(if r.is_nan() { 0x7FC0_0000 } else { r.to_bits() })
                        }
                    })
                }
                Op::Cmp(p, a, _) => {
                    let (x, y) = (n(0), n(1));
                    let holds = match int(m.type_of(*a)) {
                        Some(b) => {
                            let (sx, sy) = (signed(b, x), signed(b, y));
                            match *p {
                                pred::EQ => x == y,
                                pred::NE => x != y,
                                pred::IUGT => x > y,
                                pred::IUGE => x >= y,
                                pred::IULT => x < y,
                                pred::IULE => x <= y,
                                pred::SGT => sx > sy,
                                pred::SGE => sx >= sy,
                                pred::SLT => sx < sy,
                                _ => sx <= sy,
                            }
                        }
                        None => {
                            let (x, y) = (f32::from_bits(x as u32), f32::from_bits(y as u32));
                            if x.is_nan() || y.is_nan() {
                                p & 8 != 0
                            } else {
                                p & 1 != 0 && x == y || p & 2 != 0 && x > y || p & 4 != 0 && x < y
                            }
                        }
                    };
                    Val::One(u64::from(holds))
                }
                Op::Select(..) => args[if n(0) & 1 != 0 { 1 } else { 2 }],
                Op::Cast(op, x) => {
                    let from = m.type_of(*x);
                    let x = n(0);
                    let f = f32::from_bits(x as u32);
                    let r = match op {
                        Cast::Trunc | Cast::ZExt | Cast::Bitcast => x,
                        Cast::FpExt => u64::from(crate::emit::f16_host_tests::widen(x as u16).to_bits()),
                        Cast::FpTrunc => u64::from(crate::emit::f16_host_tests::exact_narrow16(x as u32, false)),
                        Cast::SExt => signed(int(from).unwrap_or(64), x) as u64,
                        Cast::FpToUi => f as u64,
                        Cast::FpToSi => f as i64 as u64,
                        Cast::UiToFp => u64::from((x as f32).to_bits()),
                        Cast::SiToFp => u64::from((signed(int(from).unwrap_or(64), x) as f32).to_bits()),
                    };
                    Val::One(r & int(inst.ty).map_or(0xFFFF_FFFF, mask))
                }
                Op::Extract(_, k) => match args[0] {
                    Val::Four(x) => Val::One(x.get(*k as usize).copied().unwrap_or(0)),
                    Val::One(x) => Val::One(mix(&[5, x, u64::from(*k)]) & int(inst.ty).map_or(0xFFFF_FFFF, mask)),
                },
                Op::Gep(..) => Val::One(n(0).wrapping_add(n(args.len() - 1))),
                Op::Load(p) => {
                    let at = n(0);
                    Val::One(match self.table(*p, at) {
                        Some(x) => x,
                        None => {
                            self.touch(at, w.index, 0, None)?;
                            self.local.get(&at).copied().unwrap_or_else(|| mix(&[7, at]) & 0xFFFF_FFFF)
                        }
                    })
                }
                Op::Store(..) => {
                    let (at, x) = (n(0), n(1));
                    self.touch(at, w.index, 1, Some(x))?;
                    self.local.insert(at, x);
                    Val::One(0)
                }
                Op::AtomicRmw(op, ..) => {
                    let (at, x) = (n(0), n(1));
                    self.touch(at, w.index, 2, None)?;
                    let old = self.local.get(&at).copied().unwrap_or(0);
                    self.local.insert(at, rmw(*op, old, x));
                    Val::One(old)
                }
                Op::CmpXchg(..) => {
                    let at = n(0);
                    self.touch(at, w.index, 2, None)?;
                    let old = self.local.get(&at).copied().unwrap_or(0);
                    if old == n(1) {
                        self.local.insert(at, n(2));
                    }
                    Val::Four([old, u64::from(old == n(1)), 0, 0])
                }
                Op::Phi(_) => return Err("a join in a block's body".into()),
                Op::Call(..) => unreachable!(),
            };
            w.vals[l][i as usize] = Some(r);
        }
        Ok(())
    }

    /// The dword of a constant table at `at`, if `p` is a place in one.
    fn table(&self, p: V, at: u64) -> Option<u64> {
        let V::Inst(i) = p else { return None };
        let Op::Gep(_, V::Global(g), _) = &self.m.insts[i as usize].op else { return None };
        let init = self.m.globals[*g as usize].init?;
        let Const::Aggregate(f) = &self.m.consts[init as usize].1 else { return None };
        let k = (at & 0xFFFF_FFFF) as usize;
        match self.constant(*f.get(k)?) {
            Val::One(x) => Some(x),
            Val::Four(_) => None,
        }
    }

    /// Wave `wave` reads (`how` 0), writes (1, `x`) or runs an atomic (2) on
    /// the dword of group memory at `at`: an error where another wave's
    /// access since the last barrier leaves the outcome to chance.
    fn touch(&mut self, at: u64, wave: u32, how: u8, x: Option<u64>) -> Result<(), String> {
        let same = x.is_some() && self.local.get(&at).copied() == x;
        let t = self.touched.entry(at).or_default();
        let other = |l: &[u32]| l.iter().any(|&w| w != wave);
        let race = match how {
            0 => other(&t.writers) || other(&t.atomics),
            1 => other(&t.readers) || other(&t.atomics) || other(&t.writers) && !same,
            _ => other(&t.readers) || other(&t.writers),
        };
        if race {
            return Err(format!("two waves at group memory {at:#x} with no barrier between"));
        }
        match how {
            0 => t.readers.push(wave),
            1 => t.writers.push(wave),
            _ => t.atomics.push(wave),
        }
        Ok(())
    }

    /// A call in the lanes `here`: a value for each.
    fn call(&mut self, w: &mut Wave, i: u32, name: &str, args: &[V], here: &[usize], what: Effect) -> Result<Vec<Val>, String> {
        let arg = |g: &Self, l: usize, k: usize| g.one(w, l, args[k]);
        let flat = |l: usize| w.index * self.wave + l as u32;
        let split = |f: u32, c: u64| u64::from(match c {
            0 => f % self.threads[0],
            1 => f / self.threads[0] % self.threads[1],
            _ => f / (self.threads[0] * self.threads[1]),
        });
        let base = name.split('.').next().unwrap_or(name);
        // Which numbers a wave's operation is on: floats by their bits.
        let float = name.ends_with(".f32");
        let all = |g: &Self, k: usize| here.iter().map(|&l| arg(g, l, k)).collect::<Result<Vec<u64>, String>>();
        let same = |x: Val| vec![x; here.len()];
        let reduce = |xs: &[u64], op: u64, unsigned: bool| -> Result<u64, String> {
            let mut it = xs.iter().copied();
            let first = it.next().unwrap_or(0);
            Ok(match (op, float) {
                (0, false) => it.fold(first, |a, b| a.wrapping_add(b)) & 0xFFFF_FFFF,
                (0, true) => u64::from(it.fold(f32::from_bits(first as u32), |a, b| a + f32::from_bits(b as u32)).to_bits()),
                (2 | 3, _) => it.fold(first, |a, b| {
                    let less = if float {
                        f32::from_bits(b as u32) < f32::from_bits(a as u32)
                    } else if unsigned {
                        b < a
                    } else {
                        signed(32, b) < signed(32, a)
                    };
                    let more = a != b && !less;
                    if if op == 2 { less } else { more } { b } else { a }
                }),
                _ => return Err(format!("a wave operation {op} the run does not know")),
            })
        };
        Ok(match base {
            "waveGetLaneIndex" => here.iter().map(|&l| Val::One(l as u64)).collect(),
            "waveGetLaneCount" => same(Val::One(self.wave.into())),
            "waveIsFirstLane" => here.iter().map(|&l| Val::One(u64::from(l == here[0]))).collect(),
            "waveAnyTrue" => same(Val::One(u64::from(all(self, 1)?.iter().any(|x| x & 1 != 0)))),
            "waveAllTrue" => same(Val::One(u64::from(all(self, 1)?.iter().all(|x| x & 1 != 0)))),
            "waveActiveBallot" => {
                let bits = here.iter().zip(all(self, 1)?).fold(0u64, |b, (&l, x)| b | (x & 1) << l);
                same(Val::Four([bits & 0xFFFF_FFFF, bits >> 32, 0, 0]))
            }
            "waveAllBitCount" => same(Val::One(all(self, 1)?.iter().map(|x| x & 1).sum())),
            "waveReadLaneFirst" => same(self.val(w, here[0], args[1])?),
            "waveReadLaneAt" => {
                let lanes = all(self, 2)?;
                let mut out = Vec::new();
                for (&l, at) in here.iter().zip(lanes) {
                    // (a lane that is not there: a value nothing may use)
                    let there = here.contains(&(at as usize));
                    out.push(if there { self.val(w, at as usize, args[1])? } else { Val::One(mix(&[11, l as u64, i.into()]) & 0xFFFF_FFFF) });
                }
                out
            }
            "waveActiveOp" => {
                let (op, sign) = (arg(self, here[0], 2)?, arg(self, here[0], 3)?);
                same(Val::One(reduce(&all(self, 1)?, op, sign == 1)?))
            }
            "waveActiveBit" => {
                let xs = all(self, 1)?;
                let op = arg(self, here[0], 2)?;
                same(Val::One(match op {
                    0 => xs.iter().fold(u64::MAX, |a, b| a & b),
                    1 => xs.iter().fold(0, |a, b| a | b),
                    _ => xs.iter().fold(0, |a, b| a ^ b),
                }))
            }
            "wavePrefixOp" => {
                let xs = all(self, 1)?;
                let op = arg(self, here[0], 2)?;
                if op != 0 {
                    return Err("a prefix that is no sum".into());
                }
                (0..xs.len()).map(|n| Ok(Val::One(if n == 0 { 0 } else { reduce(&xs[..n], 0, true)? }))).collect::<Result<_, String>>()?
            }
            "quadReadLaneAt" => {
                let lanes = all(self, 2)?;
                let mut out = Vec::new();
                for (&l, at) in here.iter().zip(lanes) {
                    let at = (l & !3) + (at & 3) as usize;
                    out.push(if here.contains(&at) { self.val(w, at, args[1])? } else { Val::One(mix(&[12, l as u64])) });
                }
                out
            }
            _ if base.starts_with("wave") || base.starts_with("quad") => return Err(format!("{name}: not known to the run")),
            "flattenedThreadIdInGroup" => here.iter().map(|&l| Val::One(flat(l).into())).collect(),
            "threadIdInGroup" => {
                let c = arg(self, here[0], 1)?;
                here.iter().map(|&l| Val::One(split(flat(l), c))).collect()
            }
            "groupId" => same(Val::One(2 + arg(self, here[0], 1)?)),
            "barrier" => same(Val::One(0)), // (a fence: nobody waits)
            "binary" if matches!(arg(self, here[0], 0)?, 35..=40) => {
                let op = arg(self, here[0], 0)?;
                here.iter().zip(all(self, 1)?.into_iter().zip(all(self, 2)?)).map(|(_, (a, b))| {
                    let two = [a, b];
                    let least = matches!(op, 36 | 38 | 40);
                    reduce(&two, if least { 2 } else { 3 }, op >= 39).map(Val::One)
                }).collect::<Result<_, _>>()?
            }
            "unaryBits" | "unary" if name.ends_with(".i32") && matches!(arg(self, here[0], 0)?, 30..=34) => {
                let op = arg(self, here[0], 0)?;
                all(self, 1)?.into_iter().map(|x| {
                    let x = x as u32;
                    let none = |z: u32, w: u32| if w == 0 { u32::MAX } else { z };
                    Val::One(u64::from(match op {
                        30 => x.reverse_bits(),
                        31 => x.count_ones(),
                        32 => none(x.trailing_zeros(), x),
                        33 => none(x.leading_zeros(), x),
                        _ => none((if x >> 31 != 0 { !x } else { x }).leading_zeros(), if x >> 31 != 0 { !x } else { x }),
                    }))
                }).collect()
            }
            "rawBufferLoad" => {
                let mut out = Vec::new();
                for &l in here {
                    let (h, at) = (arg(self, l, 1)?, arg(self, l, 2)?);
                    let word = |k: u64| {
                        let at = at + 4 * k;
                        let said = || WORDS.with(|w| w.borrow().get(&at).copied());
                        self.memory.get(&(h, at)).copied().or_else(said).unwrap_or_else(|| mix(&[13, h, at]) & 0x3FFF_FFFF)
                    };
                    out.push(Val::Four([word(0), word(1), word(2), word(3)]));
                }
                out
            }
            "cbufferLoadLegacy" => {
                let mut out = Vec::new();
                for &l in here {
                    let (h, row) = (arg(self, l, 1)?, arg(self, l, 2)?);
                    let said = ROW.get().filter(|_| row == 0);
                    let word = |k: u64| said.map_or_else(|| mix(&[14, h, row, k]) & 0x3FFF_FFFF, |r| u64::from(r[k as usize]));
                    out.push(Val::Four([word(0), word(1), word(2), word(3)]));
                }
                out
            }
            "atomicBinOp" => {
                let mut out = Vec::new();
                for &l in here {
                    let words: Vec<u64> = (0..args.len()).map(|k| arg(self, l, k)).collect::<Result<_, _>>()?;
                    let key = (words[1], mix(&words[3..6]));
                    let old = self.memory.get(&key).copied().unwrap_or(0);
                    let op = [Rmw::Add, Rmw::And, Rmw::Or, Rmw::Xor].get(words[2] as usize).copied().ok_or("an atomic the run does not know")?;
                    self.memory.insert(key, rmw(op, old, words[6]));
                    self.events.push((name.to_owned(), words));
                    out.push(Val::One(old));
                }
                out
            }
            _ => {
                let mut out = Vec::new();
                for &l in here {
                    let words: Vec<u64> = (0..args.len())
                        .map(|k| self.val(w, l, args[k]).map(|x| match x {
                            Val::One(x) => x,
                            Val::Four(x) => mix(&x),
                        }))
                        .collect::<Result<_, _>>()?;
                    let mut all = vec![15, fnv(name.as_bytes())];
                    all.extend(&words);
                    let exact = (name == "tertiary.f32" && words[0] == 46).then(|| fmad(words[1], words[2], words[3])).flatten();
                    out.push(Val::One(exact.unwrap_or_else(|| mix(&all))));
                    if what == Effect::Writes {
                        if base == "rawBufferStore" {
                            for k in 0..4 {
                                if words[8] >> k & 1 != 0 {
                                    self.memory.insert((words[1], words[2] + 4 * k), words[4 + k as usize] & 0xFFFF_FFFF);
                                }
                            }
                        }
                        self.events.push((name.to_owned(), words));
                    }
                }
                out
            }
        })
    }
}

/// An `FMad` of floats by their bits, where a host that fuses it and one that
/// does not come to the same (a whole number's conversion, `v_cvt_f32_u32`).
fn fmad(a: u64, b: u64, c: u64) -> Option<u64> {
    let [a, b, c] = [a, b, c].map(|x| f32::from_bits(x as u32));
    let (fused, apart) = (a.mul_add(b, c), a * b + c);
    if fused.is_nan() && apart.is_nan() {
        return Some(0x7FC0_0000);
    }
    (fused.to_bits() == apart.to_bits()).then_some(u64::from(fused.to_bits()))
}

fn rmw(op: Rmw, old: u64, x: u64) -> u64 {
    match op {
        Rmw::Add => old.wrapping_add(x) & 0xFFFF_FFFF,
        Rmw::And => old & x,
        Rmw::Or => old | x,
        Rmw::Xor => old ^ x,
        Rmw::Xchg => x,
        Rmw::Sub => old.wrapping_sub(x) & 0xFFFF_FFFF,
        Rmw::UMax => old.max(x),
        Rmw::UMin => old.min(x),
        Rmw::Max => if signed(32, old) > signed(32, x) { old } else { x },
        Rmw::Min => if signed(32, old) < signed(32, x) { old } else { x },
    }
}
