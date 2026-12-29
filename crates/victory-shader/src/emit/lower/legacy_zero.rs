//! Mac (`Mac::legacy_zero`, `emit::Options::legacy_zero`,
//! `VICTORY_LEGACY_ZERO=1`): with the plain product for a legacy multiply
//! (`Mac::plain_legacy_mul`), zero times infinity is still 0 where the program
//! makes the infinity itself.
//!
//! The console's `v_mul_legacy_f32` gives 0 for zero times anything. The plain
//! product gives NaN for zero times infinity or NaN, and the title relies on
//! the 0: a vector of no length times its reciprocal length, `x / y` as `x`
//! times the reciprocal of a `y` of 0, `pow(0, 0)` as 0 times the logarithm of
//! 0. Testing both operands of every product costs what the plain product was
//! to save. So only a factor beside one the program has just made of a
//! reciprocal, a reciprocal root or a logarithm is tested, if what they were
//! made of may be zero.
//!
//! Not covered: an infinity out of memory, out of an exponential or a sum that
//! grew too large, and one that came by a join of two ways.
//!
//! The idea, and where the test is worth its place, are WinMac's #653
//! (jackforlife101, GPL-3.0); written anew.

use super::super::bitcode::{V, pred};
use super::Lower;

/// `dx.op.unary.f32`'s and `dx.op.binary.f32`'s operations.
const FABS: u32 = 6;
const FMIN: u32 = 36;

impl Lower<'_> {
    /// `product`, `a` times `b`, or 0 where one of them is zero and the other may
    /// be an infinity the program made.
    ///
    /// The product then has none of the marks of `Module::contract`, on
    /// purpose: "no NaNs" (`FastFloats::Every`) would let the host take the
    /// test away with it, and the others give nothing here, since what reads
    /// the product is the choice and not a sum it could be fused with.
    pub(super) fn legacy_zero(&mut self, a: V, b: V, product: V) -> V {
        if a == b {
            return product;
        }
        let tested: Vec<V> = [(a, b), (b, a)].into_iter().filter(|&(_, other)| self.s.m.made_infinite(other)).map(|(factor, _)| factor).collect();
        if tested.is_empty() {
            return product;
        }
        super::super::switched::note(super::super::switched::LEGACY_ZERO);
        // (A denormal counts as zero, as on the console; a NaN does not, and
        // the least of the two is the other one's then.)
        let c = self.cur;
        let sizes: Vec<V> = tested.iter().map(|&v| self.unary(FABS, v)).collect();
        let least = if let [x, y] = sizes[..] { self.binary(FMIN, x, y) } else { sizes[0] };
        let normal = self.s.m.f32(0x0080_0000);
        let is_zero = self.s.m.cmp(c, pred::OLT, least, normal);
        let zero = self.s.m.f32(0);
        self.s.m.select(c, is_zero, zero, product)
    }
}
