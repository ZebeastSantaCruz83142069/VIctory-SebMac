//! Mac (`Options::lane_pairs`, `VICTORY_LANE_PAIRS`): lane pairs. A module
//! written for waves of 64 lanes, rewritten so that every thread carries two
//! of those lanes, for a host whose waves have 32.
//!
//! From vodka-macos (mathiash98/vodka-macos 1fb9306, GPL-3.0,
//! `crates/larp-shader/src/emit/bitcode/pairs.rs`), where it runs the title's
//! tiled shadow programs on every host of 32-lane waves. Changed here: the
//! host waves of a group of several console waves take their number from the
//! thread's index, as the halves do ([`super::super::lower::halves`]'s
//! relabelling), so there is no group memory and no group barrier at all.
//!
//! A console wave of 64 lanes then is one host wave: host lane `n` holds the
//! console lanes `n` (the thread's first lane, "A") and `n + 32` (its second,
//! "B"). Nothing crosses from one host wave to another, where the two halves
//! of a wave hand each other every wave-wide value through group memory: a
//! ballot is the first lanes' ballot with the second lanes' above it, a
//! reduction is the two reductions combined, a lane read picks the half. A
//! thread group of `g` console threads is declared with `g / 2` host threads.
//!
//! What the module must be: the program as the console runs it, every branch
//! on a lane mask taken by the whole wave (`structure::structure_lockstep`
//! with every branch, `emit::pairs`), so that the only branches a single lane
//! takes are the ones around a guarded instruction (a store under EXEC). The
//! rewrite then is mechanical:
//! - A value is *uniform* when every lane of the wave computes the same:
//!   constants, what is computed from uniform values alone, and the results
//!   of the wave's reductions. Everything else is *varying* and is computed
//!   twice, once per lane of the thread, as is every instruction with an
//!   effect (each lane stores for itself).
//! - A branch on a uniform condition stays: all 64 lanes go the same way. A
//!   branch on a varying condition must close a region with one way in and
//!   one join (the guarded instruction's `if`); the region is run twice in a
//!   row, once under each lane's condition, and the values joined after it
//!   are joined once per lane.
//! - The wave operations are the 64-lane wave's: see [`Pairing::wave_op`].
//!
//! Group memory is carried only for a group of one console wave: the wave's
//! host wave is the whole group. Each lane's accesses are done once per lane
//! of the thread, at the lane's own address, in the order the console's
//! instructions come, and a barrier stays as it is: every thread of the group
//! reaches it together. Refused there: a write to memory other than the
//! group's, a barrier that waits inside a per-lane region, and a per-lane
//! region that reads group memory and writes it in different instructions
//! (the region runs once for each lane, so the first lane's read would come
//! before the second lane's write). In a group of several console waves any
//! group memory and any barrier is refused.
//!
//! Anything else (a wave operation inside a per-lane region, a lane ending
//! the program inside one) is refused with its reason, and the program keeps
//! its other forms.

use std::collections::{HashMap, HashSet};

use super::opt::{DEAD, Effect, effect, map_operands};
use super::{Attr, Bin, Inst, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred, successors};

type Why = &'static str;

// `dx.op` codes.
const BARRIER: i64 = 80;
/// The bit of a barrier's mode that waits for the group's threads.
const WAIT: i64 = 1;
/// The address space of thread-group shared memory.
const GROUP_SPACE: u32 = 3;
const THREAD_ID: i64 = 93;
const THREAD_ID_IN_GROUP: i64 = 95;
const FLAT_THREAD_ID: i64 = 96;
const WAVE_IS_FIRST_LANE: i64 = 110;
const WAVE_LANE_INDEX: i64 = 111;
const WAVE_LANE_COUNT: i64 = 112;
const WAVE_ANY: i64 = 113;
const WAVE_ALL: i64 = 114;
const WAVE_ALL_EQUAL: i64 = 115;
const WAVE_BALLOT: i64 = 116;
const WAVE_READ_AT: i64 = 117;
const WAVE_READ_FIRST: i64 = 118;
const WAVE_ACTIVE_OP: i64 = 119;
const WAVE_ACTIVE_BIT: i64 = 120;
const WAVE_PREFIX_OP: i64 = 121;
const QUAD_READ_AT: i64 = 122;
const QUAD_OP: i64 = 123;
const WAVE_ALL_BIT_COUNT: i64 = 135;
const WAVE_PREFIX_BIT_COUNT: i64 = 136;

const NOT_KNOWN: Why = "lane pairs: a wave or thread operation the pairing does not know";
const IN_REGION: Why = "lane pairs: a wave operation inside a per-lane branch";
const LEAVES: Why = "lane pairs: a lane leaving the program inside a per-lane branch";
const ENTERED: Why = "lane pairs: a per-lane branch entered from elsewhere";
const JOINED: Why = "lane pairs: a per-lane branch joining other paths";
const LOOPS: Why = "lane pairs: a per-lane loop";
const MEMORY: Why = "lane pairs: thread-group memory";
const OTHER_MEMORY: Why = "lane pairs: a write to memory other than the thread group's";
const WAIT_IN_REGION: Why = "lane pairs: a group barrier inside a per-lane branch";
const ORDER_IN_REGION: Why = "lane pairs: a per-lane branch that reads and writes group memory";
const BALLOT_USE: Why = "lane pairs: a ballot read other than by its dwords";
const REDUCTION: Why = "lane pairs: a wave reduction the pairing does not combine";
const MALFORMED: Why = "lane pairs: the paired module is not well formed";

