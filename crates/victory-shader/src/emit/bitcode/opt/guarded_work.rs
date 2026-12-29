//! `Options::guarded_work` (mac, `VICTORY_GUARDED_WORK`): work only one side of
//! a select reads goes behind a branch on the select's condition.
//!
//! The console runs a program's instructions for the lanes its EXEC mask
//! holds. The lowering computes such an instruction in every lane and chooses
//! between its result and the register's old value (`select(exec, new, old)`),
//! so a lane pays for texture reads and arithmetic it throws away. Here what
//! nothing but the chosen side of such selects reads moves into a block of its
//! own, and the selects become joins:
//!
//! ```text
//! x = <reads, arithmetic>          br c, arm, join
//! r = select(c, x, old)      =>    arm:  x = <reads, arithmetic>; br join
//!                                  join: r = phi [x, arm], [old, b]
//! ```
//!
//! Exact: what moves has no effect, does not depend on which lanes run it (no
//! wave or quad operation, no implicit derivative), and no read moves past a
//! store, atomic or barrier: so no arm holds one, and the halves of a console
//! wave meet where they met. The branch is each lane's own, with no vote over
//! the wave: Apple GPUs skip by themselves a block no lane of the SIMD group
//! takes. So a pixel program may have it as well (a helper lane takes the side
//! its own condition says).
//!
//! From the WinMac port's `opt/guard.rs` (63e3a494, froziik, GPL-3.0-or-later;
//! its idea and cost limits are, as it says, from nerofrizzy/Whiskey's), changed
//! on 26 December 2026: larger limits, for programs whose blocks hold thousands
//! of instructions, and not its taking apart of chains of selects, which the
//! clean-up does here (`need`). Without the clean-up fewer arms are found.

use std::collections::{HashMap, HashSet};

use super::super::{Bin, Module, Op, Term, TypeDef, V, for_each_operand, successors};
use super::Effect;

/// The least a moved arm must cost ([`Module::arm_cost`]'s units).
const MIN_COST: u32 = 24;
/// Without a texture read or [`MIN_READS`] others: the least instructions.
const MIN_INSTS: usize = 18;
const MIN_READS: u32 = 3;
/// How far before its last select an arm is looked for.
const MAX_SCAN: usize = 1024;
/// Branches added to one program, and the blocks past which none is.
const MAX_GATES: usize = 160;
const MAX_BLOCKS: usize = 8192;

/// Selects on one condition and the instructions only one side of them reads.
struct Gate {
    cond: V,
    /// The side whose instructions move: the one taken where `cond` holds.
    when: bool,
    /// The selects, in order, and the place after the last one.
    selects: Vec<u32>,
    end: usize,
    /// In order.
    moved: Vec<u32>,
    cost: u32,
}

/// What may move behind a branch, and what it costs.
#[derive(Default)]
struct Arm {
    insts: Vec<u32>,
    cost: u32,
    textures: u32,
    reads: u32,
}

/// Whether `arm` is worth a branch where the least cost is `least`.
fn worth(least: u32, arm: &Arm) -> bool {
    arm.cost >= least
        && (least < MIN_COST || arm.textures > 0 || arm.reads >= MIN_READS || arm.insts.len() >= MIN_INSTS)
}

impl Module {
    /// Runs the pass; returns how many branches it added.
    pub(crate) fn guard_arms(&mut self) -> usize {
        self.guard_arms_told(MIN_COST, &mut Vec::new())
    }

