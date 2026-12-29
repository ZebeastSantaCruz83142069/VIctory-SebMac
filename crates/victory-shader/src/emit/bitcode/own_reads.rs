//! `Options::own_reads` (mac, `VICTORY_NOFENCE`): a compute program's reads
//! of textures it writes are made through a read-only view of them, where
//! they have not been written before.
//!
//! The converter makes a texture with an unordered view one read and
//! written, and puts a fence before each read of it, so that a thread sees
//! what it wrote itself. Behind a fence Apple's compiler no longer takes a
//! buffer read for the same before and after, keeps the constants of the
//! whole program in each thread's registers and spills what does not fit.
//! The volumetric light's gather (8bbcbda6008eaa37) reads each of its two
//! targets once, at the texel it then writes: the fence guards nothing.
//!
//! What is changed: the handle of such a read is annotated once more, with
//! the same kind and format but as a shader resource view. It is the same
//! descriptor of the heap: a texture's is the same for both.
//!
//! Where: no path from the program's start to the read passes a write of
//! that texture, an atomic on it, or a barrier that orders such writes, after
//! which a thread may look for what others wrote. A write is of another
//! texture where its handle is of another place of the same descriptor table
//! (the gather writes five of its targets before it reads the sixth); any
//! other may be of the same one. (That the
//! title puts one texture at two places of one table, and has a thread write
//! it through the one and read it back through the other, is taken not to
//! happen.) A view that is globally coherent or ordered by the
//! rasterizer stays, and so do one not of the heap and a read that names a
//! level.

use super::{Bin, Const, Module, Op, V, successors};

/// The bits of a resource's first property word: an unordered view, one
/// ordered by the rasterizer, a globally coherent one, one with a counter.
const UNORDERED: i64 = 1 << 12;
const ORDERED: i64 = 1 << 13;
const COHERENT: i64 = 1 << 14;
const COUNTER: i64 = 1 << 15;
/// Its kinds that are textures of one sample: 1D, 2D, 3D, cube and arrays.
const KINDS: [i64; 7] = [1, 2, 4, 5, 6, 7, 9];
/// What a barrier orders: writes through unordered views, of every group or
/// the thread's own.
const ORDERS_WRITES: i64 = 2 | 4;

/// A descriptor's place: in a table that starts at a value (or the heap
/// itself), so many bytes of 32 a descriptor in.
#[derive(Clone, Copy, Debug)]
struct Place {
    table: Option<V>,
    bytes: i64,
}