/// Immediate dominators of the graph `succ` from `root` (Cooper, Harvey and Kennedy;
/// `usize::MAX` for nodes not reached).
fn idoms(succ: &[Vec<usize>], root: usize) -> Vec<usize> {
    let n = succ.len();
    let mut seen = vec![false; n];
    let mut post = Vec::new();
    let mut stack = vec![(root, 0usize)];
    seen[root] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match succ[b].get(k) {
            Some(&s) if !seen[s] => {
                seen[s] = true;
                stack.push((s, 0));
            }
            Some(_) => {}
            None => {
                post.push(b);
                stack.pop();
            }
        }
    }
    post.reverse();
    let rpo = post;
    let mut order = vec![usize::MAX; n];
    for (i, &b) in rpo.iter().enumerate() {
        order[b] = i;
    }
    let mut preds = vec![Vec::new(); n];
    for &b in &rpo {
        for &s in &succ[b] {
            preds[s].push(b);
        }
    }
    let mut idom = vec![usize::MAX; n];
    idom[root] = root;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in rpo.iter().skip(1) {
            let mut new = usize::MAX;
            for &p in &preds[b] {
                if idom[p] == usize::MAX {
                    continue;
                }
                new = if new == usize::MAX {
                    p
                } else {
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while order[x] > order[y] {
                            x = idom[x];
                        }
                        while order[y] > order[x] {
                            y = idom[y];
                        }
                    }
                    x
                };
            }
            if new != idom[b] {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

struct Pairing<'m> {
    m: &'m mut Module,
    /// Per instruction of the module as it came: whether its value differs between lanes.
    var: Vec<bool>,
    /// Per block: the block whose per-lane branch opens the region holding it.
    head: Vec<Option<usize>>,
    /// Per such opening block: where its region joins.
    join: HashMap<usize, usize>,
    /// The joins.
    joins: HashSet<usize>,
    /// The two lanes' values of an instruction, where they are not the instruction itself.
    map: HashMap<u32, [V; 2]>,
    /// The ballots of the first and of the second lanes, by the 64-lane ballot.
    ballots: HashMap<u32, [V; 2]>,
    /// Phis whose operands are named when every block is done: (phi, lane).
    later: Vec<(u32, usize)>,
    /// The console lane and the console thread index of the thread's two lanes.
    lane: [V; 2],
    flat: [V; 2],
}