    /// [`Module::guard_arms`] for arms that cost `least` or more (tests: 1, every
    /// arm there is); each one's condition, and which side goes in, to `told`.
    pub(super) fn guard_arms_told(&mut self, least: u32, told: &mut Vec<(V, bool)>) -> usize {
        if self.blocks.is_empty() || self.blocks.len() > MAX_BLOCKS {
            return 0;
        }
        let reached = self.reached();
        let effects = self.effects();
        let mut uses = vec![0u32; self.insts.len()];
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), ..)) = blk.term {
                uses[u as usize] += 1;
            }
        }
        let mut work: Vec<usize> = (0..self.blocks.len()).rev().filter(|&b| reached[b]).collect();
        let mut gates = 0;
        while gates < MAX_GATES
            && let Some(b) = work.pop()
        {
            let Some(gate) = self.best_gate(b, &uses, &effects, least) else {
                continue;
            };
            told.push((gate.cond, gate.when));
            // The selects read the condition; one branch does now.
            if let V::Inst(c) = gate.cond {
                uses[c as usize] = uses[c as usize] + 1 - gate.selects.len() as u32;
            }
            let (arm, join) = self.split_arm(b, gate);
            work.extend([join, arm, b]);
            gates += 1;
        }
        gates
    }

    /// The gate of block `b` whose arm costs the most.
    fn best_gate(&self, b: usize, uses: &[u32], effects: &[Effect], least: u32) -> Option<Gate> {
        let body = &self.blocks[b].body;
        self.blocks[b].term?;
        let mut best: Option<Gate> = None;
        let mut grouped = HashSet::new();
        for start in 0..body.len() {
            let Op::Select(cond @ V::Inst(_), ..) = self.insts[body[start] as usize].op else {
                continue;
            };
            if grouped.contains(&body[start]) {
                continue;
            }
            let (selects, end) = self.selects_on(body, start, cond);
            grouped.extend(selects.iter().copied());
            for when in [true, false] {
                if let Some(moved) = self.arm(&body[..end], &selects, when, uses, effects)
                    && worth(least, &moved)
                    && best.as_ref().is_none_or(|g| moved.cost > g.cost)
                {
                    best = Some(Gate { cond, when, selects: selects.clone(), end, cost: moved.cost, moved: moved.insts });
                }
            }
        }
        best
    }

    /// The selects on `cond` from `start` on that can all stand after the
    /// last of them (nothing up to there reads one), and the place after it.
    fn selects_on(&self, body: &[u32], start: usize, cond: V) -> (Vec<u32>, usize) {
        let mut selects = vec![body[start]];
        let mut end = start + 1;
        for (n, &i) in body.iter().enumerate().skip(start + 1).take(MAX_SCAN) {
            let op = &self.insts[i as usize].op;
            let mut reads_one = false;
            for_each_operand(op, |v| reads_one |= matches!(v, V::Inst(u) if selects.contains(&u)));
            if reads_one {
                break;
            }
            if matches!(op, Op::Select(c, ..) if *c == cond) {
                selects.push(i);
                end = n + 1;
            }
        }
        (selects, end)
    }

    /// The instructions of `body` that only the `when` side of `selects`
    /// reads and that may move to its end.
    fn arm(
        &self,
        body: &[u32],
        selects: &[u32],
        when: bool,
        uses: &[u32],
        effects: &[Effect],
    ) -> Option<Arm> {
        let mut read: HashMap<u32, u32> = HashMap::new();
        for &s in selects {
            let inst = &self.insts[s as usize];
            // What a join may hold.
            if !matches!(self.types[inst.ty.0 as usize], TypeDef::Int(_) | TypeDef::Float | TypeDef::Half) {
                return None;
            }
            let Op::Select(_, t, f) = inst.op else { return None };
            if let V::Inst(i) = if when { t } else { f } {
                *read.entry(i).or_default() += 1;
            }
        }
        let mut arm = Arm::default();
        let mut stored = false;
        for &i in body.iter().rev().take(MAX_SCAN) {
            let class = self.class(effects, i);
            stored |= class == Effect::Writes;
            // Every reader is in the arm already (the walk goes backwards).
            if read.get(&i) != Some(&uses[i as usize]) || (stored && class == Effect::Reads) {
                continue;
            }
            let Some(c) = self.arm_cost(i) else { continue };
            arm.cost += c;
            arm.textures += u32::from(c == TEXTURE);
            arm.reads += u32::from(class == Effect::Reads);
            arm.insts.push(i);
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(u) = v {
                    *read.entry(u).or_default() += 1;
                }
            });
        }
        arm.insts.reverse();
        Some(arm)
    }

    /// What running `i` costs, about; `None`: it may not move (it has an
    /// effect, reads other lanes, takes a derivative, or is not known).
    pub(super) fn arm_cost(&self, i: u32) -> Option<u32> {
        let (f, args) = match &self.insts[i as usize].op {
            Op::Bin(Bin::SDiv | Bin::UDiv | Bin::URem, ..) => return Some(2),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => {
                return Some(1);
            }
            Op::Load(_) => return Some(2),
            Op::Call(f, args) => (*f as usize, args),
            _ => return None,
        };
        let name = self.funcs[f].name.strip_prefix("dx.op.")?;
        Some(match name.split('.').next()? {
            // The level or the gradients are given: no implicit derivative.
            "textureLoad" | "sampleLevel" | "sampleGrad" | "sampleCmpLevelZero" | "textureGather"
            | "textureGatherCmp" => TEXTURE,
            "rawBufferLoad" | "bufferLoad" => 4,
            "cbufferLoadLegacy" | "dot2" | "dot3" | "dot4" => 2,
            // The opcode says which: 83 to 86 are the derivatives.
            "unary" => match self.int_k(*args.first()?)?.1 {
                83..=86 => return None,
                12..=25 => 2,
                _ => 1,
            },
            "createHandleFromBinding" | "createHandleFromHeap" | "annotateHandle" | "getDimensions"
            | "binary" | "tertiary" | "unaryBits" | "isSpecialFloat" | "legacyF16ToF32"
            | "legacyF32ToF16" => 1,
            _ => return None,
        })
    }

    /// Splits `b` after the gate's selects; returns the arm and the join.
    fn split_arm(&mut self, b: usize, gate: Gate) -> (usize, usize) {
        let (arm, join) = (self.new_block(), self.new_block());
        let mut body = std::mem::take(&mut self.blocks[b].body);
        self.blocks[join].body = body.split_off(gate.end);
        let gone: HashSet<u32> = gate.moved.iter().chain(&gate.selects).copied().collect();
        body.retain(|i| !gone.contains(i));
        self.blocks[b].body = body;
        self.blocks[arm].body = gate.moved;
        self.blocks[arm].term = Some(Term::Br(join));
        let term = self.blocks[b].term.take();
        // `join` ends as `b` did: the joins behind it name it now.
        let mut after = successors(term).to_vec();
        after.dedup();
        for s in after {
            for n in 0..self.blocks[s].phis.len() {
                let p = self.blocks[s].phis[n] as usize;
                if let Op::Phi(incoming) = &mut self.insts[p].op {
                    incoming.iter_mut().filter(|x| x.1 == b).for_each(|x| x.1 = join);
                }
            }
        }
        self.blocks[join].term = term;
        let (yes, no) = if gate.when { (arm, join) } else { (join, arm) };
        self.blocks[b].term = Some(Term::CondBr(gate.cond, yes, no));
        for &s in &gate.selects {
            if let Op::Select(_, t, f) = self.insts[s as usize].op {
                let (taken, other) = if gate.when { (t, f) } else { (f, t) };
                self.insts[s as usize].op = Op::Phi(vec![(taken, arm), (other, b)]);
            }
        }
        self.blocks[join].phis = gate.selects;
        (arm, join)
    }
}

