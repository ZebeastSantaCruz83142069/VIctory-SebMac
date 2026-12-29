//! Whether a program makes an infinity of a number itself, for
//! `lower::legacy_zero`, which says what of it is not seen.

use super::{Bin, Cast, Const, Module, Op, TypeDef, V};

/// `dx.op.unary.f32`'s and `dx.op.binary.f32`'s operations.
const FABS: i64 = 6;
const LOG: i64 = 23;
const SQRT: i64 = 24;
const RSQRT: i64 = 25;
const FMAX: i64 = 35;
const FMIN: i64 = 36;

/// How far back a number is followed.
const STEPS: usize = 12;

impl Module {
    /// Whether the f32 `v` is a reciprocal, a reciprocal root or a logarithm of
    /// what may be zero, or such a one with another sign, root, constant factor
    /// or chosen among others.
    pub fn made_infinite(&self, v: V) -> bool {
        self.infinite(v, STEPS)
    }

    fn infinite(&self, v: V, steps: usize) -> bool {
        let (V::Inst(i), Some(steps)) = (v, steps.checked_sub(1)) else { return false };
        let of = |v: V| self.infinite(v, steps);
        let inst = &self.insts[i as usize];
        let float = self.types[inst.ty.0 as usize] == TypeDef::Float;
        match &inst.op {
            Op::Cast(Cast::Bitcast, x) => of(*x),
            Op::Select(_, x, y) => of(*x) || of(*y),
            Op::Bin(Bin::SDiv | Bin::DivArcp, _, by) if float => self.may_be_zero(*by, steps),
            Op::Bin(Bin::Mul, x, y) if float => self.bits_known(*x).is_some() && of(*y) || self.bits_known(*y).is_some() && of(*x),
            // (A sign cleared, set or turned.)
            Op::Bin(Bin::And | Bin::Or | Bin::Xor, x, k) if matches!(self.int_value(*k).map(|k| k as u32), Some(0x7FFF_FFFF | 0x8000_0000)) => of(*x),
            Op::Call(_, args) if float => match (args.first().and_then(|&k| self.int_value(k)), args.get(1..)) {
                (Some(FABS | SQRT), Some(&[x])) => of(x),
                (Some(LOG | RSQRT), Some(&[x])) => self.may_be_zero(x, steps),
                (Some(FMAX | FMIN), Some(&[x, y])) => of(x) || of(y),
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether `v` may be zero, as far as is seen: not a constant that is not,
    /// nor the greater of anything and such a one above zero.
    fn may_be_zero(&self, v: V, steps: usize) -> bool {
        if let Some(bits) = self.bits_known(v) {
            return bits & 0x7F80_0000 == 0;
        }
        let (V::Inst(i), Some(steps)) = (v, steps.checked_sub(1)) else { return true };
        match &self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, x) => self.may_be_zero(*x, steps),
            Op::Call(_, args) => match (args.first().and_then(|&k| self.int_value(k)), args.get(1..)) {
                (Some(FMAX), Some(&[x, y])) => ![x, y].iter().any(|&k| self.bits_known(k).is_some_and(|bits| (0x0080_0000..=0x7F80_0000).contains(&bits))),
                (Some(FABS | SQRT), Some(&[x])) => self.may_be_zero(x, steps),
                _ => true,
            },
            _ => true,
        }
    }

    /// The bits of a number that is a constant, or an integer one's bits.
    fn bits_known(&self, v: V) -> Option<u32> {
        match v {
            V::Const(c) => match self.consts[c as usize].1 {
                Const::Float(bits) => Some(bits),
                _ => None,
            },
            V::Inst(i) => match self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, x) => self.int_value(x).map(|k| k as u32),
                _ => None,
            },
            _ => None,
        }
    }
}
