//! Values every lane of a console wave holds alike.
//!
//! The title reads "the first lane's" value (`v_readfirstlane_b32`) of much that every lane holds alike: a constant
//! buffer's field, or arithmetic on one, that its compiler kept in a vector register. In halves such a read is a
//! hand-over ([`super::meet`]). Where every lane that runs it holds the same value, a lane's own is the first lane's.
//!
//! A value is the same in the lanes a set of conditions holds in ([`Same::is`]) when it is made of values that are:
//!
//! - constants, the group's id, handles, and what a hand-over gives (both halves of a wave load the same slots);
//! - what a read-only view gives at such an address, of a buffer in a program that stores to no buffer, of a texture
//!   in one that stores to no texture ([`Stored`]). Two lanes may read at different times, and a view the program can
//!   only read through may be of memory it writes through another (the title's culling programs read and write one
//!   buffer by two descriptors). `lockstep` takes the same care for the scalar loads it lets a group branch on. That
//!   no other program writes there meanwhile is what both rest on. Not seen here: a program that writes the memory
//!   its own constant buffer lies in, or a buffer under a texture it reads (none is known);
//! - arithmetic on them, and a select between them on a condition that is the same, or that the conditions given
//!   settle (the value a lane's EXEC bit guards, asked for in the lanes with that bit);
//! - a join of them where every lane came the same way: the branches since the ways parted are on such conditions too.
//!
//! Not a loop's own joins (lanes may be in different rounds), thread ids, atomics' results, wave operations of a host
//! wave (half a console wave) and the title's group-shared memory.

use std::collections::{HashMap, HashSet};

use super::super::{Const, Module, Op, Term, V, successors};
use super::logic::{Lit, NO_BIT, Node};
use super::need::{Need, arithmetic};
use super::{Effect, Tree};

/// How deep a value is followed.
const DEPTH: u32 = 200;

pub(super) struct Same<'a, 'b> {
    pub n: &'b mut Need<'a>,
    pub tree: &'b Tree,
    pub effects: &'b [Effect],
    /// What the hand-overs load, as far as it is the same for all asked about.
    pub slots: HashSet<u32>,
    /// Whether what one lane handed over is, too ([`Module::lane_reads`]).
    pub lanes: bool,
    /// What the program stores to.
    pub stored: Stored,
}

/// Whether a program has an instruction that writes a buffer, and one that writes a texture. Which one it is cannot be
/// told: two descriptors may be of the same memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stored {
    pub buffers: bool,
    pub textures: bool,
}

/// One question: the block it is asked in, the conditions the lanes asked about have in common, and the answers so far.
pub(super) struct Asked {
    at: usize,
    given: Vec<Lit>,
    known: HashMap<u32, bool>,
}

impl Same<'_, '_> {
    /// Whether all lanes in block `at` in which the conditions `given` hold hold the same `v`.
    pub(super) fn is(&mut self, v: V, at: usize, given: Vec<Lit>) -> bool {
        let mut q = Asked { at, given, known: HashMap::new() };
        self.value(&mut q, v, DEPTH)
    }

    /// [`Same::is`] of a condition.
    pub(super) fn bit_is(&mut self, l: Lit, at: usize, given: Vec<Lit>) -> bool {
        let mut q = Asked { at, given, known: HashMap::new() };
        self.bit(&mut q, l, DEPTH)
    }

    fn value(&mut self, q: &mut Asked, v: V, depth: u32) -> bool {
        let V::Inst(i) = v else { return true };
        if let Some(&k) = q.known.get(&i) {
            return k;
        }
        if depth == 0 {
            return false;
        }
        // A value that leads back to itself is a loop's: no.
        q.known.insert(i, false);
        let l = self.n.logic.of[i as usize];
        let same = if l != NO_BIT { self.bit(q, l, depth - 1) } else { self.made(q, i, depth - 1) };
        q.known.insert(i, same);
        same
    }

    /// [`Same::value`] of a condition, without what the lanes asked about have in common.
    fn bit(&mut self, q: &mut Asked, l: Lit, depth: u32) -> bool {
        let l = self.n.left(l, q.at, &q.given);
        if l < 2 {
            return true;
        }
        if depth == 0 {
            return false;
        }
        match self.n.logic.nodes[(l >> 1) as usize].clone() {
            Node::True => true,
            Node::Of(i) => match q.known.get(&i) {
                Some(&k) if k => true,
                _ => {
                    let same = self.made(q, i, depth - 1);
                    q.known.insert(i, same);
                    same
                }
            },
            Node::All(terms) => terms.iter().all(|&t| self.bit(q, t, depth - 1)),
            Node::Choose(p, x, y) => [p, x, y].into_iter().all(|t| self.bit(q, t, depth - 1)),
            Node::Differ(x, y) => [x, y].into_iter().all(|t| self.bit(q, t, depth - 1)),
        }
    }

