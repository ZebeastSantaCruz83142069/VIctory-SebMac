//! `Options::low_or` (mac, `VICTORY_LOW_OR=1`): the address of a dword next to
//! one that is read already is that one's with a bit or two set, not a sum.
//!
//! Mac: from Florida (codeberg.org/RobinWithoutBatman/florida-driving-sim,
//! v0.9.1, GPL-3.0-or-later), `emit/bitcode/opt/low_or.rs`, as it is but for
//! what it returns. Its author's words follow. That Apple's compiler then
//! joins the reads is theirs, too: measured by nobody yet.
//!
//! Strictly 0-ULP bit-exact known-zero-bits `Add -> Or` canonicalization for
//! scalar RO `rawBufferLoad.{f32,i32}` byte addresses.
//!
//! For any defined 32-bit integer `R` with `z = trailing_zeros(R) >= 3`, let
//! `bits = z.min(4)`, `step = 1 << bits` (`8` or `16`), `sub = off & (step - 1)`
//! in `{4, 8, 12}`, and `prefix = off - sub`. Whenever `H = R` (`prefix == 0`) or
//! an earlier same-block `add i32 R, prefix` anchors a scalar raw SRV read on the
//! same handle, `H` has `>= bits` trailing zero bits, so modulo `2^32`:
//!
//!   `(R + off) == (H + sub) == (H | sub)`
//!
//! Rewriting `add i32 R, off` -> `or i32 H, sub` requires ZERO bounds-check
//! assumptions, ZERO memory-alias assumptions, and ZERO new instructions, while
//! proving contiguity to Metal Shader Converter / Apple AGX's LoadStoreVectorizer.

use std::collections::BTreeMap;

use super::super::{Bin, Const, MdDef, Module, Op, Term, Ty, TypeDef, V, for_each_operand};

const MAX_OFF: u32 = 262_144;

#[derive(Default, Clone, Copy)]
struct Fact {
    /// One-based RPO order in reachable blocks; `0` means absent/unreachable.
    rank: usize,
    block: usize,
    zeros: Option<u32>,
    uses: usize,
    raw_uses: usize,
    first: Option<u32>,
    mixed: bool,
}

fn count_use(facts: &mut [Fact], v: V) {
    if let V::Inst(i) = v {
        facts[i as usize].uses += 1;
    }
}

fn binary_zeros(op: Bin, x: u32, y: u32, amount: Option<u32>) -> Option<u32> {
    Some(match op {
        Bin::And => x.max(y),
        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor => x.min(y),
        Bin::Mul => (x + y).min(32),
        Bin::Shl => (x + amount.filter(|&n| n < 32)?).min(32),
        _ => 0,
    })
}

impl Module {
    fn lo_int(&self, v: V) -> Option<u32> {
        match self.int_k(v) {
            Some((32, x)) => Some(x as u32),
            _ => None,
        }
    }

    fn lo_kind(&self, ty: Ty, name: &str) -> bool {
        matches!(&self.types[ty.0 as usize], TypeDef::Struct(Some(s), _) if s == name)
    }

    fn lo_undef(&self, v: V) -> bool {
        matches!(v, V::Const(i) if matches!(&self.consts[i as usize].1, Const::Undef))
    }

