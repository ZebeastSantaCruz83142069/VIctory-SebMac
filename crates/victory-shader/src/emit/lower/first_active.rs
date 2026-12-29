//! Mac (`Mac::first_active`, `emit::Options::first_active`,
//! `VICTORY_FIRST_ACTIVE_LANE=1`): `v_readfirstlane_b32` under a narrowed
//! EXEC. After WinMac 7303f0d9 (kali113; found by alexesprit), GPL-3.0-or-later.
//!
//! The console reads the first lane whose EXEC bit is set, the translation
//! the first host lane that runs the block. They are one lane where a branch
//! turned the others off. Where the program narrows EXEC and goes on without
//! a branch, every lane still runs the block, and the host's first may be a
//! lane the program turned off.
//!
//! There the lane is the lowest set bit of EXEC's ballot, taken in the block
//! that writes EXEC ([`Lower::mask_dword`]). With no lane left on it is the
//! host's first lane, as without the switch (the console reads lane 0).
//!
//! Only where the lanes are the console's one to one: a compute program of
//! 32-lane console waves on a host of 32-lane waves. A value the same in
//! every lane is read as before, since any lane holds it; so is one whose
//! EXEC no ballot gives.

use super::{Attr, Lower, Parts, V, pred};
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Reg};
use crate::native::StageIo;

/// Whether `x` is a program this is for: with the switch, of the kind above,
/// with a first-lane read under a guard.
pub(super) fn wanted(x: &Parts) -> bool {
    x.mac.first_active
        && !x.native.wave64
        && x.host_wave32
        && matches!(x.native.io, StageIo::Cs(_))
        && x.p.blocks.iter().zip(&x.st.guards).any(|(b, guards)| {
            b.insts.iter().zip(guards).any(|(i, g)| g.is_some() && i.name() == "v_readfirstlane_b32")
        })
}

impl Lower<'_> {
    /// `x` (the source of the first-lane read `inst`) in the first lane of
    /// `inst`'s EXEC; `None` where the host's first lane is to be read.
    pub(super) fn first_active_lane(&mut self, inst: &Inst, x: V) -> Option<V> {
        if !wanted(self.x) {
            return None;
        }
        let b = self.cur_ir;
        let i = self.x.p.blocks[b].insts.iter().position(|q| std::ptr::eq(q, inst))?;
        self.x.st.guards[b][i]?;
        if let Fields::Valu(v) = &inst.fields
            && let Some(&Operand::Vector { reg, .. }) = v.src.first()
            && inst.read(Reg::V(reg)).is_some_and(|x| self.alike.contains(&x))
        {
            return None;
        }
        let on = self.mask_dword(inst.read(Reg::S(EXEC))?).ok()?;
        let c = self.cur;
        let zero = self.s.m.i32(0);
        // FirstbitLo: the lowest bit set.
        let lowest = self.unary_bits(c, 32, on);
        let none = self.s.m.cmp(c, pred::EQ, on, zero);
        // (Lane 0 where none is on: what it gives is not used.)
        let lane = self.s.m.select(c, none, zero, lowest);
        let own = self.read_lane(x, lane);
        let first = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, self.s.t.i32, 118, &[x]);
        Some(self.s.m.select(c, none, first, own))
    }
}
