//! Mac ([`Mac::mesh_pull_once`], `emit::Options::mesh_pull_once`): a mesh
//! program's compute form writes each thread's primitive to the scratch ring
//! once.
//!
//! Without it every thread first writes the primitive no one may export (the
//! group's first vertex thrice, no area) in the entry block, and the export
//! writes over it: two stores of 12 bytes a thread where one stays. The
//! title's programs have two exports each, one on either side of a branch
//! that leads past one to the other.
//!
//! Here an export only makes its word (three 9-bit indices ten bits apart;
//! bit 31: culled) the thread's, a value that starts as a culled one and is
//! joined where ways meet. The store is made where no export is ahead of the
//! thread any more: at the start of a block that every way comes to from
//! the blocks up to there (the title's: where the two sides meet), else on
//! the edge out of them, at the program's end or where the loop limit stops
//! the lane. No way leads back to an export from there, so every thread
//! stores its primitive exactly once, the last it exported or the culled one:
//! what the ring holds without the option.
use super::*;

#[cfg(test)]
thread_local! {
    /// Stores of a primitive's indices this thread's last pulled translation
    /// has, for the tests.
    pub(crate) static STORES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The word of a primitive that is culled.
const CULLED: u32 = 1 << 31;

/// Where the word is carried and where it is stored, by IR block.
#[derive(Debug)]
struct Plan {
    /// Has an export or has one ahead: the word is carried through it.
    carries: Vec<bool>,
    /// Does not, and is entered from blocks that do alone: stores it first.
    stores: Vec<bool>,
}

/// The plan for `count` blocks with exports in `sites`, `preds` being a
/// block's (none for a block nothing reaches).
fn plan<P: Iterator<Item = usize>>(sites: &[usize], count: usize, preds: impl Fn(usize) -> P) -> Plan {
    let mut carries = vec![false; count];
    let mut next = sites.to_vec();
    while let Some(b) = next.pop() {
        if !std::mem::replace(&mut carries[b], true) {
            next.extend(preds(b));
        }
    }
    let stores = (0..count)
        .map(|b| {
            let mut from = preds(b).peekable();
            !carries[b] && from.peek().is_some() && from.all(|q| carries[q])
        })
        .collect();
    Plan { carries, stores }
}

impl Plan {
    /// Whether the edge from `from` to `to` stores the word itself.
    fn edge_stores(&self, from: usize, to: usize) -> bool {
        self.carries[from] && !self.carries[to] && !self.stores[to]
    }
}

/// The thread's primitive on its way to its one store.
#[derive(Debug)]
pub(super) struct Once {
    plan: Plan,
    /// The word in the block at hand.
    word: V,
    /// By IR block: the word at its end, where it is carried.
    out: Vec<Option<V>>,
    /// The words joined, each with its IR block.
    phis: Vec<(V, usize)>,
}

impl Lower<'_> {
    /// At the program's start: whether each primitive is written once. If
    /// not (a program that exports none), the caller writes the empty one.
    pub(super) fn pull_once_begin(&mut self) -> bool {
        if !self.x.mac.mesh_pull_once {
            return false;
        }
        let (p, block) = (self.x.p, &self.block);
        let sites: Vec<usize> =
            self.exports.iter().filter(|(s, e)| e.target == Target::Primitive && block[s.0].is_some()).map(|(s, _)| s.0).collect();
        if sites.is_empty() {
            return false;
        }
        let count = p.blocks.len();
        let plan = plan(&sites, count, |b| p.blocks[b].preds.iter().copied().filter(move |&q| block[q].is_some()));
        let word = self.s.m.i32(CULLED);
        self.pull_once = Some(Once { plan, word, out: vec![None; count], phis: Vec::new() });
        // (In the entry block, for wherever the store is made.)
        self.pull_base();
        true
    }

    /// At the start of IR block `b`, after its values' joins: the word
    /// there, from its reachable predecessors `preds`.
    pub(super) fn pull_once_enter(&mut self, b: usize, preds: &[usize]) {
        let Some(once) = &mut self.pull_once else { return };
        let stores = once.plan.stores[b];
        if !once.plan.carries[b] && !stores {
            return;
        }
        match *preds {
            // The entry: the culled one.
            [] => {}
            [q] => once.word = once.out[q].expect("a carrying block comes first"),
            _ => {
                let phi = self.s.m.phi(self.cur, self.s.t.i32);
                once.word = phi;
                once.phis.push((phi, b));
            }
        }
        if stores {
            self.pull_once_store(self.cur);
        }
    }

    /// An export of the primitive `word`, in the lanes of `guard`.
    pub(super) fn pull_once_export(&mut self, word: V, guard: Option<V>) {
        let c = self.cur;
        let once = self.pull_once.as_mut().expect("asked for");
        once.word = match guard {
            Some(g) => self.s.m.select(c, g, word, once.word),
            None => word,
        };
    }

    /// At the end of IR block `b`, before its exit: keeps the word, for the
    /// blocks after it.
    pub(super) fn pull_once_leave(&mut self, b: usize) {
        if let Some(once) = self.pull_once.as_mut().filter(|o| o.plan.carries[b]) {
            once.out[b] = Some(once.word);
        }
    }

    /// On the edge from IR block `from` (the one at hand) to `to`, whose
    /// DXIL block, or else the last before it, is `via`: the store, if it is
    /// the edge's.
    pub(super) fn pull_once_edge(&mut self, from: usize, to: usize, via: usize) {
        if self.pull_once.as_ref().is_some_and(|o| o.plan.edge_stores(from, to)) {
            self.pull_once_store(via);
        }
    }

    /// At the program's end in IR block `b`: the store, if none was made.
    pub(super) fn pull_once_end(&mut self, b: usize) {
        if self.pull_once.as_ref().is_some_and(|o| o.plan.carries[b]) {
            self.pull_once_store(self.cur);
        }
    }

    /// The block a lane the loop limit stops at the end of IR block `b`
    /// leaves through, if its primitive is not stored there.
    pub(super) fn pull_once_abort(&mut self, b: usize) -> Option<usize> {
        self.pull_once.as_ref().filter(|o| o.plan.carries[b])?;
        let a = self.s.m.new_block();
        self.pull_once_store(a);
        self.s.m.terminate(a, Term::Ret);
        Some(a)
    }

    /// The words' joins, once every block is made.
    pub(super) fn pull_once_fill(&mut self) {
        let Some(once) = &mut self.pull_once else { return };
        for (phi, b) in std::mem::take(&mut once.phis) {
            let mut incoming = Vec::new();
            for &q in &self.x.p.blocks[b].preds {
                let Some(end) = self.tail[q] else { continue };
                let via = self.edges.get(&(q, b)).copied().unwrap_or(end);
                incoming.push((once.out[q].expect("a carrying block"), via));
            }
            self.s.m.set_phi(phi, incoming);
        }
    }

    /// The word at hand to the ring, at the end of DXIL block `c`.
    fn pull_once_store(&mut self, c: usize) {
        let word = self.pull_once.as_ref().expect("asked for").word;
        let first = self.pull_base().3;
        let z = self.s.m.i32(0);
        let culled = self.s.m.cmp(c, pred::SLT, word, z);
        let mut indices = [first; 3];
        for (k, slot) in (0..).zip(&mut indices) {
            let (shift, mask) = (self.s.m.i32(10 * k), self.s.m.i32(0x1FF));
            let i = self.s.m.bin(c, Bin::LShr, word, shift);
            let i = self.s.m.bin(c, Bin::And, i, mask);
            let i = self.s.m.select(c, culled, z, i);
            *slot = self.s.m.bin(c, Bin::Add, first, i);
        }
        let saved = std::mem::replace(&mut self.cur, c);
        self.pull_indices(indices);
        self.cur = saved;
    }
}

