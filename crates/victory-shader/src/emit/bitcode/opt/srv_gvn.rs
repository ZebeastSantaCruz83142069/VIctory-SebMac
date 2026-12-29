//! `Options::srv_gvn` (mac, `VICTORY_SRV_GVN=1`): within a block, a read of a
//! place read before gives that read's value although the program stored to
//! group memory, or gave an output, between the two.
//!
//! Mac: the idea is Florida's (codeberg.org/RobinWithoutBatman/
//! florida-driving-sim, v0.9.1, GPL-3.0-or-later), `emit/bitcode/opt.rs`,
//! `SRV_GVN`, a part of its [`super::LOADS`]. Written anew as a pass of its
//! own, since the owner's clean-up has neither `LOADS` nor `REUSE`:
//! - only reads of buffers and textures: group memory and what other lanes
//!   hold are left alone;
//! - two reads are of one place where what they are made of is, however often
//!   it was made ([`Module::numbered`]): without `REUSE` a view's handle is made
//!   again for every read;
//! - a store to group memory, or an output, changes no buffer. Everything else
//!   that has an effect forgets every read, but for a barrier of group memory
//!   alone, past which a view the program can only read through still shows
//!   what it did;
//! - a texture read that asks the neighbours (`sample`, `calculateLOD`) is
//!   left alone.

use std::collections::HashMap;

use super::super::{Bin, Const, Module, Op, Term, TypeDef, V};
use super::{Effect, Key, map_operands, resolve};

/// What an instruction with an effect leaves of the reads before it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Leaves {
    All,
    /// Those through views the program can only read through.
    ReadOnly,
    None,
}

