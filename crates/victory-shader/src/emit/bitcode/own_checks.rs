//! `Options::mesh_pull_own_checks` (mac, `VICTORY_METAL_PULL_OWN_CHECKS=1`):
//! the compute form of a mesh program checks its buffer reads itself, so the
//! converter can build it without bounds checks.
//!
//! From BareMetalVI (GPL-3.0-or-later), by lakshan: 82d2c157, 6dfc190e and
//! e51943b9, `emit/bitcode/own_checks.rs`, of which this is the part for a
//! draw's programs.
//!
//! With its checks the converter asks before every read through a buffer
//! view of the heap whether the read's first dword lies in the view, and
//! reads nothing where it does not, by a branch a read. These programs read
//! the title's memory, where a page nothing is mapped at is an empty view, so
//! the checks cannot just go. Here the program asks the same, once a view for
//! how long it is, and chooses:
//! - a read whose dword lies past the end reads the view's first instead,
//!   and gives 0;
//! - one at a fixed offset, whole within [`NEAR`] bytes of the view's start,
//!   keeps its address, and only what it gives is chosen.
//!
//! A structured view's reads go through a raw view of the same descriptor,
//! whose length is in bytes; an element past the last is outside whatever
//! its number times the stride comes to in 32 bits.
//!
//! So a view must have memory at its start, an empty one too: the host asks
//! for this only where its empty views do (`VICTORY_METAL_NULL_GUARD=1`:
//! 1 MiB of zeros), and gives its textures' entries that memory as well.
//!
//! What has no length is not checked by the converter either, nor here: root
//! views and user data. Typed buffers and textures are checked by the texture
//! unit. A program that does anything else with a buffer of the heap (a
//! store, an atomic, constants) stays as it is, with the converter's checks.

use std::collections::{HashMap, HashSet};

use super::{Attr, Bin, Inst, Module, Op, TypeDef, V, pred};

/// How far from its view's start a read at a fixed offset may end and keep
/// its address.
const NEAR: u32 = 1 << 14;

/// The kinds of a resource's first property word, besides textures (1 to 9):
/// a typed, a raw and a structured buffer.
const TYPED: i64 = 10;
const RAW: i64 = 11;
const STRUCTURED: i64 = 12;

/// A read to check.
#[derive(Clone, Copy)]
struct Read {
    view: V,
    /// The bytes of an element of a structured view.
    stride: Option<u32>,
    /// It keeps its address.
    near: bool,
}

/// What the program knows of a view it reads.
#[derive(Clone, Copy)]
struct Length {
    /// The view, as a raw one.
    raw: V,
    /// The bytes of its whole dwords.
    end: V,
    /// How many whole elements a structured one has.
    rows: Option<V>,
}