impl Module {
    /// Makes the reads of the module notes read-only: how many.
    pub(crate) fn read_before_own_writes(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let forward = self.forward();
        let live = self.live();
        let body = |b: usize| self.blocks[b].body.iter().copied();
        // What may be a write to a texture, and the place of it (`None`: of any).
        let writes: std::collections::HashMap<u32, Option<Place>> = forward.iter().flat_map(|&b| body(b)).filter_map(|i| Some((i, self.ends_first_reads(i)?))).collect();
        let mut reads = Vec::new();
        let mut behind: std::collections::HashMap<u32, Vec<bool>> = std::collections::HashMap::new();
        for &b in &forward {
            for (at, i) in body(b).enumerate() {
                let is_read = live[i as usize] && self.op_name(i).is_some_and(|n| n.starts_with("textureLoad."));
                let Op::Call(_, args) = &self.insts[i as usize].op else { continue };
                let no_level = matches!(args.get(2), Some(V::Const(c)) if matches!(self.consts[*c as usize].1, Const::Undef));
                let Some(&V::Inst(h)) = args.get(1).filter(|_| is_read && no_level) else { continue };
                if self.read_only(h).is_none() {
                    continue;
                }
                let place = self.place(V::Inst(h));
                let same = |w: &u32| writes.get(w).is_some_and(|to| !self.apart(place, *to));
                // Per block, whether a path to its start passes such a write.
                let after = behind.entry(h).or_insert_with(|| {
                    let mut after = vec![false; self.blocks.len()];
                    let mut work: Vec<usize> = forward.iter().copied().filter(|&b| body(b).any(|i| same(&i))).collect();
                    while let Some(b) = work.pop() {
                        for &s in successors(self.term(b)).iter() {
                            if !std::mem::replace(&mut after[s], true) {
                                work.push(s);
                            }
                        }
                    }
                    after
                });
                if !after[b] && !body(b).take(at).any(|i| same(&i)) {
                    reads.push((i, h));
                }
            }
        }
        // (One new handle a handle, beside it: it dominates what that does.)
        let mut made: std::collections::HashMap<u32, V> = std::collections::HashMap::new();
        for &(i, h) in &reads {
            let handle = match made.get(&h) {
                Some(&v) => v,
                None => {
                    let v = self.beside(h);
                    made.insert(h, v);
                    v
                }
            };
            // (An unordered view has one level and names none.)
            let level = self.i32(0);
            if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                args[1] = handle;
                args[2] = level;
            }
        }
        reads.len()
    }

    /// Whether a thread may look, after `i`, for what was written to a
    /// texture: to which (`Some(None)`: to any).
    fn ends_first_reads(&self, i: u32) -> Option<Option<Place>> {
        let name = self.op_name(i)?;
        let Op::Call(_, args) = &self.insts[i as usize].op else { return None };
        let to = || args.get(1).and_then(|&h| self.place(h));
        match name.split('.').next().unwrap_or(name) {
            "textureStore" | "textureStoreSample" | "writeSamplerFeedback" => Some(to()),
            // (On a buffer it is nothing to a texture; a handle of neither is taken for one.)
            "atomicBinOp" | "atomicCompareExchange" => args.get(1).and_then(|&h| self.kind(h)).is_none_or(|k| KINDS.contains(&(k & 0xff))).then(to),
            "barrier" => args.get(1).and_then(|&m| self.int_value(m)).is_none_or(|m| m & ORDERS_WRITES != 0).then_some(None),
            "barrierByMemoryType" | "barrierByMemoryHandle" | "barrierByNodeRecordHandle" => Some(None),
            _ => None,
        }
    }

    /// Where in the heap handle `h`'s descriptor is, as the translator makes
    /// the index: a place of it by number, or a table's start (a value) and
    /// the bytes from there.
    fn place(&self, h: V) -> Option<Place> {
        let mut v = self.heap_handle_index(h)?;
        // (An index past the heap's most is the last: the last is no title's.)
        if let V::Inst(i) = v
            && let Op::Select(_, V::Const(_), x) = self.insts[i as usize].op
        {
            v = x;
        }
        if let Some(n) = self.int_value(v) {
            return Some(Place { table: None, bytes: n << 5 });
        }
        let V::Inst(i) = v else { return None };
        let Op::Bin(Bin::LShr, at, by) = self.insts[i as usize].op else { return None };
        if self.int_value(by) != Some(5) {
            return None;
        }
        if let V::Inst(i) = at
            && let Op::Bin(Bin::Add, table, n) = self.insts[i as usize].op
            && let Some(bytes) = self.int_value(n)
        {
            return Some(Place { table: Some(table), bytes });
        }
        Some(Place { table: Some(at), bytes: 0 })
    }

    /// Whether the two are places of one table, and not the same.
    fn apart(&self, a: Option<Place>, b: Option<Place>) -> bool {
        let (Some(a), Some(b)) = (a, b) else { return false };
        let one_table = match (a.table, b.table) {
            (None, None) => true,
            (Some(a), Some(b)) => self.alike(a, b, 8),
            _ => false,
        };
        one_table && a.bytes >> 5 != b.bytes >> 5
    }

    /// Whether `a` and `b` are the same value in every run of them: made alike
    /// of root constants. (One instruction is no exception: in a loop it may
    /// give another table each time.)
    fn alike(&self, a: V, b: V, depth: u32) -> bool {
        let (V::Inst(x), V::Inst(y)) = (a, b) else { return a == b };
        if depth == 0 {
            return false;
        }
        match (&self.insts[x as usize].op, &self.insts[y as usize].op) {
            (Op::Extract(a, i), Op::Extract(b, j)) => i == j && self.alike(*a, *b, depth - 1),
            (Op::Bin(o, a, b), Op::Bin(p, c, d)) => o == p && self.alike(*a, *c, depth - 1) && self.alike(*b, *d, depth - 1),
            (Op::Call(f, a), Op::Call(g, b)) => {
                let pure = self.op_name(x).is_some_and(|n| n.starts_with("cbufferLoadLegacy.") || n.starts_with("createHandleFromBinding") || n.starts_with("annotateHandle"));
                f == g && pure && a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.alike(*a, *b, depth - 1))
            }
            _ => false,
        }
    }

    /// The first property word of annotated handle `h`.
    pub(super) fn kind(&self, h: V) -> Option<i64> {
        let V::Inst(i) = h else { return None };
        if self.op_name(i) != Some("annotateHandle") {
            return None;
        }
        let Op::Call(_, args) = &self.insts[i as usize].op else { return None };
        self.property(*args.get(2)?, 0)
    }

    /// Word `at` of resource properties `props`.
    pub(super) fn property(&self, props: V, at: usize) -> Option<i64> {
        let V::Const(c) = props else { return None };
        match &self.consts[c as usize].1 {
            Const::Aggregate(fields) => match self.consts[*fields.get(at)? as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        }
    }

    /// The first property word of handle `h` as a read-only view, if it is an
    /// unordered one of a texture in the heap that may be read so.
    fn read_only(&self, h: u32) -> Option<i64> {
        let kind = self.kind(V::Inst(h))?;
        let Op::Call(_, args) = &self.insts[h as usize].op else { return None };
        let Some(V::Inst(of)) = args.get(1) else { return None };
        (kind & UNORDERED != 0
            && kind & (ORDERED | COHERENT) == 0
            && KINDS.contains(&(kind & 0xff))
            && self.op_name(*of) == Some("createHandleFromHeap"))
        .then_some(kind & !(UNORDERED | COUNTER))
    }

    /// Handle `h` annotated as a read-only view, right after it.
    fn beside(&mut self, h: u32) -> V {
        let kind = self.read_only(h).expect("asked before");
        let inst = self.insts[h as usize].clone();
        let Op::Call(f, mut args) = inst.op else { unreachable!("a call") };
        let V::Const(old) = args[2] else { unreachable!("a constant") };
        let of = self.consts[old as usize].0;
        let format = self.property(args[2], 1).expect("two words");
        let i32t = self.int(32);
        let (kind, format) = (self.int_const(i32t, kind), self.int_const(i32t, format));
        args[2] = self.aggregate(of, &[kind, format]);
        let block = self.blocks.iter().position(|b| b.body.contains(&h)).expect("in a block");
        let v = self.push(block, inst.ty, Op::Call(f, args));
        let body = &mut self.blocks[block].body;
        let new = body.pop().expect("just made");
        let at = body.iter().position(|&i| i == h).expect("there");
        body.insert(at + 1, new);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Term};
    use super::*;

    /// What the program does after its first read of a texture's unordered
    /// view, in blocks: the entry (which makes two handles), a block that may
    /// be gone to again, the end.
    struct Made {
        m: Module,
        handles: [V; 2],
        load: V,
        store: V,
        barrier: V,
        atomic: V,
    }

    /// Handles at places of the heap: by number, or of a table (a thread's
    /// value stands for a root constant here) so many bytes in.
    #[derive(Clone, Copy)]
    enum At {
        Heap(u32),
        Table(u32, u32),
    }

    fn module(props: [u32; 2]) -> Made {
        module_at(props, [At::Heap(7), At::Heap(8)])
    }

    fn module_at(props: [u32; 2], places: [At; 2]) -> Made {
        let mut m = Module::default();
        let (i32t, f32t, i1, i8t, void) = (m.int(32), m.float(), m.int(1), m.int(8), m.void());
        let bytes = m.ptr(i8t);
        let handle = m.named_struct("dx.types.Handle", vec![bytes]);
        let two = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ret = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let from_heap = m.func_ty(handle, vec![i32t, i32t, i1, i1]);
        let from_heap = m.function("dx.op.createHandleFromHeap", from_heap, Some(Attr::ReadNone), false);
        let annotate = m.func_ty(handle, vec![i32t, handle, two]);
        let annotate = m.function("dx.op.annotateHandle", annotate, Some(Attr::ReadNone), false);
        let load = m.func_ty(ret, vec![i32t, handle, i32t, i32t, i32t, i32t, i32t, i32t, i32t]);
        let load = m.function("dx.op.textureLoad.f32", load, Some(Attr::ReadOnly), false);
        let store = m.func_ty(void, vec![i32t, handle, i32t, i32t, i32t, f32t, f32t, f32t, f32t, i8t]);
        let store = m.function("dx.op.textureStore.f32", store, None, false);
        let barrier = m.func_ty(void, vec![i32t, i32t]);
        let barrier = m.function("dx.op.barrier", barrier, Some(Attr::NoDuplicate), false);
        let atomic = m.func_ty(i32t, vec![i32t, handle, i32t, i32t, i32t, i32t, i32t]);
        let atomic = m.function("dx.op.atomicBinOp.i32", atomic, None, false);
        for _ in 0..3 {
            m.new_block();
        }
        let no = m.bool(false);
        let user = m.func_ty(i32t, vec![i32t, i32t]);
        let user = m.function("dx.op.threadId.i32", user, Some(Attr::ReadNone), false);
        // Two of root constants, and one a loop may change.
        let root = m.func_ty(i32t, vec![i32t, i32t]);
        let root = m.function("dx.op.cbufferLoadLegacy.i32", root, Some(Attr::ReadOnly), false);
        let tables = [(root, 59, 0), (root, 59, 1), (user, 93, 0)].map(|(f, code, k)| {
            let (code, k) = (m.i32(code), m.i32(k));
            m.call(0, f, vec![code, k])
        });
        let handles = [(places[0], props[0]), (places[1], props[1])].map(|(place, kind)| {
            let place = match place {
                At::Heap(n) => m.i32(n),
                At::Table(table, bytes) => {
                    let (bytes, five, most) = (m.i32(bytes), m.i32(5), m.i32(2_097_151));
                    let at = m.bin(0, Bin::Add, tables[table as usize], bytes);
                    let at = m.bin(0, Bin::LShr, at, five);
                    let past = m.cmp(0, super::super::pred::IUGT, at, most);
                    m.select(0, past, most, at)
                }
            };
            let code = m.i32(218);
            let h = m.call(0, from_heap, vec![code, place, no, no]);
            let (kind, format, code) = (m.i32(kind), m.i32(0x409), m.i32(216));
            let p = m.aggregate(two, &[kind, format]);
            m.call(0, annotate, vec![code, h, p])
        });
        m.terminate(0, Term::Br(1));
        m.terminate(1, Term::Br(2));
        m.terminate(2, Term::Ret);
        Made { m, handles, load, store, barrier, atomic }
    }

    impl Made {
        /// A read through handle `h`, stored after it through handle 1 in the
        /// last block (so that it is not left out).
        fn read(&mut self, block: usize, h: usize) -> u32 {
            let m = &mut self.m;
            let i32t = m.int(32);
            let (code, x, none) = (m.i32(66), m.i32(3), m.undef(i32t));
            let r = m.call(block, self.load, vec![code, self.handles[h], none, x, x, none, none, none, none]);
            let v = m.extract(block, r, 0);
            let i = m.int(32);
            let sum = m.global("sum", i, 3);
            let bits = m.cast(block, super::super::Cast::Bitcast, v, i);
            m.atomic(block, super::super::Rmw::Add, sum, bits);
            let V::Inst(r) = r else { panic!("a call") };
            r
        }

        fn write(&mut self, block: usize, h: usize) {
            let m = &mut self.m;
            let i32t = m.int(32);
            let (code, x, none, zero, all) = (m.i32(67), m.i32(3), m.undef(i32t), m.f32(0), m.i8(15));
            m.call(block, self.store, vec![code, self.handles[h], x, x, none, zero, zero, zero, zero, all]);
        }

        fn wait(&mut self, block: usize, mode: u32) {
            let (code, mode) = (self.m.i32(80), self.m.i32(mode));
            self.m.call(block, self.barrier, vec![code, mode]);
        }

        fn add(&mut self, block: usize, h: usize) {
            let m = &mut self.m;
            let i32t = m.int(32);
            let (code, op, x, none) = (m.i32(78), m.i32(0), m.i32(3), m.undef(i32t));
            m.call(block, self.atomic, vec![code, self.handles[h], op, x, x, none, x]);
        }

        /// Whether read `r` goes through a read-only view, of level 0, with
        /// the rest of its handle as it was.
        fn read_only_now(&self, r: u32) -> bool {
            let Op::Call(_, args) = &self.m.insts[r as usize].op else { panic!("a call") };
            let kind = self.m.kind(args[1]).expect("annotated");
            let V::Inst(h) = args[1] else { panic!("a handle") };
            let Op::Call(_, of) = &self.m.insts[h as usize].op else { panic!("a call") };
            assert_eq!(self.m.property(of[2], 1), Some(0x409), "the format");
            assert_eq!(kind & 0xff, 2, "the kind");
            if kind & UNORDERED == 0 {
                assert_eq!(self.m.int_value(args[2]), Some(0), "the level");
                assert_eq!(kind & !0xff, 0);
            }
            kind & UNORDERED == 0
        }
    }

    const PLAIN: u32 = 2 | 1 << 12;

    /// A read is made read-only where no path to it passes a write of its
    /// texture, an atomic on it, or a barrier that orders them.
    #[test]
    fn a_read_before_every_write_of_its_texture_is_read_only() {
        let mut p = module([PLAIN; 2]);
        let first = p.read(0, 0);
        p.write(1, 0);
        let (behind, other, last) = (p.read(1, 0), p.read(1, 1), p.read(2, 0));
        assert_eq!(p.m.read_before_own_writes(), 2);
        assert_eq!([first, behind, other, last].map(|r| p.read_only_now(r)), [true, false, true, false]);
        p.m.write();
        // A barrier of the group's memory alone orders no texture's writes.
        for (mode, taken) in [(1 | 8, 1), (1 | 2, 0), (4, 0)] {
            let mut p = module([PLAIN; 2]);
            p.wait(0, mode);
            p.read(1, 0);
            p.write(2, 0);
            assert_eq!(p.m.read_before_own_writes(), taken, "a barrier of mode {mode}");
        }
        for (h, kind, taken) in [(0, PLAIN, 0), (1, PLAIN, 1), (1, 12 | 1 << 12, 1)] {
            let mut p = module([PLAIN, kind]);
            p.add(0, h);
            p.read(1, 0);
            assert_eq!(p.m.read_before_own_writes(), taken, "an atomic on handle {h} of kind {kind:#x}");
        }
    }

    /// What is written first is another texture only in another place of the
    /// same table, or of the heap by number.
    #[test]
    fn another_place_of_one_table_is_another_texture() {
        use At::{Heap, Table};
        for (read, written, taken) in [
            (Table(0, 576), Table(0, 480), 1),
            (Table(0, 576), Table(0, 576), 0),
            (Table(0, 576), Table(0, 580), 0), // in the same descriptor
            (Table(0, 576), Table(1, 480), 0), // another table may overlap this one
            (Table(2, 576), Table(2, 480), 0), // and so may this one's own place the next time round
            (Table(0, 576), Heap(3), 0),
            (Heap(3), Heap(3), 0),
            (Heap(3), Heap(4), 1),
        ] {
            let mut p = module_at([PLAIN; 2], [read, written]);
            p.write(0, 1);
            p.read(1, 0);
            assert_eq!(p.m.read_before_own_writes(), taken);
            p.m.write();
        }
    }

    /// In a loop the write behind a read is before it the next time round.
    #[test]
    fn a_read_before_a_write_in_one_loop_stays() {
        for (round, taken) in [(false, 1), (true, 0)] {
            let mut p = module([PLAIN; 2]);
            let r = p.read(1, 0);
            p.write(1, 0);
            if round {
                let i1 = p.m.int(1);
                let some = p.m.undef(i1);
                p.m.terminate(1, Term::CondBr(some, 1, 2));
            }
            assert_eq!(p.m.read_before_own_writes(), taken, "round {round}");
            assert_eq!(p.read_only_now(r), taken == 1);
        }
    }

    /// Views that say more than unordered, or are no texture's, stay.
    #[test]
    fn coherent_and_ordered_views_stay() {
        for (kind, taken) in [(PLAIN, 1), (PLAIN | 1 << 14, 0), (PLAIN | 1 << 13, 0), (2, 0), (3 | 1 << 12, 0), (8 | 1 << 12, 0)] {
            let mut p = module([kind, PLAIN]);
            p.read(0, 0);
            p.write(1, 0);
            assert_eq!(p.m.read_before_own_writes(), taken, "{kind:#x}");
        }
    }

    /// Two reads through one handle share its read-only twin, which stands
    /// right behind it; a module with none is as it was.
    #[test]
    fn one_handle_gets_one_twin() {
        let mut p = module([PLAIN; 2]);
        p.read(0, 0);
        p.read(1, 0);
        p.write(2, 0);
        let before = p.m.written_calls("dx.op.annotateHandle");
        assert_eq!(p.m.read_before_own_writes(), 2);
        // (The second handle nothing uses is not written.)
        assert_eq!(p.m.written_calls("dx.op.annotateHandle"), before + 1);
        let V::Inst(h) = p.handles[0] else { panic!("a handle") };
        let body = &p.m.blocks[0].body;
        let at = body.iter().position(|&i| i == h).expect("there");
        assert_eq!(p.m.kind(V::Inst(body[at + 1])), Some(2));
        let mut none = module([PLAIN; 2]);
        none.write(0, 0);
        none.read(1, 0);
        none.read(1, 0);
        let was = none.m.write();
        assert_eq!(none.m.read_before_own_writes(), 0);
        assert_eq!(none.m.write(), was);
    }
}