impl Module {
    /// Gives repeated reads their first one's value. How many, and how many of
    /// them past something [`super::LOADS`] would have stopped at.
    pub(crate) fn srv_gvn(&mut self) -> (usize, usize) {
        if self.blocks.is_empty() {
            return (0, 0);
        }
        let effects = self.effects();
        let order = self.dominator_tree().order;
        let same = self.numbered(&effects, &order);
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let (mut found, mut past) = (0, 0);
        for &b in &order {
            // By what is read: the first read, whether its view is read-only,
            // and how many effects came before it.
            let mut reads: HashMap<Key, (V, bool, usize)> = HashMap::new();
            let mut stops = 0;
            for &i in &self.blocks[b].body {
                match self.class(&effects, i) {
                    Effect::Reads => {
                        let Some((key, read_only)) = self.place_read(i, &same) else { continue };
                        if let Some(&(first, _, at)) = reads.get(&key) {
                            repl[i as usize] = Some(first);
                            found += 1;
                            past += usize::from(at != stops);
                        } else {
                            reads.insert(key, (V::Inst(i), read_only, stops));
                        }
                    }
                    Effect::Writes => {
                        stops += 1;
                        match self.leaves(i) {
                            Leaves::All => {}
                            Leaves::ReadOnly => reads.retain(|_, r| r.1),
                            Leaves::None => reads.clear(),
                        }
                    }
                    Effect::Pure | Effect::Lanes => {}
                }
            }
        }
        if found == 0 {
            return (0, 0);
        }
        for &b in &order {
            let blk = &mut self.blocks[b];
            blk.body.retain(|&i| repl[i as usize].is_none());
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut self.insts[i as usize].op, |v| resolve(&repl, v));
            }
            if let Some(Term::CondBr(c, ..)) = &mut blk.term {
                *c = resolve(&repl, *c);
            }
        }
        (found, past)
    }

    /// For each instruction the first in `order` that is made the same way of
    /// the same values, all without an effect: where both are defined, they
    /// have one value.
    fn numbered(&self, effects: &[Effect], order: &[usize]) -> Vec<V> {
        let mut same: Vec<V> = (0..self.insts.len() as u32).map(V::Inst).collect();
        let mut known: HashMap<Key, V> = HashMap::new();
        for &b in order {
            for &i in &self.blocks[b].body {
                if self.class(effects, i) == Effect::Pure
                    && let Some(key) = self.key_of(i, &same)
                {
                    same[i as usize] = *known.entry(key).or_insert(V::Inst(i));
                }
            }
        }
        same
    }

    /// [`Module::key`] of the values `same` has for `i`'s.
    pub(super) fn key_of(&self, i: u32, same: &[V]) -> Option<Key> {
        let of = |v: V| if let V::Inst(j) = v { same[j as usize] } else { v };
        Some(match self.key(i)? {
            // (Either way round, by the values they stand for.)
            Key::Bin(op, a, b) => {
                let either = matches!(self.insts[i as usize].op, Op::Bin(Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, ..)) && self.int_bits(self.insts[i as usize].ty).is_some();
                let (a, b) = (of(a), of(b));
                if either && b < a { Key::Bin(op, b, a) } else { Key::Bin(op, a, b) }
            }
            Key::Cast(op, ty, v) => Key::Cast(op, ty, of(v)),
            Key::Cmp(p, a, b) => Key::Cmp(p, of(a), of(b)),
            Key::Select(c, t, f) => Key::Select(of(c), of(t), of(f)),
            Key::Extract(v, n) => Key::Extract(of(v), n),
            Key::Call(f, args) => Key::Call(f, args.into_iter().map(of).collect()),
            Key::Gep(ty, p, idx) => Key::Gep(ty, of(p), idx.into_iter().map(of).collect()),
            Key::Load(p) => Key::Load(of(p)),
        })
    }

    /// What the read `i` reads, and whether through a view the program can
    /// only read through; `None` for one that is left alone.
    fn place_read(&self, i: u32, same: &[V]) -> Option<(Key, bool)> {
        let name = self.op_name(i)?;
        if !["rawBufferLoad.", "bufferLoad.", "textureLoad.", "sampleLevel.", "sampleCmpLevelZero.", "sampleGrad.", "textureGather.", "textureGatherCmp."].iter().any(|k| name.starts_with(k)) {
            return None;
        }
        let Op::Call(_, args) = &self.insts[i as usize].op else { return None };
        Some((self.key_of(i, same)?, self.read_only_view(args.get(1).copied()?)))
    }

    /// Whether `h` is a view annotated as one that is only read (its
    /// properties' bit 12 says that it is written).
    pub(super) fn read_only_view(&self, h: V) -> bool {
        let V::Inst(i) = h else { return false };
        let Op::Call(_, args) = &self.insts[i as usize].op else { return false };
        if self.op_name(i) != Some("annotateHandle") {
            return false;
        }
        let Some(&V::Const(c)) = args.get(2) else { return false };
        let Const::Aggregate(fields) = &self.consts[c as usize].1 else { return false };
        fields.first().and_then(|&f| self.int_value(V::Const(f))).is_some_and(|kind| kind & 0x1000 == 0)
    }

    fn leaves(&self, i: u32) -> Leaves {
        let group = |p: V| matches!(self.types[self.type_of(p).0 as usize], TypeDef::Ptr(_, 3));
        match &self.insts[i as usize].op {
            Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) if group(*p) => Leaves::All,
            Op::Call(_, args) => match self.op_name(i) {
                Some(n) if n.starts_with("storeOutput.") => Leaves::All,
                // (1: the group's threads meet; 8: group memory. 2 and 4 are
                // the buffers'.)
                Some("barrier") if args.get(1).and_then(|&m| self.int_value(m)).is_some_and(|m| m & !9 == 0) => Leaves::ReadOnly,
                _ => Leaves::None,
            },
            _ => Leaves::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V};
    use super::super::check;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Between {
        Nothing,
        GroupStore,
        GroupBarrier,
        BufferBarrier,
        BufferStore,
        Output,
        Unknown,
    }

    /// Two reads of one place, each with a handle and an address of its own,
    /// and `between` them; both are stored.
    fn program(between: Between, written: bool, other: bool) -> Module {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let mut function = |name: &str, ret, args: Vec<_>, attr| {
            let ty = m.func_ty(ret, args);
            m.ptr(ty);
            m.function(name, ty, Some(attr), false)
        };
        let read = function("dx.op.rawBufferLoad.i32", i32t, vec![i32t; 3], Attr::ReadOnly);
        let input = function("dx.op.threadId.i32", i32t, vec![i32t; 2], Attr::ReadNone);
        let store = function("dx.op.rawBufferStore.i32", void, vec![i32t; 3], Attr::NoUnwind);
        let output = function("dx.op.storeOutput.i32", void, vec![i32t; 2], Attr::NoUnwind);
        let unknown = function("dx.op.somethingNew.i32", void, vec![i32t], Attr::NoUnwind);
        let barrier = function("dx.op.barrier", void, vec![i32t; 2], Attr::NoDuplicate);
        let properties = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ty = m.func_ty(i32t, vec![i32t, i32t, properties]);
        m.ptr(ty);
        let annotate = m.function("dx.op.annotateHandle", ty, Some(Attr::ReadNone), false);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let array = m.array(4, i32t);
        let lds = m.global("lds", array, 3);
        let b = m.new_block();
        let k: Vec<V> = (0..10).map(|n| m.i32(n)).collect();
        let [c80, c93, c139, c140, c216, kind] = [80, 93, 139, 140, 216, if written { 11 | 1 << 12 } else { 11 }].map(|n| m.i32(n));
        let kind = m.aggregate(properties, &[kind, k[0]]);
        let id = m.call(b, input, vec![c93, k[0]]);
        let mut values = Vec::new();
        for n in 0..2 {
            let handle = m.call(b, annotate, vec![c216, k[3], kind]);
            let by = m.i32(if other && n == 1 { 32 } else { 16 });
            // (The sum the other way round.)
            let at = m.bin(b, Bin::Mul, id, by);
            let at = if n == 0 { m.bin(b, Bin::Add, at, k[4]) } else { m.bin(b, Bin::Add, k[4], at) };
            values.push(m.call(b, read, vec![c139, handle, at]));
            if n == 1 {
                break;
            }
            match between {
                Between::Nothing => {}
                Between::GroupStore => {
                    let p = m.element(b, lds, k[1]);
                    m.store(b, p, values[0]);
                }
                Between::GroupBarrier => {
                    m.call(b, barrier, vec![c80, k[9]]);
                }
                Between::BufferBarrier => {
                    let all = m.i32(11);
                    m.call(b, barrier, vec![c80, all]);
                }
                Between::BufferStore => {
                    m.call(b, store, vec![c140, k[5], values[0]]);
                }
                Between::Output => {
                    m.call(b, output, vec![k[5], values[0]]);
                }
                Between::Unknown => {
                    m.call(b, unknown, vec![k[5]]);
                }
            }
        }
        for v in values {
            m.call(b, store, vec![c140, k[6], v]);
        }
        m.terminate(b, Term::Ret);
        m
    }

    fn reads(m: &Module) -> usize {
        m.blocks[0].body.iter().filter(|&&i| matches!(m.insts[i as usize].op, Op::Call(..)) && m.op_name(i) == Some("rawBufferLoad.i32")).count()
    }

    #[test]
    fn a_read_is_not_made_again_past_group_memory() {
        use Between::*;
        for (between, written, want) in [
            (Nothing, false, (1, 0)),
            (Nothing, true, (1, 0)),
            (GroupStore, false, (1, 1)),
            (GroupStore, true, (1, 1)),
            (Output, true, (1, 1)),
            (GroupBarrier, false, (1, 1)),
            // Another thread may have written it, or this one, or who knows.
            (GroupBarrier, true, (0, 0)),
            (BufferBarrier, false, (0, 0)),
            (BufferStore, false, (0, 0)),
            (Unknown, false, (0, 0)),
        ] {
            let mut m = program(between, written, false);
            assert_eq!(m.srv_gvn(), want, "{between:?} {written}");
            assert_eq!(reads(&m), 2 - want.0);
            assert_eq!(check::ssa(&m), Ok(()));
            // Another place is another read.
            assert_eq!(program(between, written, true).srv_gvn(), (0, 0));
        }
    }
}
