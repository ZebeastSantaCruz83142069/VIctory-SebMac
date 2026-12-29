//! `Options::barrier_pairs` (mac, `VICTORY_BARRIER_PAIRS=1`): two barriers of a
//! block with no memory touched between them are one, which does what both did.
//!
//! What is before the first and what is after the second is kept apart by the
//! second as well, and nothing in between has an order to keep: only
//! arithmetic, which no other thread sees. The one left is the second, with
//! the modes of both (a mode is a set of what it orders). Anything read or
//! written between the two, of any memory, or asked of other lanes, and both
//! stay.
//!
//! Mac: that such pairs are worth looking for is HybridMac's thought (bobaknabe,
//! GPL-3.0, its `BAR_FUSE`); this is written anew.

use super::super::{Module, Op, V};
use super::Effect;

impl Module {
    /// Joins such pairs. How many barriers went.
    pub(crate) fn barrier_pairs(&mut self) -> usize {
        let Some(&barrier) = self.func_ids.get("dx.op.barrier") else { return 0 };
        let effects = self.effects();
        let mut gone = 0;
        for b in 0..self.blocks.len() {
            // The barrier nothing has touched memory since, and its mode.
            let mut open: Option<(u32, i64)> = None;
            let mut drop = Vec::new();
            for at in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[at];
                let mode = match &self.insts[i as usize].op {
                    Op::Call(f, args) if *f == barrier => args.get(1).and_then(|&mode| self.int_value(mode)),
                    _ => {
                        if self.class(&effects, i) != Effect::Pure {
                            open = None;
                        }
                        continue;
                    }
                };
                let Some(mode) = mode else {
                    open = None;
                    continue;
                };
                let both = open.map_or(mode, |(_, before)| before | mode);
                if let Some((before, _)) = open {
                    drop.push(before);
                }
                if both != mode {
                    let both: V = self.i32(both as u32);
                    if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                        args[1] = both;
                    }
                }
                open = Some((i, both));
            }
            gone += drop.len();
            self.blocks[b].body.retain(|i| !drop.contains(i));
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term};
    use super::super::check;

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Between {
        Sum,
        GroupLoad,
        GroupStore,
        BufferRead,
        BufferStore,
        Lanes,
        NextBlock,
    }

    /// A store to group memory, a barrier for each of `modes` with `between` the
    /// first two, and a load of it that is stored to a buffer.
    fn program(modes: &[u32], between: Between) -> Module {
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
        let lanes = function("dx.op.waveReadLaneFirst.i32", i32t, vec![i32t; 2], Attr::NoUnwind);
        let barrier = function("dx.op.barrier", void, vec![i32t; 2], Attr::NoDuplicate);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let array = m.array(4, i32t);
        let lds = m.global("lds", array, 3);
        let mut b = m.new_block();
        let [c0, c1, c80, c93, c117, c139, c140] = [0, 1, 80, 93, 117, 139, 140].map(|n| m.i32(n));
        let id = m.call(b, input, vec![c93, c0]);
        let place = m.element(b, lds, c1);
        m.store(b, place, id);
        let mut sum = id;
        for (n, mode) in modes.iter().enumerate() {
            let mode = m.i32(*mode);
            m.call(b, barrier, vec![c80, mode]);
            if n > 0 {
                continue;
            }
            let v = match between {
                Between::Sum => m.bin(b, Bin::Add, id, c1),
                Between::GroupLoad => m.load(b, place),
                Between::GroupStore => {
                    m.store(b, place, c1);
                    c1
                }
                Between::BufferRead => m.call(b, read, vec![c139, c0, c0]),
                Between::BufferStore => {
                    m.call(b, store, vec![c140, c1, id]);
                    c1
                }
                Between::Lanes => m.call(b, lanes, vec![c117, id]),
                Between::NextBlock => {
                    let next = m.new_block();
                    m.terminate(b, Term::Br(next));
                    b = next;
                    c1
                }
            };
            sum = m.bin(b, Bin::Add, sum, v);
        }
        let got = m.load(b, place);
        sum = m.bin(b, Bin::Add, sum, got);
        m.call(b, store, vec![c140, c0, sum]);
        m.terminate(b, Term::Ret);
        m
    }

    /// The modes of the barriers left.
    fn modes(m: &Module) -> Vec<i64> {
        let body = m.blocks.iter().flat_map(|b| &b.body);
        body.filter_map(|&i| match &m.insts[i as usize].op {
            Op::Call(_, args) if m.op_name(i) == Some("barrier") => m.int_value(args[1]),
            _ => None,
        })
        .collect()
    }

    #[test]
    fn two_barriers_with_nothing_between_are_one() {
        for (old, new) in [(vec![9], vec![9]), (vec![9, 9], vec![9]), (vec![11, 9], vec![11]), (vec![9, 2], vec![11]), (vec![1, 8, 2], vec![11])] {
            let mut m = program(&old, Between::Sum);
            assert_eq!(m.barrier_pairs(), old.len() - new.len(), "{old:?}");
            assert_eq!(modes(&m), new, "{old:?}");
            assert_eq!(check::ssa(&m), Ok(()));
            assert_eq!(m.barrier_pairs(), 0);
        }
    }

    /// Memory, whose ever, or other lanes between them: both have something to do.
    #[test]
    fn two_barriers_with_something_between_stay() {
        use Between::*;
        for between in [GroupLoad, GroupStore, BufferRead, BufferStore, Lanes, NextBlock] {
            let mut m = program(&[9, 9], between);
            assert_eq!(m.barrier_pairs(), 0, "{between:?}");
            assert_eq!(modes(&m), [9, 9], "{between:?}");
        }
        // The second pair of three.
        let mut m = program(&[9, 9, 9], GroupStore);
        assert_eq!((m.barrier_pairs(), modes(&m)), (1, vec![9, 9]));
    }
}