impl Module {
    /// The `dx.op` code of instruction `i`, if it is such a call.
    pub(super) fn dx_code(&self, i: u32) -> Option<i64> {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                args.first().and_then(|&a| self.int_value(a))
            }
            _ => None,
        }
    }

    /// Rewrites the module (one written for waves of 64 lanes, see the module
    /// notes) for host waves of 32 whose threads each run console lanes `n`
    /// and `n + 32`.
    ///
    /// `several`: the group holds several console waves. A host wave then
    /// takes its console wave's number from its first thread's index in the
    /// group, `32 w` to `32 w + 31` for wave `w`, which is what the halves
    /// rest on too (`lower::halves`, `relabelled_flat`). The module may then
    /// hold no group memory and no barrier. Without it the group is a single
    /// host wave, and its group memory and barriers are carried (see the
    /// module notes).
    ///
    /// On an error the module is left half rewritten: the caller drops it.
    pub(crate) fn pair_lanes(&mut self, several: bool) -> Result<(), Why> {
        // (what nothing reads is not carried, and refuses nothing)
        self.optimise(DEAD);
        let one_wave = !several;
        if several && self.holds_group_memory() {
            return Err(MEMORY);
        }
        let (rpo, preds, _) = self.flow();
        let n = self.blocks.len();
        let count = self.insts.len();
        // post-dominators: the reversed graph from an exit node behind every return
        let mut back: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for &b in &rpo {
            let s = successors(self.blocks[b].term);
            if s.is_empty() {
                back[n].push(b);
            }
            for &t in s.iter() {
                back[t].push(b);
            }
        }
        let ipdom = idoms(&back, n);

        // What varies between lanes, and the per-lane regions, to a fixpoint: a region's
        // values and the values joined behind it vary, which can make more branches per-lane.
        let mut var = vec![false; count];
        let mut head: Vec<Option<usize>> = vec![None; n];
        let mut join: HashMap<usize, usize> = HashMap::new();
        loop {
            let mut changed = false;
            // values
            loop {
                let mut more = false;
                let joins: HashSet<usize> = join.values().copied().collect();
                for &b in &rpo {
                    let regional = head[b].is_some();
                    let joined = joins.contains(&b);
                    for (k, &i) in self.blocks[b].phis.iter().chain(&self.blocks[b].body).enumerate() {
                        if var[i as usize] {
                            continue;
                        }
                        let is_var = |v: V| matches!(v, V::Inst(x) if var[x as usize]);
                        let inst = &self.insts[i as usize];
                        let v = regional
                            || joined && k < self.blocks[b].phis.len()
                            || match (self.dx_code(i), &inst.op) {
                                (Some(WAVE_LANE_INDEX | FLAT_THREAD_ID | WAVE_PREFIX_OP), _) => true,
                                (Some(WAVE_ANY | WAVE_ALL | WAVE_BALLOT | WAVE_READ_FIRST | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT), _) => {
                                    false
                                }
                                (Some(WAVE_READ_AT), Op::Call(_, args)) => args.get(2).is_some_and(|&l| is_var(l)),
                                _ => {
                                    let mut any = self.acts(i);
                                    for_each_operand(&inst.op, |v| any |= is_var(v));
                                    any
                                }
                            };
                        if v {
                            var[i as usize] = true;
                            more = true;
                        }
                    }
                }
                changed |= more;
                if !more {
                    break;
                }
            }
            // regions, anew: outermost first (a region holds the per-lane branches inside it)
            let was = join.clone();
            head.fill(None);
            join.clear();
            for &h in &rpo {
                if head[h].is_some() {
                    continue;
                }
                let Some(Term::CondBr(c, t, f)) = self.blocks[h].term else { continue };
                if t == f || !matches!(c, V::Inst(x) if var[x as usize]) {
                    continue;
                }
                let j = ipdom[h];
                if j >= n {
                    return Err(LEAVES);
                }
                let mut region = Vec::new();
                let mut stack = vec![t, f];
                while let Some(x) = stack.pop() {
                    if x == j || head[x] == Some(h) {
                        continue;
                    }
                    if x == h {
                        return Err(LOOPS);
                    }
                    if head[x].is_some() {
                        return Err(ENTERED);
                    }
                    head[x] = Some(h);
                    region.push(x);
                    stack.extend(successors(self.blocks[x].term).iter().copied());
                }
                let inside = |p: usize| p == h || head[p] == Some(h);
                if region.iter().any(|&x| !preds[x].iter().all(|&p| inside(p))) {
                    return Err(ENTERED);
                }
                if !preds[j].iter().all(|&p| inside(p)) {
                    return Err(JOINED);
                }
                join.insert(h, j);
            }
            if !changed && was == join {
                break;
            }
        }

        // what the rewrite cannot carry
        let mut ballots: HashSet<u32> = HashSet::new();
        // per region (by its head): the instructions in it that read group memory, and that
        // write it; an atomic whose old value nothing uses only writes (a byte or a half of a
        // dword is written by two atomics on the lane's own dword)
        let mut region_access: HashMap<usize, (Vec<u32>, Vec<u32>)> = HashMap::new();
        let mut used: HashSet<u32> = HashSet::new();
        for inst in &self.insts {
            for_each_operand(&inst.op, |v| {
                if let V::Inst(x) = v {
                    used.insert(x);
                }
            });
        }
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let inst = &self.insts[i as usize];
                if let Some((ptr, reads, writes)) = access(&inst.op) {
                    let group = self.space_of(ptr) == Some(GROUP_SPACE);
                    match (one_wave, group) {
                        (false, _) if writes => return Err(MEMORY),
                        (true, false) if writes => return Err(OTHER_MEMORY),
                        _ => {}
                    }
                    if let Some(h) = head[b]
                        && group
                    {
                        let (r, w) = region_access.entry(h).or_default();
                        if reads && (matches!(inst.op, Op::Load(_)) || used.contains(&i)) {
                            r.push(i);
                        }
                        if writes {
                            w.push(i);
                        }
                    }
                }
                let Some(code) = self.dx_code(i) else { continue };
                // (whatever else asks which lanes run it)
                if let Op::Call(f, _) = &inst.op
                    && effect(&self.funcs[*f as usize]) == Effect::Lanes
                    && !matches!(code, WAVE_LANE_INDEX | WAVE_ANY | WAVE_ALL | WAVE_BALLOT..=WAVE_PREFIX_OP)
                {
                    return Err(NOT_KNOWN);
                }
                match code {
                    BARRIER if !one_wave => return Err(MEMORY),
                    BARRIER if head[b].is_some() && self.barrier_waits(i) => {
                        return Err(WAIT_IN_REGION);
                    }
                    THREAD_ID | THREAD_ID_IN_GROUP | WAVE_IS_FIRST_LANE | WAVE_LANE_COUNT | WAVE_ALL_EQUAL | QUAD_READ_AT
                    | QUAD_OP | WAVE_ALL_BIT_COUNT | WAVE_PREFIX_BIT_COUNT => return Err(NOT_KNOWN),
                    WAVE_ANY | WAVE_ALL | WAVE_BALLOT | WAVE_READ_AT | WAVE_READ_FIRST | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT
                    | WAVE_PREFIX_OP
                        if head[b].is_some() =>
                    {
                        return Err(IN_REGION);
                    }
                    WAVE_BALLOT => {
                        ballots.insert(i);
                    }
                    WAVE_ACTIVE_OP | WAVE_PREFIX_OP => {
                        let Op::Call(_, args) = &inst.op else { unreachable!() };
                        let op = args.get(2).and_then(|&a| self.int_value(a));
                        let plain = matches!(self.types[inst.ty.0 as usize], TypeDef::Int(32) | TypeDef::Float);
                        // (a sum; a least or greatest value)
                        let ok = plain && matches!((code, op), (_, Some(0)) | (WAVE_ACTIVE_OP, Some(2 | 3)));
                        if !ok {
                            return Err(REDUCTION);
                        }
                    }
                    WAVE_ACTIVE_BIT => {
                        let Op::Call(_, args) = &inst.op else { unreachable!() };
                        if !matches!(args.get(2).and_then(|&a| self.int_value(a)), Some(0..=2)) {
                            return Err(REDUCTION);
                        }
                    }
                    _ => {}
                }
            }
        }
        // (writes alone are carried: the lowering guards each console instruction on its own,
        // so a region's writes are one instruction's, which a lane makes at its own addresses)
        if region_access
            .values()
            .any(|(r, w)| r.iter().any(|x| w.iter().any(|y| y != x)))
        {
            return Err(ORDER_IN_REGION);
        }
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let inst = &self.insts[i as usize];
                let mut bad = false;
                for_each_operand(&inst.op, |v| {
                    bad |= matches!(v, V::Inst(x) if ballots.contains(&x)) && !matches!(inst.op, Op::Extract(_, 0 | 1));
                });
                if bad {
                    return Err(BALLOT_USE);
                }
            }
        }

        // The thread's two lanes and their console thread indices, at the top of the entry
        // block.
        let i32t = self.int(32);
        let mut pro: Vec<u32> = Vec::new();
        let lane_a = {
            let f = self.dx_func("waveGetLaneIndex", Attr::ReadOnly, i32t, &[]);
            let code = self.i32(WAVE_LANE_INDEX as u32);
            self.make(&mut pro, i32t, Op::Call(f, vec![code]))
        };
        let k32 = self.i32(32);
        let lane_b = self.make(&mut pro, i32t, Op::Bin(Bin::Add, lane_a, k32));
        let base = if several {
            // Host wave w holds the threads 32 w to 32 w + 31 of the group, and is
            // console wave w, whose lanes are its threads 64 w to 64 w + 63.
            let f = self.dx_func("flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, &[]);
            let code = self.i32(FLAT_THREAD_ID as u32);
            let own = self.make(&mut pro, i32t, Op::Call(f, vec![code]));
            let f = self.dx_func("waveReadLaneFirst.i32", Attr::NoUnwind, i32t, &[i32t]);
            let code = self.i32(WAVE_READ_FIRST as u32);
            let first = self.make(&mut pro, i32t, Op::Call(f, vec![code, own]));
            let (k5, k6) = (self.i32(5), self.i32(6));
            let wave = self.make(&mut pro, i32t, Op::Bin(Bin::LShr, first, k5));
            self.make(&mut pro, i32t, Op::Bin(Bin::Shl, wave, k6))
        } else {
            self.i32(0)
        };
        let flat_a = self.make(&mut pro, i32t, Op::Bin(Bin::Add, base, lane_a));
        let flat_b = self.make(&mut pro, i32t, Op::Bin(Bin::Add, flat_a, k32));

        let joins = join.values().copied().collect();
        let mut p = Pairing {
            m: self,
            var,
            head,
            join,
            joins,
            map: HashMap::new(),
            ballots: HashMap::new(),
            later: Vec::new(),
            lane: [lane_a, lane_b],
            flat: [flat_a, flat_b],
        };
        // (every lane's own number and thread index, wherever they are asked for)
        for &b in &rpo {
            for &i in &p.m.blocks[b].body {
                match p.m.dx_code(i) {
                    Some(WAVE_LANE_INDEX) => {
                        p.map.insert(i, p.lane);
                    }
                    Some(FLAT_THREAD_ID) => {
                        p.map.insert(i, p.flat);
                    }
                    _ => {}
                }
            }
        }
        for &b in &rpo {
            if p.head[b].is_some() {
                continue; // with its region
            }
            p.block(b, if b == 0 { std::mem::take(&mut pro) } else { Vec::new() })?;
        }
        for (i, lane) in std::mem::take(&mut p.later) {
            let mut op = p.m.insts[i as usize].op.clone();
            map_operands(&mut op, |v| p.at(v, lane));
            p.m.insts[i as usize].op = op;
        }
        self.well_formed()
    }

    /// Whether the module declares group memory (a global with no initial
    /// value).
    fn holds_group_memory(&self) -> bool {
        self.globals.iter().any(|g| g.init.is_none() && g.space == GROUP_SPACE)
    }

    /// The blocks reached from the entry in reverse postorder, the reached
    /// blocks that branch to each (once per edge) and each one's immediate
    /// dominator (`usize::MAX` where not reached).
    fn flow(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
        let n = self.blocks.len();
        let succ: Vec<Vec<usize>> = self.blocks.iter().map(|b| successors(b.term).to_vec()).collect();
        let mut seen = vec![false; n];
        let mut rpo = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succ[b].get(k) {
                Some(&s) if !std::mem::replace(&mut seen[s], true) => stack.push((s, 0)),
                Some(_) => {}
                None => {
                    rpo.push(b);
                    stack.pop();
                }
            }
        }
        rpo.reverse();
        let mut preds = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in &succ[b] {
                preds[s].push(b);
            }
        }
        let idom = idoms(&succ, 0);
        (rpo, preds, idom)
    }

    /// Whether barrier `i` waits for the group's threads (bit 0 of its mode), or may: a mode
    /// that is not a constant. A wait that some threads of the group never reach is undefined
    /// on the host.
    fn barrier_waits(&self, i: u32) -> bool {
        let Op::Call(_, args) = &self.insts[i as usize].op else {
            return true;
        };
        args.get(1)
            .and_then(|&m| self.int_value(m))
            .is_none_or(|mode| mode & WAIT != 0)
    }

    /// The address space of pointer `ptr`.
    fn space_of(&self, ptr: V) -> Option<u32> {
        match &self.types[self.type_of(ptr).0 as usize] {
            TypeDef::Ptr(_, space) => Some(*space),
            _ => None,
        }
    }

    /// The declaration of `dx.op.<name>` returning `ret` for `params` after the code.
    fn dx_func(&mut self, name: &str, attr: Attr, ret: Ty, params: &[Ty]) -> u32 {
        let i32t = self.int(32);
        let mut all = vec![i32t];
        all.extend_from_slice(params);
        let fty = self.func_ty(ret, all);
        self.ptr(fty);
        let V::Func(f) = self.function(&format!("dx.op.{name}"), fty, Some(attr), false) else {
            unreachable!()
        };
        f
    }

    /// Instruction `i` for the thread's other lane, `op` its operation there, at
    /// the end of `out`: the host may fuse the one where it may fuse the other
    /// ([`Module::contract`]), so that both lanes round alike.
    fn twin(&mut self, out: &mut Vec<u32>, i: u32, op: Op) -> V {
        let v = self.make(out, self.insts[i as usize].ty, op);
        if let (V::Inst(made), true) = (v, self.contracts.contains(&i)) {
            self.contracts.insert(made);
        }
        v
    }

    /// A new instruction at the end of `out`.
    fn make(&mut self, out: &mut Vec<u32>, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        out.push(i);
        V::Inst(i)
    }

    /// Whether instruction `i` does something beyond giving its value (a store, an atomic, a
    /// call that writes): every lane then does it for itself.
    fn acts(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effect(&self.funcs[*f as usize]) == Effect::Writes,
            _ => false,
        }
    }

    /// Whether every value read is defined where it is read (in a block dominating the
    /// reader, or its predecessor for a phi), every phi names each predecessor once, and every
    /// instruction stands in one block. The rewrite's own check: a module that fails it is
    /// not written.
    fn well_formed(&self) -> Result<(), Why> {
        let (rpo, preds, idom) = self.flow();
        let mut place: Vec<Option<(usize, usize)>> = vec![None; self.insts.len()];
        for &b in &rpo {
            let blk = &self.blocks[b];
            for (k, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                if place[i as usize].replace((b, k)).is_some() {
                    return Err(MALFORMED);
                }
            }
        }
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        // `v` is there at the end of block `b`
        let at_end = |v: V, b: usize| match v {
            V::Inst(x) => place[x as usize].is_some_and(|(d, _)| dominates(d, b)),
            _ => true,
        };
        for &b in &rpo {
            let blk = &self.blocks[b];
            for (k, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                let inst = &self.insts[i as usize];
                if let Op::Phi(inc) = &inst.op {
                    if k >= blk.phis.len() {
                        return Err(MALFORMED);
                    }
                    let mut from: Vec<usize> = inc.iter().map(|x| x.1).collect();
                    let mut want = preds[b].clone();
                    from.sort_unstable();
                    want.sort_unstable();
                    want.dedup();
                    if from != want || !inc.iter().all(|&(v, q)| at_end(v, q) && self.type_of(v) == inst.ty) {
                        return Err(MALFORMED);
                    }
                    continue;
                }
                let mut ok = k >= blk.phis.len();
                for_each_operand(&inst.op, |v| {
                    ok &= match v {
                        V::Inst(x) => match place[x as usize] {
                            Some((d, at)) if d == b => at < k,
                            Some((d, _)) => dominates(d, b),
                            None => false,
                        },
                        _ => true,
                    };
                });
                if !ok {
                    return Err(MALFORMED);
                }
            }
            match blk.term {
                Some(Term::CondBr(c, ..)) if !at_end(c, b) => return Err(MALFORMED),
                None => return Err(MALFORMED),
                _ => {}
            }
        }
        Ok(())
    }
}