    /// Matches scalar `mask=1, align=4` `dx.op.rawBufferLoad.{f32,i32}` through an
    /// immutable raw SRV `annotateHandle(216, orig, ResourceProperties{11, 0})`.
    fn lo_read(&self, i: u32) -> Option<(u32, u32)> {
        let inst = &self.insts[i as usize];
        let Op::Call(f, args) = &inst.op else {
            return None;
        };
        let fun = &self.funcs[*f as usize];
        if fun.body {
            return None;
        }
        let ok_sig = match fun.name.as_str() {
            "dx.op.rawBufferLoad.f32" => self.lo_kind(inst.ty, "dx.types.ResRet.f32"),
            "dx.op.rawBufferLoad.i32" => self.lo_kind(inst.ty, "dx.types.ResRet.i32"),
            _ => false,
        };
        if !ok_sig {
            return None;
        }
        let &[code, V::Inst(h), V::Inst(p), second, mask, align] = args.as_slice() else {
            return None;
        };
        if self.lo_int(code) != Some(139)
            || self.int_bits(self.insts[p as usize].ty) != Some(32)
            || !matches!(
                second,
                V::Const(ci)
                    if self.int_bits(self.consts[ci as usize].0) == Some(32)
                        && matches!(self.consts[ci as usize].1, Const::Undef)
            )
            || self.int_k(mask) != Some((8, 1))
            || self.lo_int(align) != Some(4)
        {
            return None;
        }
        let ann = &self.insts[h as usize];
        let Op::Call(a, fields) = &ann.op else {
            return None;
        };
        let &[opcode, V::Inst(original), V::Const(k)] = fields.as_slice() else {
            return None;
        };
        let (ty, Const::Aggregate(props)) = &self.consts[k as usize] else {
            return None;
        };
        let &[one, two] = props.as_slice() else {
            return None;
        };
        (self.lo_kind(ann.ty, "dx.types.Handle")
            && self.insts[original as usize].ty == ann.ty
            && self.funcs[*a as usize].name == "dx.op.annotateHandle"
            && self.lo_int(opcode) == Some(216)
            && self.lo_kind(*ty, "dx.types.ResourceProperties")
            && self.lo_int(V::Const(one)) == Some(11)
            && self.lo_int(V::Const(two)) == Some(0))
        .then_some((h, p))
    }

