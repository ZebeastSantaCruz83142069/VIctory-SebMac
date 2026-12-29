//! macOS port: a number's class asked of its bits by one integer compare
//! ([`Mac::class_bits`], `emit::Options::class_bits`).
//!
//! `v_cmp_class` names ten classes in a mask, and [`Lower::compare`] works
//! out the operand's class and takes that bit of the mask: some twenty
//! instructions. The masks the title's programs hold as constants nearly all
//! ask one thing that has nothing to do with the sign, and the numbers they
//! ask for are one end of the integers that `bits & 0x7FFF_FFFF` runs over:
//! zero, then the denormals, the normals, infinity, the NaNs. So an AND and
//! an unsigned compare say the same for every operand, NaNs, infinities,
//! zeros and denormals included.
//!
//! The bits are the operand's before its abs and neg, which change nothing
//! these masks ask for. (That is also what the console does with a denormal:
//! it never flushes it here. The long form negates by a subtraction, in which
//! the host may.) Masks that tell the two signs or the two kinds of NaN
//! apart, and masks that are no constant, are left to the long form.

use super::*;

#[cfg(test)]
thread_local! {
    /// How many compares this thread's translations asked in the short form.
    pub(in crate::emit) static TAKEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The compare of the bits without the sign, and what they are compared with,
/// that gives what class mask `mask` asks for (`f16`: of a 16-bit operand).
pub(in crate::emit) fn form(mask: u32, f16: bool) -> Option<(u8, u32)> {
    let infinity = if f16 { 0x7C00 } else { 0x7F80_0000 };
    Some(match mask & 0x3FF {
        // Either infinity.
        0x204 => (pred::EQ, infinity),
        // Either NaN.
        0x003 => (pred::IUGT, infinity),
        // An infinity or a NaN.
        0x207 => (pred::IUGE, infinity),
        // Neither.
        0x1F8 => (pred::IULT, infinity),
        // Either zero.
        0x060 => (pred::EQ, 0),
        _ => return None,
    })
}

impl Lower<'_> {
    /// `v_cmp_class` of a constant mask [`form`] knows; of any other nothing,
    /// and nothing is written.
    pub(super) fn class_by_bits(&mut self, inst: &Inst, f16: bool) -> Result<Option<V>, Why> {
        let Some((p, with)) = self.constant_mask(inst).and_then(|m| form(m, f16)) else {
            return Ok(None);
        };
        #[cfg(test)]
        TAKEN.set(TAKEN.get() + 1);
        crate::emit::switched::note(crate::emit::switched::CLASS_BITS);
        let c = self.cur;
        let x = if f16 { self.half_src(inst, 0)? } else { self.src_bits(inst, 0)? };
        let size = self.s.m.i32(if f16 { 0x7FFF } else { 0x7FFF_FFFF });
        let a = self.s.m.bin(c, Bin::And, x, size);
        let with = self.s.m.i32(with);
        Ok(Some(self.s.m.cmp(c, p, a, with)))
    }

    /// The class mask (source 1), if it is a constant.
    fn constant_mask(&self, inst: &Inst) -> Option<u32> {
        let Fields::Valu(v) = &inst.fields else {
            return None;
        };
        if v.sdwa.is_some() || (v.abs | v.neg) >> 1 & 1 != 0 {
            return None;
        }
        let r = match *v.src.get(1)? {
            Operand::Literal(x) => return Some(x),
            Operand::Const(c) => return crate::resource::inline(c),
            Operand::Scalar { code: NULL, .. } => return None,
            Operand::Scalar { code, .. } => Reg::S(code),
            Operand::Vector { reg, .. } => Reg::V(reg),
            Operand::Attr { .. } => return None,
        };
        match self.vals.get(&inst.read(r)?) {
            Some(&Val::I32(x)) => self.s.m.int_value(x).map(|m| m as u32),
            _ => None,
        }
    }
}