#[cfg(test)]
mod tests {
    use super::{Plan, STORES, plan};
    use crate::ShaderError;
    use crate::emit::{HostShader, Options, pull_parts, test_programs};

    type Make = fn(f32, Options) -> Result<HostShader, ShaderError>;

    /// The form binds what the plain one does, has its vertex program and is
    /// another program; it has one store of a primitive where the plain one
    /// has one and one for each export, and more only where the loop limit
    /// can stop a lane before it or ways past the last export meet others.
    /// Without `mesh_pull` the option does nothing.
    #[test]
    fn a_form_that_writes_once_binds_as_the_plain_one() {
        let plain = Options { mesh_pull: true, ..Default::default() };
        for (name, make, stores) in [
            ("all", test_programs::mesh as Make, (2, 1)),
            ("a branch", test_programs::mesh_branching_past_the_primitive, (2, 1)),
            ("a guard", test_programs::mesh_guarding_the_primitive, (2, 1)),
            ("either side", test_programs::mesh_with_a_primitive_on_either_side, (3, 1)),
            // (On two edges and in the block between them.)
            ("a far branch", test_programs::mesh_branching_far_past_the_primitive, (2, 3)),
            ("after a loop", test_programs::mesh_looping_before_the_primitive, (2, 2)),
            ("in a loop", test_programs::mesh_looping_over_the_primitive, (2, 1)),
        ] {
            for merged in [false, true] {
                let plain = Options { mesh_pull_merged: merged, ..plain };
                let a = make(0.5, plain).unwrap();
                let before = STORES.get();
                let b = make(0.5, Options { mesh_pull_once: true, ..plain }).unwrap();
                assert_eq!((before, STORES.get()), stores, "{name}, for a run: {merged}");
                assert_eq!(a.user_data, b.user_data, "{name}");
                assert_eq!((&a.root_srvs, &a.root_uavs, &a.root_cbvs), (&b.root_srvs, &b.root_uavs, &b.root_cbvs), "{name}");
                let ((s, v, c), (os, ov, oc)) = (pull_parts(&a.dxil).unwrap(), pull_parts(&b.dxil).unwrap());
                assert_eq!((s, v), (os, ov), "{name}: one vertex program reads both");
                assert_ne!(c, oc, "{name}, for a run: {merged}");
            }
            let once = Options { mesh_pull_once: true, ..Options::default() };
            assert_eq!(make(0.5, once).unwrap().dxil, make(0.5, Options::default()).unwrap().dxil, "{name}");
        }
    }

