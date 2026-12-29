//! [`FIRST`](super::FIRST): a read of the wave's first lane of what every lane holds alike is the lane's own value.
//!
//! The console's compiler keeps much that is the same in every lane in a vector register (a field of a constant buffer
//! or of a record at a constant place, which only a vector load reads) and takes it back with `v_readfirstlane_b32`:
//! the number of a texture in the heap, above all. The lowering makes a wave operation of each, and in a pixel program
//! a test for a helper lane and a select besides. A value made of the draw's constants alone can be worked out once
//! for the whole draw by the host's compiler, but not across a wave operation.
//!
//! Exact: where all lanes that run the read hold the same value ([`super::same`]: made of constants, of what the
//! program cannot write, and of arithmetic on them, whichever way a lane came), the first lane's is a lane's own. A
//! helper lane had its own before, too. Any other read stays.
//!
//! From the archive of 25 December 2026 (its patch 5 of 8, there bit 256), whose idea is notmytempo's (a bit in the
//! lowering, `emit/bitcode/opt.rs`) and WinMac bfe524b's (GPL-3.0-or-later).

use std::collections::HashSet;

use super::super::{Module, Op, Term, V};
use super::need::Need;
use super::same::Same;
use super::{map_operands, resolve};

impl Module {
    /// The pass of the module notes. Returns how many such reads went.
    pub(crate) fn own_first_lanes(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let mut firsts: Vec<(usize, u32, V)> = Vec::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && self.funcs[*f as usize].name.starts_with("dx.op.waveReadLaneFirst.")
                    && let Some(&x) = args.get(1)
                {
                    firsts.push((b, i, x));
                }
            }
        }
        if firsts.is_empty() {
            return 0;
        }
        let own: Vec<(u32, V)> = {
            let stored = self.stored(&effects);
            let mut n = Need::new(self, &tree);
            let mut same = Same { n: &mut n, tree: &tree, effects: &effects, slots: HashSet::new(), lanes: false, stored };
            firsts.into_iter().filter(|&(b, _, x)| same.is(x, b, Vec::new())).map(|(_, i, x)| (i, x)).collect()
        };
        if own.is_empty() {
            return 0;
        }
        let mut is: Vec<Option<V>> = vec![None; self.insts.len()];
        for &(i, x) in &own {
            is[i as usize] = Some(x);
        }
        // Every reader gets the value itself, and with it goes the select a helper lane had its own by.
        for &b in &tree.order {
            for k in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[k] as usize;
                map_operands(&mut self.insts[i].op, |v| resolve(&is, v));
                if let Op::Select(_, x, y) = self.insts[i].op
                    && x == y
                    && is[i].is_none()
                {
                    is[i] = Some(x);
                }
            }
        }
        self.replace_all(&is);
        own.len()
    }

    /// Takes the instructions `is` has another value for out of the blocks, and gives that to all that read them.
    pub(super) fn replace_all(&mut self, is: &[Option<V>]) {
        let (blocks, insts) = (&mut self.blocks, &mut self.insts);
        for blk in blocks {
            blk.body.retain(|&i| is[i as usize].is_none());
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(is, v));
            }
            if let Some(Term::CondBr(c, ..)) = &mut blk.term {
                *c = resolve(is, *c);
            }
        }
    }
}
