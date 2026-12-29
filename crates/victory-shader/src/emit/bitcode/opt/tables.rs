//! [`TABLES`](super::TABLES): a place of the host's own tables (`Module::host_tables`: the page table of title memory,
//! the strides of views) is read once, wherever an earlier read of it reaches, not only within a block.
//!
//! Exact: the host writes these tables between frames, and no program stores into them, so what one read gives another
//! gives too, whatever was stored between.
//!
//! The rule is WinMac's (its clean-up bit 32, `TABLES`, 67a7236 by sahib453, GPL-3.0-or-later). There it is a case of
//! `REUSE` and does nothing without that pass. Here it is a pass of its own: which reads are of one place is found by
//! numbering all that has no effect, but only the reads themselves go, so the sums and handles that lead to them are
//! left where they are and no other value is kept for longer. One read's result is: that is the price, to be measured.

use std::collections::HashMap;

use super::super::{Module, Op, V};
use super::{Effect, Key};

impl Module {
    /// Whether instruction `i` reads one of the host's own tables.
    pub(super) fn reads_host_table(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Call(_, args) => args.get(1).is_some_and(|h| self.host_tables.contains(h)),
            _ => false,
        }
    }

    /// The pass of the module notes. Returns how many reads went.
    pub(crate) fn share_host_tables(&mut self) -> usize {
        if self.blocks.is_empty() || self.host_tables.is_empty() {
            return 0;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        // Per instruction: the first that gives its value and reaches it.
        let mut first: Vec<V> = (0..self.insts.len() as u32).map(V::Inst).collect();
        let mut is: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut known: HashMap<Key, V> = HashMap::new();
        let mut gone = 0;
        enum Step {
            Enter(usize),
            Leave(Vec<Key>),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(keys) => {
                    keys.iter().for_each(|k| {
                        known.remove(k);
                    });
                    continue;
                }
            };
            let mut added = Vec::new();
            for &i in &self.blocks[b].body {
                let class = self.class(&effects, i);
                let table = class == Effect::Reads && self.reads_host_table(i);
                // (One of two results that may be fused, and one that may not, are not one.)
                if !(table || class == Effect::Pure) || self.contracts.contains(&i) {
                    continue;
                }
                let Some(key) = self.key_of(i, &first) else { continue };
                match known.get(&key) {
                    Some(&v) => {
                        first[i as usize] = v;
                        if table {
                            is[i as usize] = Some(v);
                            gone += 1;
                        }
                    }
                    None => {
                        known.insert(key.clone(), V::Inst(i));
                        added.push(key);
                    }
                }
            }
            steps.push(Step::Leave(added));
            steps.extend(tree.children[b].iter().rev().map(|&c| Step::Enter(c)));
        }
        if gone != 0 {
            self.replace_all(&is);
        }
        gone
    }
}