/// [`Module::arm_cost`] of a texture read.
pub(super) const TEXTURE: u32 = 10;

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Term, V, pred};

    /// What a small program is made of: reads, writes, a look at other lanes.
    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let (rty, wty) = (m.func_ty(i32t, vec![i32t, i32t]), m.func_ty(void, vec![i32t, i32t]));
        let reads = m.function("dx.op.rawBufferLoad.test", rty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.rawBufferStore.test", wty, None, false);
        let b = m.new_block();
        Kit { m, b, reads, writes }
    }

    /// Eight reads in a row that one side of two selects wants; between, a
    /// store if `store`; and read past the selects too if `shared`.
    fn build(store: bool, shared: bool, when: bool) -> (usize, Module) {
        let mut k = kit();
        let zero = k.m.i32(0);
        let old = k.m.call(k.b, k.reads, vec![zero, zero]);
        let c = k.m.cmp(k.b, pred::NE, old, zero);
        let mut x = old;
        for n in 1..9 {
            let at = k.m.i32(n);
            x = k.m.call(k.b, k.reads, vec![x, at]);
        }
        if store {
            k.m.call(k.b, k.writes, vec![zero, zero]);
        }
        let y = k.m.bin(k.b, Bin::Add, x, x);
        let (a, b) = if when {
            (k.m.select(k.b, c, x, old), k.m.select(k.b, c, y, zero))
        } else {
            (k.m.select(k.b, c, old, x), k.m.select(k.b, c, zero, y))
        };
        let one = k.m.i32(1);
        k.m.call(k.b, k.writes, vec![one, a]);
        k.m.call(k.b, k.writes, vec![one, b]);
        if shared {
            k.m.call(k.b, k.writes, vec![one, x]);
        }
        k.m.terminate(k.b, Term::Ret);
        let gates = k.m.guard_arms();
        k.m.write();
        (gates, k.m)
    }

    #[test]
    fn work_one_side_reads_goes_behind_a_branch() {
        for when in [true, false] {
            let (gates, m) = build(false, false, when);
            assert_eq!((gates, m.blocks.len()), (1, 3));
            assert_eq!((m.blocks[1].body.len(), m.blocks[2].phis.len()), (9, 2));
            assert_eq!(m.blocks[0].body.len(), 2, "the condition and what it reads stay");
            // Past a store no read moves; and what others read stays.
            assert_eq!(build(true, false, when).0, 0);
            assert_eq!(build(false, true, when).0, 0);
        }
    }

    /// A derivative, a look at other lanes and an implicit level never move,
    /// nor does a barrier or anything read before it.
    #[test]
    fn work_that_looks_at_other_lanes_stays() {
        for (name, code, attr) in [
            ("dx.op.unary.f32", 83, Some(Attr::ReadOnly)),
            ("dx.op.waveReadLaneFirst.i32", 118, Some(Attr::ReadOnly)),
            ("dx.op.sample.f32", 60, Some(Attr::ReadOnly)),
            ("dx.op.barrier", 80, None),
        ] {
            let mut k = kit();
            let i32t = k.m.int(32);
            let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
            let f = k.m.function(name, fty, attr, false);
            let (zero, code) = (k.m.i32(0), k.m.i32(code));
            let old = k.m.call(k.b, k.reads, vec![zero, zero]);
            let c = k.m.cmp(k.b, pred::NE, old, zero);
            let before = k.m.call(k.b, k.reads, vec![old, old]);
            let x = k.m.call(k.b, f, vec![code, before]);
            let r = k.m.select(k.b, c, x, old);
            k.m.call(k.b, k.writes, vec![zero, r]);
            k.m.terminate(k.b, Term::Ret);
            let body = k.m.blocks[k.b].body.clone();
            k.m.guard_arms_told(1, &mut Vec::new());
            assert_eq!(k.m.blocks[k.b].body, body, "{name}");
        }
    }
}