    /// [`Same::value`] of what instruction `i` makes.
    fn made(&mut self, q: &mut Asked, i: u32, depth: u32) -> bool {
        let m: &Module = self.n.m;
        match &m.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => self.value(q, *a, depth) && self.value(q, *b, depth),
            Op::Cast(_, a) | Op::Extract(a, _) => self.value(q, *a, depth),
            Op::Gep(_, a, at) => self.value(q, *a, depth) && at.iter().all(|&x| self.value(q, x, depth)),
            Op::Select(c, a, b) => {
                let l = self.n.logic.lit(m, *c);
                match self.n.known(l, q.at, &q.given) {
                    Some(true) => self.value(q, *a, depth),
                    Some(false) => self.value(q, *b, depth),
                    None => a == b && self.value(q, *a, depth) || {
                        self.value(q, *c, depth) && self.value(q, *a, depth) && self.value(q, *b, depth)
                    },
                }
            }
            Op::Load(_) => {
                self.slots.contains(&i)
                    || match m.lane_reads.iter().find(|r| self.lanes && r.0 == V::Inst(i)) {
                        Some(&(_, lane)) => self.value(q, lane, depth),
                        None => false,
                    }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
            Op::Call(f, args) => {
                let name = &m.funcs[*f as usize].name;
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                let kind = name.split('.').next().unwrap_or(name);
                let steady = match self.effects[*f as usize] {
                    Effect::Lanes | Effect::Writes => false,
                    Effect::Pure | Effect::Reads => match kind {
                        "groupId" | "createHandleFromBinding" | "createHandleFromHeap" | "annotateHandle" => true,
                        "cbufferLoad" | "cbufferLoadLegacy" => true,
                        "rawBufferLoad" | "bufferLoad" | "textureLoad" | "sampleLevel" => {
                            args.get(1).is_some_and(|&h| self.read_only(h))
                        }
                        // (A size, which no program writes.)
                        "getDimensions" => args.get(1).and_then(|&h| m.view_of(h)).is_some_and(|(uav, _)| !uav),
                        // The derivatives (unary operations 83 to 86) are a quad's.
                        _ => {
                            arithmetic(name)
                                && !args.first().and_then(|&k| m.int_k(k)).is_none_or(|(_, k)| (83..=86).contains(&k))
                        }
                    },
                };
                steady && args.iter().all(|&a| self.value(q, a, depth))
            }
            Op::Phi(incoming) => {
                let b = self.n.at[i as usize];
                let given = self.n.above_join(&q.given, b);
                let mut left: Vec<V> = Vec::new();
                for &(v, from) in incoming.iter().filter(|x| self.tree.preds[b].contains(&x.1)) {
                    let way = self.n.way(from, b);
                    if !self.n.ruled_out(&given, from, &way) && !left.contains(&v) {
                        left.push(v);
                    }
                }
                if left.len() > 1 && !self.one_way(q, b, &given, depth) {
                    return false;
                }
                left.into_iter().all(|v| self.value(q, v, depth))
            }
        }
    }

    /// Whether the lanes asked about all came into block `b` the same way since the block that dominates it.
    fn one_way(&mut self, q: &mut Asked, b: usize, given: &[Lit], depth: u32) -> bool {
        let top = self.n.parent[b];
        let mut seen: HashSet<usize> = HashSet::new();
        let mut work: Vec<usize> = self.tree.preds[b].clone();
        while let Some(x) = work.pop() {
            if x == b || self.n.dominates(b, x) {
                return false;
            }
            if seen.insert(x) && x != top {
                work.extend_from_slice(&self.tree.preds[x]);
            }
        }
        // (In no loop of its own: a lane may have gone round more often.)
        let m: &Module = self.n.m;
        for &x in &seen {
            if x != top && successors(m.blocks[x].term).iter().any(|s| self.n.dominates(*s, x)) {
                return false;
            }
            if let Some(Term::CondBr(c, ..)) = m.blocks[x].term {
                let l = self.n.logic.lit(m, c);
                let l = self.n.left(l, x, given);
                if l >= 2 && !self.bit(q, l, depth) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether nothing the program stores can be seen through handle `h` ([`Stored`]).
    fn read_only(&self, h: V) -> bool {
        let m: &Module = self.n.m;
        // (The host's own tables are no title memory.)
        m.host_tables.contains(&h)
            || match m.view_of(h) {
                Some((false, Kind::Buffer)) => !self.stored.buffers,
                Some((false, Kind::Texture)) => !self.stored.textures,
                _ => false,
            }
    }
}

/// What a view is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Buffer,
    Texture,
    Other,
}

impl Module {
    /// Whether handle `h` is one to write through, and what it is of; `None` if that is not written in the module.
    fn view_of(&self, h: V) -> Option<(bool, Kind)> {
        let V::Inst(i) = h else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let Some(&V::Const(k)) = args.get(2) else { return None };
        let Const::Aggregate(fields) = &self.consts[k as usize].1 else {
            return None;
        };
        // The properties' first dword: the low byte is the kind, bit 12 a view to write through.
        let Const::Int(p) = &self.consts[*fields.first()? as usize].1 else {
            return None;
        };
        let kind = match p & 0xFF {
            1..=9 => Kind::Texture,
            10..=12 => Kind::Buffer,
            _ => Kind::Other,
        };
        Some((p & 0x1000 != 0, kind))
    }

    /// What the instructions with an effect write: both where one does not say.
    pub(super) fn stored(&self, effects: &[Effect]) -> Stored {
        let mut stored = Stored::default();
        for &i in self.blocks.iter().flat_map(|b| &b.body) {
            let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
            let name = &self.funcs[*f as usize].name;
            // (Nor does a pixel program's result go into memory, or a lane that ends.)
            if effects[*f as usize] != Effect::Writes || name == "dx.op.barrier" || name == "dx.op.discard" || name.starts_with("dx.op.storeOutput.") {
                continue;
            }
            let kind = args.get(1).and_then(|&h| self.view_of(h)).map(|v| v.1);
            stored.buffers |= kind != Some(Kind::Texture);
            stored.textures |= kind != Some(Kind::Buffer);
        }
        stored
    }
}
