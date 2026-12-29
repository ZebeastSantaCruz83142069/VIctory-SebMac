//! `Options::root_powers` (mac, `VICTORY_ROOT_POWERS=1`): a power of -1.5 is
//! the cube of a reciprocal root, not a logarithm and an exponential.
//!
//! The title's compiler writes `pow(x, 1.5)` as `exp2(1.5 * log2(x))` and
//! divides by it: in the fog's phase functions, several times a ray and once
//! a step. A GPU has the reciprocal root as one instruction, and three
//! products are cheap; the last bits differ.
//!
//! The same numbers at the ends: of a zero of either sign an infinity, of an
//! infinity 0, of a number below zero or a NaN a NaN (so the third factor is
//! the root's size: of -0 the root is minus infinity).
//!
//! Mac: the idea is larp's (larp-macos 7ee22266, GPL-3.0; its fast forms of
//! two fog programs); nothing of its shaders is taken, this is a rule over
//! what the lowering made of any program.

use super::super::{Bin, Cast, Const, Inst, Module, Op, TypeDef, V, for_each_operand};

/// `dx.op.unary.f32`'s operations.
const FABS: u32 = 6;
const EXP: u32 = 21;
const LOG: u32 = 23;
const RSQRT: u32 = 25;

impl Module {
    /// Makes roots of such powers. How many.
    pub(crate) fn root_powers(&mut self) -> usize {
        let Some(&unary) = self.func_ids.get("dx.op.unary.f32") else { return 0 };
        // What reads each exponential: only one that is divided by, and
        // nothing else, goes.
        let mut reads = vec![0u32; self.insts.len()];
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(j) = v {
                        reads[j as usize] += 1;
                    }
                });
            }
        }
        let mut made = 0;
        for b in 0..self.blocks.len() {
            let mut at = 0;
            while at < self.blocks[b].body.len() {
                let i = self.blocks[b].body[at];
                at += 1;
                let Some(x) = self.power_divided_by(unary, i, &reads) else { continue };
                let float = self.insts[i as usize].ty;
                let [abs, rsqrt] = [FABS, RSQRT].map(|op| self.i32(op));
                let mut before = |m: &mut Module, op: Op| {
                    let new = m.insts.len() as u32;
                    m.insts.push(Inst { ty: float, op });
                    m.blocks[b].body.insert(at - 1, new);
                    at += 1;
                    V::Inst(new)
                };
                let root = before(self, Op::Call(unary, vec![rsqrt, x]));
                let square = before(self, Op::Bin(Bin::Mul, root, root));
                let size = before(self, Op::Call(unary, vec![abs, root]));
                self.insts[i as usize].op = Op::Bin(Bin::Mul, square, size);
                made += 1;
            }
        }
        made
    }

    /// `x`, where instruction `i` is `1 / exp2(1.5 * log2(x))` and nothing else
    /// reads the exponential.
    fn power_divided_by(&self, unary: u32, i: u32, reads: &[u32]) -> Option<V> {
        let of = |v: V, op: u32| match v {
            V::Inst(j) => match &self.insts[j as usize].op {
                Op::Call(f, args) if *f == unary && args.len() == 2 && self.int_value(args[0]) == Some(i64::from(op)) => Some((j, args[1])),
                _ => None,
            },
            _ => None,
        };
        let Op::Bin(Bin::SDiv | Bin::DivArcp, one, power) = self.insts[i as usize].op else { return None };
        if self.float_bits(one) != Some(1.0f32.to_bits()) {
            return None;
        }
        let (exp, scaled) = of(power, EXP)?;
        let V::Inst(scaled) = scaled else { return None };
        let Op::Bin(Bin::Mul, a, b) = self.insts[scaled as usize].op else { return None };
        let log = match [a, b].map(|v| self.float_bits(v) == Some(1.5f32.to_bits())) {
            [true, false] => b,
            [false, true] => a,
            _ => return None,
        };
        let (_, x) = of(log, LOG)?;
        (reads[exp as usize] == 1).then_some(x)
    }

    /// The bits of a float that is a constant, or an integer one's bits.
    fn float_bits(&self, v: V) -> Option<u32> {
        match v {
            V::Const(c) => match self.consts[c as usize].1 {
                Const::Float(bits) => Some(bits),
                _ => None,
            },
            V::Inst(i) => match self.insts[i as usize] {
                Inst { ty, op: Op::Cast(Cast::Bitcast, of) } if self.types[ty.0 as usize] == TypeDef::Float => self.int_k(of).filter(|k| k.0 == 32).map(|k| k.1 as u32),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V};
    use super::*;

    /// How a program writes the power.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Written {
        Plain,
        /// The factor on the other side, and a constant that is an integer's bits.
        Turned,
        /// Another power.
        Two,
        /// Over another number than one.
        Half,
        /// The power itself is read, too.
        Read,
    }

    /// A program of one number: that power of it, stored.
    fn program(how: Written, division: Bin) -> (Module, V, V) {
        let mut m = Module::default();
        let (i32t, f32t, void) = (m.int(32), m.float(), m.void());
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let one = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(one);
        let unary = m.function("dx.op.unary.f32", one, Some(Attr::ReadNone), false);
        let input = m.func_ty(f32t, vec![i32t]);
        m.ptr(input);
        let input = m.function("dx.op.input.f32", input, Some(Attr::ReadNone), false);
        let sink = m.func_ty(void, vec![f32t]);
        m.ptr(sink);
        let sink = m.function("dx.op.sink", sink, None, false);
        let b = m.new_block();
        let [log, exp, zero] = [LOG, EXP, 0].map(|k| m.i32(k));
        let x = m.call(b, input, vec![zero]);
        let log = m.call(b, unary, vec![log, x]);
        let factor = if how == Written::Two { 2.0f32 } else { 1.5 };
        let scaled = if how == Written::Turned {
            let k = m.i32(factor.to_bits());
            let k = m.cast(b, Cast::Bitcast, k, f32t);
            m.bin(b, Bin::Mul, k, log)
        } else {
            let k = m.f32(factor.to_bits());
            m.bin(b, Bin::Mul, log, k)
        };
        let power = m.call(b, unary, vec![exp, scaled]);
        if how == Written::Read {
            m.call(b, sink, vec![power]);
        }
        let one = m.f32(if how == Written::Half { 0.5f32 } else { 1.0 }.to_bits());
        let r = m.bin(b, division, one, power);
        m.call(b, sink, vec![r]);
        m.terminate(b, Term::Ret);
        (m, x, r)
    }

    fn value(m: &Module, v: V, x: (V, f32)) -> f32 {
        if v == x.0 {
            return x.1;
        }
        if let Some(bits) = m.float_bits(v) {
            return f32::from_bits(bits);
        }
        let V::Inst(i) = v else { panic!("{v:?}") };
        match &m.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                let (a, b) = (value(m, *a, x), value(m, *b, x));
                match op {
                    Bin::Mul => a * b,
                    Bin::SDiv | Bin::DivArcp => a / b,
                    op => panic!("{op:?}"),
                }
            }
            Op::Call(_, args) => {
                let a = value(m, args[1], x);
                match m.int_value(args[0]).unwrap() as u32 {
                    FABS => a.abs(),
                    EXP => a.exp2(),
                    LOG => a.log2(),
                    RSQRT => 1.0 / a.sqrt(),
                    op => panic!("{op}"),
                }
            }
            op => panic!("{op:?}"),
        }
    }

    /// The same number to the last few bits over all a float can be, the same
    /// infinities, zeros and NaNs, and the instructions in an order that holds.
    #[test]
    fn a_power_of_minus_one_and_a_half_is_a_root_cubed() {
        let ends = [0.0f32, -0.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, -1.0, -1e-30, f32::MAX, f32::MIN_POSITIVE];
        for how in [Written::Plain, Written::Turned] {
            for division in [Bin::SDiv, Bin::DivArcp] {
                let (old, x, r) = program(how, division);
                let mut new = old.clone();
                assert_eq!(new.root_powers(), 1);
                let mut seen = Vec::new();
                for &i in &new.blocks[0].body {
                    for_each_operand(&new.insts[i as usize].op, |v| assert!(!matches!(v, V::Inst(j) if !seen.contains(&j))));
                    seen.push(i);
                }
                for x in ends.into_iter().map(|e| (x, e)) {
                    let (old, new) = (value(&old, r, x), value(&new, r, x));
                    assert!(old.to_bits() == new.to_bits() || old.is_nan() && new.is_nan(), "{x:?}: {old} {new}");
                }
                for n in 0..4000 {
                    let at = ((n as f32 - 2000.0) / 100.0).exp2();
                    let exact = f64::from(at).powf(-1.5);
                    let new = f64::from(value(&new, r, (x, at)));
                    assert!((new / exact - 1.0).abs() < 4e-7, "{at}: {new} for {exact}");
                }
                // Once is enough.
                assert_eq!(new.root_powers(), 0);
            }
        }
    }

    #[test]
    fn any_other_power_stays() {
        for how in [Written::Two, Written::Half, Written::Read] {
            assert_eq!(program(how, Bin::DivArcp).0.root_powers(), 0, "{how:?}");
        }
        assert_eq!(program(Written::Plain, Bin::Mul).0.root_powers(), 0);
    }
}