    fn lo_zeros(&self, facts: &[Fact], i: u32) -> Option<u32> {
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty) != Some(32) {
            return None;
        }
        let Op::Bin(op, a, b) = inst.op else {
            let mut invalid = false;
            if !matches!(&inst.op, Op::Call(..)) {
                for_each_operand(&inst.op, |v| invalid |= self.lo_undef(v));
            }
            return (!invalid).then_some(0);
        };
        let z = |v| match v {
            V::Inst(j) => facts[j as usize].zeros,
            V::Const(_) => self.lo_int(v).map(u32::trailing_zeros),
            _ => None,
        };
        binary_zeros(op, z(a)?, z(b)?, self.lo_int(b))
    }

    fn lo_add(&self, i: u32) -> Option<(u32, u32)> {
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty) != Some(32) {
            return None;
        }
        let Op::Bin(Bin::Add, a, b) = inst.op else {
            return None;
        };
        let (root, k) = match (a, b) {
            (V::Inst(root), k @ V::Const(_)) | (k @ V::Const(_), V::Inst(root)) => (root, k),
            _ => return None,
        };
        Some((root, self.lo_int(k)?))
    }

    /// Rewrites proven-disjoint scalar raw-buffer address additions `add i32 R, off`
    /// into bit-exact `or i32 H, sub` (`sub ∈ {4, 8, 12}`). How many.
    pub(crate) fn low_or(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let tree = self.dominator_tree();
        let mut facts = vec![Fact::default(); self.insts.len()];
        let mut rank = 0usize;

        for &b in &tree.order {
            let block = &self.blocks[b];
            for &i in block.phis.iter().chain(&block.body) {
                rank += 1;
                let zeros = self.lo_zeros(&facts, i);
                let here = &mut facts[i as usize];
                if here.rank != 0 {
                    return 0;
                }
                here.rank = rank;
                here.zeros = zeros;
                here.block = b;
                for_each_operand(&self.insts[i as usize].op, |v| count_use(&mut facts, v));
                if let Some((h, p)) = self.lo_read(i) {
                    let f = &mut facts[p as usize];
                    f.raw_uses += 1;
                    if *f.first.get_or_insert(h) != h {
                        f.mixed = true;
                    }
                }
            }
            if let Some(Term::CondBr(v, _, _)) = block.term {
                count_use(&mut facts, v);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = md {
                count_use(&mut facts, *v);
            }
        }

        let mut edits: BTreeMap<u32, Option<(u32, u32)>> = BTreeMap::new();
        for &b in &tree.order {
            let mut source: BTreeMap<(u32, u32, u32), u32> = BTreeMap::new();
            let mut rows: Vec<(u32, u32, u32, u32)> = Vec::new();
            for &i in &self.blocks[b].body {
                let Some((h, p)) = self.lo_read(i) else {
                    continue;
                };
                let addr = facts[p as usize];
                let use_pos = facts[i as usize].rank;
                let handle_pos = facts[h as usize].rank;
                if addr.rank == 0
                    || addr.rank >= use_pos
                    || handle_pos == 0
                    || handle_pos >= use_pos
                    || addr.zeros.is_none()
                {
                    continue;
                }
                if let Some((root, off)) = self.lo_add(p) {
                    if off > MAX_OFF || addr.block != b {
                        continue;
                    }
                    source.entry((h, root, off)).or_insert(p);
                    rows.push((h, root, off, p));
                }
                if addr.zeros.is_some_and(|z| z >= 3) {
                    source.entry((h, p, 0)).or_insert(p);
                }
            }
            for (h, root, off, p) in rows {
                let addr = facts[p as usize];
                if addr.mixed || addr.first != Some(h) || addr.uses != addr.raw_uses {
                    continue;
                }
                let r = facts[root as usize];
                let Some(z) = r.zeros else {
                    continue;
                };
                if z < 3 || r.rank == 0 || r.rank >= addr.rank {
                    continue;
                }
                let bits = z.min(4);
                let step = 1u32 << bits;
                let sub = off & (step - 1);
                if !matches!(sub, 4 | 8 | 12) {
                    continue;
                }
                let prefix = off - sub;
                let Some(&head) = source.get(&(h, root, prefix)) else {
                    continue;
                };
                let at = facts[head as usize];
                if at.rank < r.rank
                    || at.rank >= addr.rank
                    || !at.zeros.is_some_and(|n| n >= bits)
                    || (head != root && (at.block != b || self.lo_add(head) != Some((root, prefix))))
                    || (head == root && prefix != 0)
                {
                    continue;
                }
                let cand = Some((head, sub));
                let slot = edits.entry(p).or_insert(cand);
                if *slot != cand {
                    *slot = None;
                }
            }
        }

        let mut changed = 0;
        for (p, edit) in edits {
            let Some((head, sub)) = edit else {
                continue;
            };
            let lit = self.i32(sub);
            self.insts[p as usize].op = Op::Bin(Bin::Or, V::Inst(head), lit);
            changed += 1;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Attr;

    fn make_raw_srv_handles(m: &mut Module, b: usize) -> (V, V, V, V, V) {
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let i8p = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let res_f32 = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let res_i32 = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        let _ = m.ptr(ann_ty);
        let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let rf_ty = m.func_ty(res_f32, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        let _ = m.ptr(rf_ty);
        let rf_fn = m.function("dx.op.rawBufferLoad.f32", rf_ty, Some(Attr::ReadOnly), false);
        let ri_ty = m.func_ty(res_i32, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        let _ = m.ptr(ri_ty);
        let ri_fn = m.function("dx.op.rawBufferLoad.i32", ri_ty, Some(Attr::ReadOnly), false);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let _ = m.ptr(tid_ty);
        let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);

        let hsrc_ty = m.func_ty(handle_ty, vec![i32t]);
        let _ = m.ptr(hsrc_ty);
        let hsrc_fn = m.function("dx.op.createHandleFromBinding", hsrc_ty, Some(Attr::ReadNone), false);
        let c217 = m.i32(217);
        let raw_h = m.call(b, hsrc_fn, vec![c217]);
        let c216 = m.i32(216);
        let p11 = m.i32(11);
        let p0 = m.i32(0);
        let p1 = m.i32(1);
        let srv_props = m.aggregate(props_ty, &[p11, p0]);
        let uav_props = m.aggregate(props_ty, &[p11, p1]);
        let srv_h = m.call(b, ann_fn, vec![c216, raw_h, srv_props]);
        let uav_h = m.call(b, ann_fn, vec![c216, raw_h, uav_props]);
        (srv_h, uav_h, rf_fn, ri_fn, tid_fn)
    }

    #[test]
    fn low_or_rewrites_aligned_f32_and_i32_scalar_raw_loads_to_or() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let f32t = m.float();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        let _ = m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);
        let b0 = m.new_block();

        let (srv_h, _, rf_fn, ri_fn, tid_fn) = make_raw_srv_handles(&mut m, b0);
        let sink_ty = m.func_ty(void, vec![f32t, i32t]);
        let _ = m.ptr(sink_ty);
        let sink_fn = m.function("dx.op.sink", sink_ty, None, false);

        let c93 = m.i32(93);
        let c0 = m.i32(0);
        let c4 = m.i32(4);
        let c16 = m.i32(16);
        let c20 = m.i32(20);
        let c24 = m.i32(24);
        let c28 = m.i32(28);
        let op139 = m.i32(139);
        let undef = m.undef(i32t);
        let m1 = m.i8(1);

        let tid = m.call(b0, tid_fn, vec![c93, c0]);
        let root = m.bin(b0, Bin::Shl, tid, c4);
        let a16 = m.bin(b0, Bin::Add, root, c16);
        let a20 = m.bin(b0, Bin::Add, root, c20);
        let a24 = m.bin(b0, Bin::Add, root, c24);
        let a28 = m.bin(b0, Bin::Add, root, c28);

        let ld0 = m.call(b0, rf_fn, vec![op139, srv_h, a16, undef, m1, c4]);
        let ld1 = m.call(b0, rf_fn, vec![op139, srv_h, a20, undef, m1, c4]);
        let ld2 = m.call(b0, rf_fn, vec![op139, srv_h, a24, undef, m1, c4]);
        let ld3 = m.call(b0, ri_fn, vec![op139, srv_h, a28, undef, m1, c4]);
        let x0 = m.extract(b0, ld0, 0);
        let x1 = m.extract(b0, ld1, 0);
        let x2 = m.extract(b0, ld2, 0);
        let x3 = m.extract(b0, ld3, 0);
        let s0 = m.bin(b0, Bin::Add, x0, x1);
        let s1 = m.bin(b0, Bin::Add, s0, x2);
        let _ = m.call(b0, sink_fn, vec![s1, x3]);
        m.terminate(b0, Term::Ret);

        let V::Inst(a16_i) = a16 else { unreachable!() };
        let V::Inst(a20_i) = a20 else { unreachable!() };
        let V::Inst(a24_i) = a24 else { unreachable!() };
        let V::Inst(a28_i) = a28 else { unreachable!() };

        assert_eq!(m.low_or(), 3);
        assert!(matches!(m.insts[a16_i as usize].op, Op::Bin(Bin::Add, _, _)));
        for (id, expected_sub) in [(a20_i, 4u32), (a24_i, 8u32), (a28_i, 12u32)] {
            match m.insts[id as usize].op {
                Op::Bin(Bin::Or, base, k) => {
                    assert_eq!(base, a16);
                    assert_eq!(m.lo_int(k), Some(expected_sub));
                }
                ref other => panic!("expected Or(a16, {expected_sub}), got {other:?}"),
            }
        }
    }

    /// Ours: reads all along a root of 1 to 64 bytes' alignment, in both orders:
    /// every address is the one it was, for thread numbers of every low bits,
    /// and near the top, where a sum turns over. The pass does something where
    /// it may (8 bytes and more) and nothing where not.
    #[test]
    fn every_address_is_the_one_it_was() {
        fn value(m: &Module, v: V, thread: V, n: u32) -> u32 {
            if v == thread {
                return n;
            }
            match v {
                V::Inst(i) => match m.insts[i as usize].op {
                    Op::Bin(op, a, b) => {
                        let (a, b) = (value(m, a, thread, n), value(m, b, thread, n));
                        match op {
                            Bin::Add => a.wrapping_add(b),
                            Bin::Or => a | b,
                            Bin::Shl => a << b,
                            _ => panic!("{op:?}"),
                        }
                    }
                    ref op => panic!("{op:?}"),
                },
                _ => m.lo_int(v).expect("a number"),
            }
        }
        for shift in 0..7 {
            for backwards in [false, true] {
                let build = || {
                    let mut m = Module::default();
                    let (void, i32t) = (m.void(), m.int(32));
                    let main_ty = m.func_ty(void, vec![]);
                    m.function("main", main_ty, None, true);
                    let b = m.new_block();
                    let (srv, _, load, _, thread) = make_raw_srv_handles(&mut m, b);
                    let [c93, c0, c4, c139, by] = [93, 0, 4, 139, shift].map(|k| m.i32(k));
                    let (undef, mask) = (m.undef(i32t), m.i8(1));
                    let thread = m.call(b, thread, vec![c93, c0]);
                    let root = m.bin(b, Bin::Shl, thread, by);
                    let mut offsets: Vec<u32> = (1..=20).map(|k| 4 * k).collect();
                    if backwards {
                        offsets.reverse();
                    }
                    let mut at = vec![(root, 0)];
                    at.extend(offsets.into_iter().map(|off| {
                        let k = m.i32(off);
                        (m.bin(b, Bin::Add, root, k), off)
                    }));
                    for &(a, _) in &at {
                        m.call(b, load, vec![c139, srv, a, undef, mask, c4]);
                    }
                    m.terminate(b, Term::Ret);
                    (m, thread, at)
                };
                let (mut m, thread, at) = build();
                let changed = m.low_or();
                assert_eq!(changed > 0, shift >= 3, "a shift of {shift}, backwards {backwards}");
                for n in (0..64).chain(u32::MAX - 64..=u32::MAX) {
                    for &(a, off) in &at {
                        assert_eq!(value(&m, a, thread, n), (n << shift).wrapping_add(off), "a shift of {shift}, thread {n:#x}, {off} on");
                    }
                }
            }
        }
    }

    #[test]
    fn low_or_rejects_unaligned_root_extra_use_and_uav() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let f32t = m.float();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        let _ = m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);
        let b0 = m.new_block();

        let (srv_h, uav_h, rf_fn, _, tid_fn) = make_raw_srv_handles(&mut m, b0);
        let sink_ty = m.func_ty(void, vec![f32t, f32t, f32t, i32t]);
        let _ = m.ptr(sink_ty);
        let sink_fn = m.function("dx.op.sink", sink_ty, None, false);

        let c93 = m.i32(93);
        let c0 = m.i32(0);
        let c2 = m.i32(2);
        let c4 = m.i32(4);
        let op139 = m.i32(139);
        let undef = m.undef(i32t);
        let m1 = m.i8(1);

        let tid = m.call(b0, tid_fn, vec![c93, c0]);
        let r_unaligned = m.bin(b0, Bin::Shl, tid, c2);
        let u_add = m.bin(b0, Bin::Add, r_unaligned, c4);
        let _ = m.call(b0, rf_fn, vec![op139, srv_h, r_unaligned, undef, m1, c4]);
        let ld_u = m.call(b0, rf_fn, vec![op139, srv_h, u_add, undef, m1, c4]);
        let eu = m.extract(b0, ld_u, 0);

        let r_ok = m.bin(b0, Bin::Shl, tid, c4);
        let a_esc = m.bin(b0, Bin::Add, r_ok, c4);
        let _ = m.call(b0, rf_fn, vec![op139, srv_h, r_ok, undef, m1, c4]);
        let ld_e = m.call(b0, rf_fn, vec![op139, srv_h, a_esc, undef, m1, c4]);
        let ee = m.extract(b0, ld_e, 0);

        let a_uav = m.bin(b0, Bin::Add, r_ok, c4);
        let _ = m.call(b0, rf_fn, vec![op139, uav_h, r_ok, undef, m1, c4]);
        let ld_v = m.call(b0, rf_fn, vec![op139, uav_h, a_uav, undef, m1, c4]);
        let ev = m.extract(b0, ld_v, 0);

        let _ = m.call(b0, sink_fn, vec![eu, ee, ev, a_esc]);
        m.terminate(b0, Term::Ret);

        assert_eq!(m.low_or(), 0);
    }
}