impl Module {
    /// Makes the program check its reads as the module notes say: how many
    /// it has. `Err`: why it needs the converter's checks; it is as it was.
    pub(crate) fn check_own_reads(&mut self) -> Result<usize, &'static str> {
        if self.blocks.is_empty() {
            return Err("no code");
        }
        let plan = self.plan();
        let fixed = self.fixed_words();
        let word = |v: Option<&V>| match v {
            Some(&V::Inst(k)) => fixed[k as usize],
            Some(&v) => self.int_value(v).map(|x| x as u32),
            None => None,
        };
        let mut reads: HashMap<u32, Read> = HashMap::new();
        for &b in &plan.layout {
            for &i in self.blocks[b].body.iter().filter(|&&i| plan.live[i as usize]) {
                let Op::Call(_, args) = &self.insts[i as usize].op else { continue };
                let Some(name) = self.op_name(i).filter(|n| *n != "annotateHandle") else { continue };
                for &view in args {
                    match self.heap_kind(view)? {
                        None | Some(1..=9) => {}
                        Some(_) if name == "getDimensions" => {}
                        Some(TYPED) if name.starts_with("bufferLoad.") => {}
                        Some(TYPED) => return Err("it writes a typed buffer of the heap"),
                        Some(kind @ (RAW | STRUCTURED)) if name == "rawBufferLoad.f32" => {
                            let mask = args.get(4).and_then(|&m| self.int_value(m)).ok_or("a read of unknown width")?;
                            let bytes = 4 * (mask & 15).count_ones();
                            let stride = if kind == STRUCTURED { Some(self.stride(view).ok_or("a structured buffer of unknown stride")?) } else { None };
                            let at = match stride {
                                None => word(args.get(2)),
                                Some(stride) => word(args.get(2)).zip(word(args.get(3))).and_then(|(row, at)| row.checked_mul(stride)?.checked_add(at)),
                            };
                            reads.insert(i, Read { view, stride, near: at.is_some_and(|at| at <= NEAR - bytes) });
                        }
                        Some(RAW | STRUCTURED) => return Err("it does more than read a buffer of the heap"),
                        Some(_) => return Err("it has a constant buffer of the heap"),
                    }
                }
            }
        }
        self.check_reads(&plan.layout, &reads);
        Ok(reads.len())
    }

    /// The kind of resource `v` is a handle of, if it is one of the resource
    /// heap. `None`: no handle, or one of a root view or a sampler. `Err`: a
    /// handle not made as the translator makes them.
    fn heap_kind(&self, v: V) -> Result<Option<i64>, &'static str> {
        let V::Inst(i) = v else { return Ok(None) };
        let ty = self.insts[i as usize].ty;
        if !matches!(&self.types[ty.0 as usize], TypeDef::Struct(Some(name), _) if name == "dx.types.Handle") {
            return Ok(None);
        }
        const UNKNOWN: &str = "a handle of unknown make";
        let kind = self.kind(v).ok_or(UNKNOWN)?;
        let Op::Call(_, args) = &self.insts[i as usize].op else { return Err(UNKNOWN) };
        let Some(&V::Inst(of)) = args.get(1) else { return Err(UNKNOWN) };
        let Op::Call(_, from) = &self.insts[of as usize].op else { return Err(UNKNOWN) };
        match self.op_name(of) {
            Some("createHandleFromHeap") => {
                let sampler = from.get(2).and_then(|&s| self.int_value(s)).ok_or(UNKNOWN)?;
                Ok((sampler == 0).then_some(kind & 0xff))
            }
            Some(name) if name.starts_with("createHandleFromBinding") => Ok(None),
            _ => Err(UNKNOWN),
        }
    }

    /// The bytes of an element of structured view `h`: whole dwords.
    fn stride(&self, h: V) -> Option<u32> {
        let V::Inst(i) = h else { return None };
        let Op::Call(_, args) = &self.insts[i as usize].op else { return None };
        let stride = u32::try_from(self.property(*args.get(2)?, 1)?).ok()?;
        (stride != 0 && stride % 4 == 0).then_some(stride)
    }

    /// The 32-bit integers worked out of constants alone, by instruction.
    fn fixed_words(&self) -> Vec<Option<u32>> {
        let mut fixed: Vec<Option<u32>> = Vec::with_capacity(self.insts.len());
        for inst in &self.insts {
            let word = match inst.op {
                Op::Bin(op, a, b) if self.types[inst.ty.0 as usize] == TypeDef::Int(32) => {
                    // (An operand made later, round a loop, is not known.)
                    let of = |v| match v {
                        V::Inst(k) => fixed.get(k as usize).copied().flatten(),
                        _ => self.int_value(v).map(|x| x as u32),
                    };
                    of(a).zip(of(b)).and_then(|(a, b)| match op {
                        Bin::Add => Some(a.wrapping_add(b)),
                        Bin::Sub => Some(a.wrapping_sub(b)),
                        Bin::Mul => Some(a.wrapping_mul(b)),
                        Bin::And => Some(a & b),
                        Bin::Or => Some(a | b),
                        Bin::Shl => a.checked_shl(b),
                        Bin::LShr => a.checked_shr(b),
                        _ => None,
                    })
                }
                _ => None,
            };
            fixed.push(word);
        }
        fixed
    }

    /// Has each of `reads` ask whether its first dword lies in its view.
    /// `blocks`: those written, each after what leads to it.
    fn check_reads(&mut self, blocks: &[usize], reads: &HashMap<u32, Read>) {
        if reads.is_empty() {
            return;
        }
        let views: HashSet<V> = reads.values().map(|r| r.view).collect();
        let (zero, none, i32t) = (self.i32(0), self.f32(0), self.int(32));
        // Each view's length, and whether each read lies in its view.
        let mut lengths: HashMap<V, Length> = HashMap::new();
        let mut inside: HashMap<V, V> = HashMap::new();
        for &b in blocks {
            for i in std::mem::take(&mut self.blocks[b].body) {
                let Inst { ty, op } = self.insts[i as usize].clone();
                match op {
                    Op::Call(load, mut args) if reads.contains_key(&i) => {
                        let read = reads[&i];
                        let Length { raw, end, rows } = lengths[&read.view];
                        let mut at = args[2];
                        if let Some(stride) = read.stride {
                            let stride = self.i32(stride);
                            let row = self.bin(b, Bin::Mul, args[2], stride);
                            at = self.bin(b, Bin::Add, row, args[3]);
                        }
                        // (`at / 4 < length / 4`, for any `at`.)
                        let mut lies = self.cmp(b, pred::IULT, at, end);
                        if let Some(rows) = rows {
                            // (The one after the whole elements may have dwords left.)
                            let one = self.cmp(b, pred::IULE, args[2], rows);
                            lies = self.bin(b, Bin::And, one, lies);
                        }
                        if !read.near {
                            at = self.select(b, lies, at, zero);
                        }
                        if at != args[2] || raw != args[1] {
                            (args[1], args[2], args[3]) = (raw, at, self.undef(i32t));
                            self.insts[i as usize].op = Op::Call(load, args);
                        }
                        inside.insert(V::Inst(i), lies);
                    }
                    // (Of `ResRet.f32`: four floats, and a status nothing reads.)
                    Op::Extract(read, 0..=3) if inside.contains_key(&read) => {
                        let x = self.push(b, ty, op);
                        self.insts[i as usize].op = Op::Select(inside[&read], x, none);
                    }
                    _ => {}
                }
                self.blocks[b].body.push(i);
                if views.contains(&V::Inst(i)) {
                    let length = self.view_length(b, i);
                    lengths.insert(V::Inst(i), length);
                }
            }
        }
    }

    /// The length of view `h` (an `annotateHandle`), asked in block `b`.
    fn view_length(&mut self, b: usize, h: u32) -> Length {
        let i32t = self.int(32);
        let view = V::Inst(h);
        let (kind, stride) = (self.kind(view).expect("asked before"), self.stride(view));
        let structured = (kind & 0xff == STRUCTURED).then(|| stride.expect("asked before"));
        let raw = if structured.is_some() {
            let Op::Call(annotate, mut args) = self.insts[h as usize].op.clone() else { unreachable!("a call") };
            let props = self.type_of(args[2]);
            let (kind, none) = (self.int_const(i32t, kind - STRUCTURED + RAW), self.i32(0));
            args[2] = self.aggregate(props, &[kind, none]);
            self.call(b, V::Func(annotate), args)
        } else {
            view
        };
        let dims = self.named_struct("dx.types.Dimensions", vec![i32t; 4]);
        let handle = self.type_of(raw);
        let get = self.func_ty(dims, vec![i32t, handle, i32t]);
        self.ptr(get);
        let get = self.function("dx.op.getDimensions", get, Some(Attr::ReadOnly), false);
        let (code, level) = (self.i32(72), self.undef(i32t));
        let size = self.call(b, get, vec![code, raw, level]);
        let bytes = self.extract(b, size, 0);
        let whole = self.i32(!3);
        let end = self.bin(b, Bin::And, bytes, whole);
        let rows = structured.map(|stride| {
            let stride = self.i32(stride);
            self.bin(b, Bin::UDiv, bytes, stride)
        });
        Length { raw, end, rows }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cast, Const, Term};
    use super::*;

    /// Views by their place in the heap: where they start in [`memory`], and
    /// their bytes. The first is empty.
    const VIEWS: [(u32, u32); 5] = [(4000, 0), (100, 64), (300, 43), (600, 3), (700, 72)];
    /// The bytes of a structured view's element.
    const STRIDE: u32 = 12;

    /// The dword at `at` of all memory there is.
    fn memory(at: u32) -> u32 {
        // (Zeros at the empty view's start, as the host has them there.)
        if at >= 4000 { 0 } else { at.wrapping_mul(0x9E37_79B9) | 1 }
    }

    /// A program under construction, one block: what it puts out are the
    /// arguments of its calls of `out`.
    struct Made {
        m: Module,
        /// A thread's input.
        input: V,
        outs: usize,
    }

    impl Made {
        fn new() -> Made {
            let mut m = Module::default();
            m.new_block();
            m.terminate(0, Term::Ret);
            let i32t = m.int(32);
            let f = m.func_ty(i32t, vec![i32t]);
            m.ptr(f);
            let f = m.function("dx.op.flattenedThreadIdInGroup.i32", f, Some(Attr::ReadNone), false);
            let code = m.i32(96);
            let input = m.call(0, f, vec![code]);
            Made { m, input, outs: 0 }
        }

        fn op(&mut self, name: &str, attr: Option<Attr>, ret: super::super::Ty, args: Vec<V>) -> V {
            let params = args.iter().map(|&a| self.m.type_of(a)).collect();
            let f = self.m.func_ty(ret, params);
            self.m.ptr(f);
            let f = self.m.function(&format!("dx.op.{name}"), f, attr, false);
            self.m.call(0, f, args)
        }

        /// A handle with the property words `props`: at place `at` of the
        /// heap, or (`None`) of a root view.
        fn view(&mut self, at: Option<u32>, props: (u32, u32)) -> V {
            let (i32t, i8t) = (self.m.int(32), self.m.int(8));
            let bytes = self.m.ptr(i8t);
            let handle = self.m.named_struct("dx.types.Handle", vec![bytes]);
            let two = self.m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let no = self.m.bool(false);
            let of = match at {
                Some(at) => {
                    let (code, at) = (self.m.i32(218), self.m.i32(at));
                    self.op("createHandleFromHeap", Some(Attr::ReadNone), handle, vec![code, at, no, no])
                }
                None => {
                    let code = self.m.i32(217);
                    self.op("createHandleFromBinding", Some(Attr::ReadNone), handle, vec![code, code, code, no])
                }
            };
            let (code, kind, second) = (self.m.i32(216), self.m.i32(props.0), self.m.i32(props.1));
            let props = self.m.aggregate(two, &[kind, second]);
            self.op("annotateHandle", Some(Attr::ReadNone), handle, vec![code, of, props])
        }

        /// `dwords` dwords of view `h` at byte `at`, put out; of a structured
        /// one at byte `element` of element `at`.
        fn read(&mut self, h: V, at: V, element: Option<u32>, dwords: u32) {
            let (i32t, f32t) = (self.m.int(32), self.m.float());
            let ret = self.m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
            let element = match element {
                Some(at) => self.m.i32(at),
                None => self.m.undef(i32t),
            };
            let (code, mask, four) = (self.m.i32(139), self.m.i8((1 << dwords) - 1), self.m.i32(4));
            let r = self.op("rawBufferLoad.f32", Some(Attr::ReadOnly), ret, vec![code, h, at, element, mask, four]);
            for k in 0..dwords {
                let x = self.m.extract(0, r, k);
                let x = self.m.cast(0, Cast::Bitcast, x, i32t);
                self.out(x);
            }
        }

        fn out(&mut self, x: V) {
            let void = self.m.void();
            self.op("out", None, void, vec![x]);
            self.outs += 1;
        }

        fn add(&mut self, at: V, k: u32) -> V {
            let k = self.m.i32(k);
            self.m.bin(0, Bin::Add, at, k)
        }
    }

    /// What `m` puts out for thread input `input`, and the dwords of memory
    /// it reads. `checked`: as the converter builds it with its checks.
    fn run(m: &Module, input: u32, checked: bool) -> (Vec<u32>, Vec<u32>) {
        // (A handle is its view's place in `VIEWS`, and its element's bytes: 0 of a raw one.)
        let mut values: HashMap<V, Vec<u32>> = HashMap::new();
        let (mut out, mut touched) = (Vec::new(), Vec::new());
        let live = m.live();
        for &i in m.blocks[0].body.iter().filter(|&&i| live[i as usize]) {
            let of = |v: V| match v {
                V::Const(c) => match m.consts[c as usize].1 {
                    Const::Int(x) => vec![x as u32],
                    Const::Float(x) => vec![x],
                    _ => vec![0xDEAD],
                },
                v => values[&v].clone(),
            };
            let word = |v: V| of(v)[0];
            let value = match &m.insts[i as usize].op {
                Op::Bin(op, a, b) => {
                    let (a, b) = (word(*a), word(*b));
                    vec![match op {
                        Bin::Add => a.wrapping_add(b),
                        Bin::Mul => a.wrapping_mul(b),
                        Bin::UDiv => a / b,
                        Bin::And => a & b,
                        op => panic!("{op:?}"),
                    }]
                }
                Op::Cmp(pred::IULT, a, b) => vec![u32::from(word(*a) < word(*b))],
                Op::Cmp(pred::IULE, a, b) => vec![u32::from(word(*a) <= word(*b))],
                Op::Select(c, a, b) => vec![if word(*c) != 0 { word(*a) } else { word(*b) }],
                Op::Cast(Cast::Bitcast, a) => vec![word(*a)],
                Op::Extract(a, k) => vec![of(*a)[*k as usize]],
                Op::Call(_, args) => match m.op_name(i).expect("an operation") {
                    "flattenedThreadIdInGroup.i32" => vec![input],
                    "createHandleFromHeap" => vec![word(args[1])],
                    "createHandleFromBinding" => vec![1],
                    "annotateHandle" => vec![word(args[1]), m.property(args[2], 1).expect("two words") as u32],
                    "getDimensions" => {
                        let h = of(args[1]);
                        assert_eq!(h[1], 0, "a raw view's is in bytes");
                        vec![VIEWS[h[0] as usize].1]
                    }
                    "rawBufferLoad.f32" => {
                        let h = of(args[1]);
                        let (start, bytes) = VIEWS[h[0] as usize];
                        // (No address of the converter's wraps.)
                        let first = match u64::from(h[1]) {
                            0 => u64::from(word(args[2])) / 4,
                            stride => (u64::from(word(args[2])) * stride + u64::from(word(args[3]))) / 4,
                        };
                        if checked && first >= u64::from(bytes / 4) {
                            vec![0; 4]
                        } else {
                            let dwords = u64::from((word(args[4]) & 15).count_ones());
                            let place = |k: u64| (u64::from(start) + first + k).min(1 << 31) as u32;
                            touched.extend((0..dwords).map(place));
                            (0..4).map(|k| if k < dwords { memory(place(k)) } else { 0 }).collect()
                        }
                    }
                    "out" => {
                        out.push(word(args[0]));
                        vec![]
                    }
                    name => panic!("{name}"),
                },
                op => panic!("{op:?}"),
            };
            values.insert(V::Inst(i), value);
        }
        (out, touched)
    }

    /// The reads of each width of a view of [`reader`], and those of them
    /// that choose their address.
    const EACH: usize = 3;
    const FAR: usize = 2;

    /// Reads of every view, as a raw and as a structured one, at the
    /// thread's own offset and at fixed ones: a program with them and how
    /// many there are.
    fn reader() -> (Made, usize) {
        let mut p = Made::new();
        let mut reads = 0;
        for place in 0..VIEWS.len() as u32 {
            let raw = p.view(Some(place), (RAW as u32, 0));
            let rows = p.view(Some(place), (STRUCTURED as u32, STRIDE));
            for dwords in 1..=4 {
                let own = p.add(p.input, 4 * dwords);
                p.read(raw, own, None, dwords);
                p.read(rows, own, Some(4), dwords);
                // (Worked out of constants, not one.)
                let one = p.m.i32(1);
                let near = p.add(one, dwords);
                p.read(rows, near, Some(8), dwords);
                let near = p.add(one, 11 + 12 * dwords);
                p.read(raw, near, None, dwords);
                let far = p.m.i32(NEAR + 4 - 4 * dwords);
                p.read(raw, far, None, dwords);
                let far = p.m.i32(NEAR / STRIDE);
                p.read(rows, far, Some(4), dwords);
                reads += 2 * EACH;
            }
        }
        (p, reads)
    }

    /// Without the converter's checks the program puts out what it did with
    /// them, for any offset or element, and touches nothing that is not its
    /// view's but the first dword and what is near.
    #[test]
    fn unchecked_reads_give_what_checked_ones_give() {
        let (before, _) = reader();
        let (mut own, reads) = reader();
        assert_eq!(own.m.check_own_reads(), Ok(reads));
        // (Elements whose bytes wrap to the view's start in 32 bits.)
        let wraps = (1..=4u64).flat_map(|k| ((k << 32) / u64::from(STRIDE)) as u32 - 20..=((k << 32) / u64::from(STRIDE)) as u32);
        let inputs: Vec<u32> = (0..=80).chain([NEAR, 1 << 20, i32::MAX as u32]).chain(wraps).chain(u32::MAX - 20..=u32::MAX).collect();
        let mut differ = 0;
        for &input in &inputs {
            let (want, _) = run(&before.m, input, true);
            let (got, touched) = run(&own.m, input, false);
            assert_eq!(want.len(), before.outs);
            assert_eq!(got, want, "input {input}");
            // (A read that begins in its view may end past it, as with the converter's checks.)
            for at in touched {
                assert!(VIEWS.iter().any(|&(start, _)| (start..start + NEAR / 4).contains(&at)), "input {input}: dword {at}");
            }
            differ += usize::from(run(&before.m, input, false).0 != want);
        }
        assert_eq!(differ, inputs.len(), "the checks count here");
    }

    /// Only a read at a fixed offset near the start keeps its address, and a
    /// view is asked for its length once.
    #[test]
    fn a_near_read_keeps_its_address() {
        let (mut p, reads) = reader();
        let shape = |m: &Module| {
            let live = m.live();
            let of = |f: &dyn Fn(u32, &Inst) -> bool| (0..m.insts.len() as u32).filter(|&i| live[i as usize] && f(i, &m.insts[i as usize])).count();
            let i32t = |i: &Inst| m.types[i.ty.0 as usize] == TypeDef::Int(32);
            (of(&|_, i| matches!(i.op, Op::Select(..)) && i32t(i)), of(&|i, _| m.op_name(i) == Some("getDimensions")))
        };
        assert_eq!(shape(&p.m), (0, 0));
        p.m.check_own_reads().expect("reads alone");
        // (Every view is there raw and structured, with four widths.)
        let views = 2 * VIEWS.len();
        assert_eq!((reads, shape(&p.m)), (EACH * 4 * views, (FAR * 4 * views, views)));
    }

    /// What has no length stays as it is, and a program that does more with
    /// the heap's buffers than read them is left alone.
    #[test]
    fn other_programs_are_left_alone() {
        let raw = (RAW as u32, 0);
        // A root view's reads, and a texture's and a typed buffer's.
        let mut p = Made::new();
        let (root, texture, typed) = (p.view(None, raw), p.view(Some(1), (2, 0x409)), p.view(Some(2), (TYPED as u32, 0x409)));
        p.read(root, p.input, None, 4);
        for (name, h) in [("textureLoad.f32", texture), ("bufferLoad.f32", typed)] {
            let (code, i32t) = (p.m.i32(66), p.m.int(32));
            let x = p.op(name, Some(Attr::ReadOnly), i32t, vec![code, h, p.input]);
            p.out(x);
        }
        let made = p.m.insts.len();
        assert_eq!(p.m.check_own_reads(), Ok(0));
        assert_eq!(p.m.insts.len(), made, "nothing to check, nothing made");
        // A view that may be written, read alone, is as any other.
        let mut p = Made::new();
        let h = p.view(Some(1), (RAW as u32 | 0x5000, 0));
        p.read(h, p.input, None, 1);
        assert_eq!(p.m.check_own_reads(), Ok(1));
        for (name, props) in [
            ("rawBufferStore.i32", (RAW as u32 | 0x1000, 0)),
            ("rawBufferStore.f32", (STRUCTURED as u32 | 0x1000, STRIDE)),
            ("atomicBinOp.i32", (RAW as u32 | 0x1000, 0)),
            ("rawBufferLoad.i32", raw),
            ("rawBufferLoad.f32", (STRUCTURED as u32, 0)),
            ("rawBufferLoad.f32", (STRUCTURED as u32, 6)),
            ("bufferStore.f32", (TYPED as u32 | 0x1000, 0x409)),
            ("cbufferLoadLegacy.i32", (13, 256)),
        ] {
            let mut p = Made::new();
            let h = p.view(Some(1), raw);
            p.read(h, p.input, None, 2);
            let h = p.view(Some(2), props);
            let (code, mask, i32t) = (p.m.i32(1), p.m.i8(1), p.m.int(32));
            let x = p.op(name, None, i32t, vec![code, h, p.input, code, mask]);
            p.out(x);
            let made = p.m.insts.len();
            assert!(p.m.check_own_reads().is_err(), "{name} of {props:?}");
            assert_eq!(p.m.insts.len(), made, "{name} of {props:?}");
        }
    }
}