    fn plan_of(count: usize, edges: &[(usize, usize)], sites: &[usize]) -> Plan {
        plan(sites, count, |b| edges.iter().filter(move |e| e.1 == b).map(|e| e.0))
    }

    /// The blocks and the edges that store, for the graph with these edges
    /// and exports in `sites`.
    fn stored(count: usize, edges: &[(usize, usize)], sites: &[usize]) -> (Vec<usize>, Vec<(usize, usize)>) {
        let plan = plan_of(count, edges, sites);
        let blocks = (0..count).filter(|&b| plan.stores[b]).collect();
        (blocks, edges.iter().copied().filter(|&(q, b)| plan.edge_stores(q, b)).collect())
    }

    #[test]
    fn the_store_is_where_the_ways_meet() {
        // The only block: at the program's end.
        assert_eq!(stored(1, &[], &[0]), (vec![], vec![]));
        assert_eq!(stored(3, &[(0, 1), (1, 2)], &[1]), (vec![2], vec![]));
        // A branch round it.
        assert_eq!(stored(3, &[(0, 1), (0, 2), (1, 2)], &[1]), (vec![2], vec![]));
        // The title's: past one export to the other, and past that.
        assert_eq!(stored(5, &[(0, 1), (0, 2), (1, 2), (2, 3), (2, 4), (3, 4)], &[1, 3]), (vec![4], vec![]));
        // Out to a block that is come to from after the store too: on the edge.
        assert_eq!(stored(4, &[(0, 1), (0, 3), (1, 2), (2, 3)], &[1]), (vec![2], vec![(0, 3)]));
        // In a loop: past it.
        assert_eq!(stored(4, &[(0, 1), (1, 2), (2, 1), (1, 3)], &[2]), (vec![3], vec![]));
    }

    /// Every way through graphs of all kinds stores exactly once, after the
    /// last export it passes.
    #[test]
    fn every_way_stores_once() {
        let mut seed = 7u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % below
        };
        let (mut looked, mut on_edges) = (0, 0);
        for _ in 0..2000 {
            // Blocks in order, each with one or two ways on (the last: none), some of them back.
            let count = 3 + random(7) as usize;
            let mut edges = Vec::new();
            for b in 0..count - 1 {
                edges.push((b, b + 1));
                if random(3) != 0 {
                    let to = 1 + random(count as u32 - 1) as usize;
                    if to != b + 1 {
                        edges.push((b, to));
                    }
                }
            }
            let sites: Vec<usize> = (0..1 + random(3)).map(|_| random(count as u32) as usize).collect();
            let plan = plan_of(count, &edges, &sites);
            for _ in 0..20 {
                let (mut b, mut stored, mut steps) = (0, 0, 0);
                loop {
                    stored += u32::from(plan.stores[b]);
                    assert!(stored == 0 || !sites.contains(&b), "{edges:?}, {sites:?}: an export after the store");
                    if b == count - 1 || steps == 200 {
                        break;
                    }
                    let on: Vec<_> = edges.iter().filter(|e| e.0 == b).collect();
                    let &&(from, to) = &on[random(on.len() as u32) as usize];
                    let edge = plan.edge_stores(from, to);
                    stored += u32::from(edge);
                    on_edges += u32::from(edge);
                    (b, steps) = (to, steps + 1);
                }
                // (The end, or the loop limit.)
                stored += u32::from(plan.carries[b]);
                assert_eq!(stored, 1, "{edges:?}, {sites:?}");
                looked += 1;
            }
        }
        assert!(looked == 40_000 && on_edges > 100, "{looked} ways, {on_edges} stores on edges");
    }
}