/// The pointer an instruction reads or writes memory through, whether it reads, and whether it
/// writes.
fn access(op: &Op) -> Option<(V, bool, bool)> {
    match *op {
        Op::Load(ptr) => Some((ptr, true, false)),
        Op::Store(ptr, _) => Some((ptr, false, true)),
        Op::AtomicRmw(_, ptr, _) | Op::CmpXchg(ptr, _, _) => Some((ptr, true, true)),
        _ => None,
    }
}

impl Pairing<'_> {
    /// `v` in the thread's lane `lane` (0: the first, 1: the second).
    fn at(&self, v: V, lane: usize) -> V {
        match v {
            V::Inst(i) => self.map.get(&i).map_or(v, |x| x[lane]),
            _ => v,
        }
    }

    /// One block all 64 lanes run together, starting with `out`; and, when its branch is one
    /// each lane takes for itself, the region behind it.
    fn block(&mut self, b: usize, mut out: Vec<u32>) -> Result<(), Why> {
        if !self.joins.contains(&b) {
            // (a join's phis were made per lane with its region)
            let mut phis = Vec::new();
            for i in std::mem::take(&mut self.m.blocks[b].phis) {
                phis.push(i);
                self.later.push((i, 0));
                if self.var[i as usize] {
                    let inst = self.m.insts[i as usize].clone();
                    let V::Inst(second) = self.m.make(&mut phis, inst.ty, inst.op) else { unreachable!() };
                    self.later.push((second, 1));
                    self.map.insert(i, [V::Inst(i), V::Inst(second)]);
                }
            }
            self.m.blocks[b].phis = phis;
        }
        for i in std::mem::take(&mut self.m.blocks[b].body) {
            self.inst(i, &mut out)?;
        }
        self.m.blocks[b].body = out;
        if let Some(Term::CondBr(c, t, f)) = self.m.blocks[b].term {
            match self.join.get(&b).copied() {
                Some(j) => self.region(b, j, c, t, f),
                None => self.m.blocks[b].term = Some(Term::CondBr(self.at(c, 0), t, f)),
            }
        }
        Ok(())
    }

    /// The region between the per-lane branch closing `h` and its join `j`, twice: the
    /// blocks as they are for the first lane, joined in a new block that branches for the
    /// second lane into a copy of them, which joins in `j`.
    fn region(&mut self, h: usize, j: usize, c: V, t: usize, f: usize) {
        let region: Vec<usize> = (0..self.head.len()).filter(|&x| self.head[x] == Some(h)).collect();
        let own = |m: &Module, i: u32| matches!(m.dx_code(i), Some(WAVE_LANE_INDEX | FLAT_THREAD_ID));
        let first_join = self.m.new_block();
        // the second lane's copy, from the instructions as they came
        let copy: HashMap<usize, usize> = region.iter().map(|&x| (x, self.m.new_block())).collect();
        let mut local: HashMap<u32, V> = HashMap::new();
        for &x in &region {
            let cx = copy[&x];
            for i in self.m.blocks[x].phis.clone() {
                let inst = self.m.insts[i as usize].clone();
                let mut phis = std::mem::take(&mut self.m.blocks[cx].phis);
                local.insert(i, self.m.make(&mut phis, inst.ty, inst.op));
                self.m.blocks[cx].phis = phis;
            }
            for i in self.m.blocks[x].body.clone() {
                if own(self.m, i) {
                    continue;
                }
                let inst = self.m.insts[i as usize].clone();
                let mut body = std::mem::take(&mut self.m.blocks[cx].body);
                local.insert(i, self.m.twin(&mut body, i, inst.op));
                self.m.blocks[cx].body = body;
            }
        }
        let second = |p: &Self, v: V| match v {
            V::Inst(i) => local.get(&i).copied().unwrap_or_else(|| p.at(v, 1)),
            _ => v,
        };
        let to_copy = |x: usize| copy.get(&x).copied().unwrap_or(x);
        for &x in &region {
            let cx = copy[&x];
            for i in self.m.blocks[cx].phis.iter().chain(&self.m.blocks[cx].body).copied().collect::<Vec<_>>() {
                let mut op = self.m.insts[i as usize].op.clone();
                map_operands(&mut op, |v| second(self, v));
                if let Op::Phi(inc) = &mut op {
                    for e in inc.iter_mut() {
                        e.1 = if e.1 == h { first_join } else { to_copy(e.1) };
                    }
                }
                self.m.insts[i as usize].op = op;
            }
            self.m.blocks[cx].term = match self.m.blocks[x].term {
                Some(Term::Br(a)) => Some(Term::Br(to_copy(a))),
                Some(Term::CondBr(k, a, e)) => Some(Term::CondBr(second(self, k), to_copy(a), to_copy(e))),
                other => other,
            };
        }
        // the first lane's: the region itself, joining in the new block
        let to_first = |x: usize| if x == j { first_join } else { x };
        for &x in &region {
            let body: Vec<u32> = self.m.blocks[x].body.iter().copied().filter(|&i| !own(self.m, i)).collect();
            for &i in self.m.blocks[x].phis.iter().chain(&body) {
                let mut op = self.m.insts[i as usize].op.clone();
                map_operands(&mut op, |v| self.at(v, 0));
                self.m.insts[i as usize].op = op;
            }
            self.m.blocks[x].body = body;
            self.m.blocks[x].term = match self.m.blocks[x].term {
                Some(Term::Br(a)) => Some(Term::Br(to_first(a))),
                Some(Term::CondBr(k, a, e)) => Some(Term::CondBr(self.at(k, 0), to_first(a), to_first(e))),
                other => other,
            };
        }
        self.m.blocks[h].term = Some(Term::CondBr(self.at(c, 0), to_first(t), to_first(f)));
        self.m.blocks[first_join].term = Some(Term::CondBr(self.at(c, 1), to_copy(t), to_copy(f)));
        // what the region joins, once per lane
        for i in self.m.blocks[j].phis.clone() {
            let inst = self.m.insts[i as usize].clone();
            let Op::Phi(inc) = inst.op else { unreachable!() };
            let a: Vec<(V, usize)> = inc.iter().map(|&(v, q)| (self.at(v, 0), q)).collect();
            let b: Vec<(V, usize)> =
                inc.iter().map(|&(v, q)| (second(self, v), if q == h { first_join } else { to_copy(q) })).collect();
            let mut phis = std::mem::take(&mut self.m.blocks[first_join].phis);
            let first = self.m.make(&mut phis, inst.ty, Op::Phi(a));
            self.m.blocks[first_join].phis = phis;
            self.m.insts[i as usize].op = Op::Phi(b);
            self.map.insert(i, [first, V::Inst(i)]);
        }
    }

    /// One instruction where all 64 lanes are: once if it is uniform and has no effect, else
    /// once per lane of the thread; a wave operation as the 64-lane wave's.
    fn inst(&mut self, i: u32, out: &mut Vec<u32>) -> Result<(), Why> {
        let inst = self.m.insts[i as usize].clone();
        let code = self.m.dx_code(i);
        if let (Some(WAVE_LANE_INDEX | FLAT_THREAD_ID), _) = (code, &inst.op) {
            return Ok(()); // named before (`map`)
        }
        if code == Some(BARRIER) {
            // (once: the thread is at it with both its lanes)
            out.push(i);
            return Ok(());
        }
        if let Op::Extract(V::Inst(agg), k) = inst.op
            && let Some(&halves) = self.ballots.get(&agg)
        {
            // dword 0 is the first lanes' ballot, dword 1 the second lanes'
            self.m.insts[i as usize].op = Op::Extract(halves[k as usize], 0);
            out.push(i);
            return Ok(());
        }
        if let (Some(code @ WAVE_IS_FIRST_LANE..=WAVE_PREFIX_OP), Op::Call(f, args)) = (code, &inst.op) {
            return self.wave_op(i, code, *f, args, inst.ty, out);
        }
        let (mut a, mut b) = (inst.op.clone(), inst.op);
        map_operands(&mut a, |v| self.at(v, 0));
        map_operands(&mut b, |v| self.at(v, 1));
        let twice = self.m.acts(i) || {
            let mut differ = false;
            let mut second = Vec::new();
            for_each_operand(&b, |v| second.push(v));
            let mut k = 0;
            for_each_operand(&a, |v| {
                differ |= second[k] != v;
                k += 1;
            });
            differ
        };
        self.m.insts[i as usize].op = a;
        out.push(i);
        if twice {
            let second = self.m.twin(out, i, b);
            self.map.insert(i, [V::Inst(i), second]);
        }
        Ok(())
    }

    /// A wave operation of the 64-lane wave, where all its lanes are (so all 32 host lanes
    /// are, each with both its lanes):
    /// - a ballot: the first lanes' ballot (dword 0) and the second lanes' (dword 1);
    /// - "some lane" / "every lane": of the thread's two lanes joined;
    /// - the first lane's value: host lane 0's first lane's;
    /// - the value at a lane: read in the half that holds the lane;
    /// - a reduction: the first lanes' and the second lanes' combined by its operation;
    /// - a prefix sum: the first lanes' prefix; for a second lane, all the first lanes'
    ///   total and the second lanes' prefix.
    fn wave_op(&mut self, i: u32, code: i64, f: u32, args: &[V], ty: Ty, out: &mut Vec<u32>) -> Result<(), Why> {
        let x = args.get(1).copied().ok_or(NOT_KNOWN)?;
        let (xa, xb) = (self.at(x, 0), self.at(x, 1));
        // the operation with another operand in place of `x`
        let with = |x: V| {
            let mut all = args.to_vec();
            all[1] = x;
            Op::Call(f, all)
        };
        match code {
            WAVE_BALLOT => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
                let second = if xa == xb { V::Inst(i) } else { self.m.make(out, ty, with(xb)) };
                self.ballots.insert(i, [V::Inst(i), second]);
            }
            WAVE_ANY | WAVE_ALL => {
                let both = if xa == xb {
                    xa
                } else {
                    let i1t = self.m.int(1);
                    let join = if code == WAVE_ANY { Bin::Or } else { Bin::And };
                    self.m.make(out, i1t, Op::Bin(join, xa, xb))
                };
                self.m.insts[i as usize].op = with(both);
                out.push(i);
            }
            WAVE_READ_FIRST => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
            }
            WAVE_READ_AT => {
                let lane = args.get(2).copied().ok_or(NOT_KNOWN)?;
                if xa == xb {
                    // every lane holds it
                    self.map.insert(i, [xa, xa]);
                    return Ok(());
                }
                let (i1t, i32t) = (self.m.int(1), self.m.int(32));
                let (k31, k32) = (self.m.i32(31), self.m.i32(32));
                let mut read = |p: &mut Self, lane: V| {
                    let within = p.m.make(out, i32t, Op::Bin(Bin::And, lane, k31));
                    let a = p.m.make(out, ty, Op::Call(f, vec![args[0], xa, within]));
                    let b = p.m.make(out, ty, Op::Call(f, vec![args[0], xb, within]));
                    let low = p.m.make(out, i1t, Op::Cmp(pred::IULT, lane, k32));
                    p.m.make(out, ty, Op::Select(low, a, b))
                };
                let (la, lb) = (self.at(lane, 0), self.at(lane, 1));
                let a = read(self, la);
                let b = if la == lb { a } else { read(self, lb) };
                self.map.insert(i, [a, b]);
            }
            WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
                let a = V::Inst(i);
                let b = if xa == xb { a } else { self.m.make(out, ty, with(xb)) };
                let op = args.get(2).and_then(|&k| self.m.int_value(k)).ok_or(REDUCTION)?;
                let both = match (code, op) {
                    (WAVE_ACTIVE_OP, 0) => self.m.make(out, ty, Op::Bin(Bin::Add, a, b)),
                    (WAVE_ACTIVE_OP, 2 | 3) => {
                        let float = self.m.types[ty.0 as usize] == TypeDef::Float;
                        let unsigned = args.get(3).and_then(|&k| self.m.int_value(k)) == Some(1);
                        // FMax 35, FMin 36, IMax 37, IMin 38, UMax 39, UMin 40
                        let binary = match (float, unsigned, op == 3) {
                            (true, _, true) => 35,
                            (true, _, false) => 36,
                            (false, false, true) => 37,
                            (false, false, false) => 38,
                            (false, true, true) => 39,
                            (false, true, false) => 40,
                        };
                        let g = self.m.dx_func(if float { "binary.f32" } else { "binary.i32" }, Attr::ReadNone, ty, &[ty, ty]);
                        let k = self.m.i32(binary);
                        self.m.make(out, ty, Op::Call(g, vec![k, a, b]))
                    }
                    (WAVE_ACTIVE_BIT, 0) => self.m.make(out, ty, Op::Bin(Bin::And, a, b)),
                    (WAVE_ACTIVE_BIT, 1) => self.m.make(out, ty, Op::Bin(Bin::Or, a, b)),
                    (WAVE_ACTIVE_BIT, 2) => self.m.make(out, ty, Op::Bin(Bin::Xor, a, b)),
                    _ => return Err(REDUCTION),
                };
                self.map.insert(i, [both, both]);
            }
            WAVE_PREFIX_OP => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
                let sfx = match self.m.types[ty.0 as usize] {
                    TypeDef::Int(32) => "i32",
                    TypeDef::Float => "f32",
                    _ => return Err(REDUCTION),
                };
                let i8t = self.m.int(8);
                let g = self.m.dx_func(&format!("waveActiveOp.{sfx}"), Attr::NoUnwind, ty, &[ty, i8t, i8t]);
                let (k, sum) = (self.m.i32(WAVE_ACTIVE_OP as u32), self.m.i8(0));
                let sign = args.get(3).copied().ok_or(NOT_KNOWN)?;
                let total = self.m.make(out, ty, Op::Call(g, vec![k, xa, sum, sign]));
                let below = self.m.make(out, ty, with(xb));
                let second = self.m.make(out, ty, Op::Bin(Bin::Add, total, below));
                self.map.insert(i, [V::Inst(i), second]);
            }
            _ => return Err(NOT_KNOWN),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Cast, Module, Op, Term, V};

    /// A sum of a product, both marked as ones the host may fuse
    /// (`Module::contract`), of the lane's own number: the thread's other lane has
    /// its own two, marked alike, or the two lanes would round differently. In a
    /// block all lanes run, and in one behind a branch each takes for itself.
    #[test]
    fn both_lanes_may_be_fused_alike() {
        for behind in [false, true] {
            let mut m = Module::default();
            let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
            let mut function = |name: &str, ret, args: Vec<_>, attr| {
                let ty = m.func_ty(ret, args);
                m.ptr(ty);
                m.function(name, ty, Some(attr), false)
            };
            let lane = function("dx.op.waveGetLaneIndex", i32t, vec![i32t], Attr::ReadOnly);
            let store = function("dx.op.rawBufferStore.f32", void, vec![i32t, i32t, f32t], Attr::NoUnwind);
            let main = m.func_ty(void, vec![]);
            m.ptr(main);
            m.function("main", main, None, true);
            let mut b = m.new_block();
            let [c1, c111, c140] = [1, 111, 140].map(|n| m.i32(n));
            let n = m.call(b, lane, vec![c111]);
            let end = m.new_block();
            if behind {
                let own = m.cmp(b, super::pred::IULT, n, c1);
                let inside = m.new_block();
                m.terminate(b, Term::CondBr(own, inside, end));
                b = inside;
            }
            let x = m.cast(b, Cast::UiToFp, n, f32t);
            let product = m.bin(b, Bin::Mul, x, x);
            let sum = m.bin(b, Bin::Add, product, x);
            for v in [product, sum] {
                m.contract(v);
            }
            m.call(b, store, vec![c140, n, sum]);
            m.terminate(b, Term::Br(end));
            m.terminate(end, Term::Ret);
            assert_eq!(m.contracted(), 2);
            m.pair_lanes(true).expect("pairs");
            let sums: Vec<V> = (0..m.insts.len() as u32).filter(|&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Mul, ..))).map(V::Inst).collect();
            assert_eq!((sums.len(), sums.iter().filter(|&&v| m.may_contract(v)).count(), m.contracted()), (2, 2, 4), "behind a branch: {behind}");
        }
    }
}
