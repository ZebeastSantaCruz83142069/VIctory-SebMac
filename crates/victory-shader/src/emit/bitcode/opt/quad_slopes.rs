//! `Options::quad_slopes` (mac, `VICTORY_QUAD_SLOPES=1`): the difference of two
//! reads of the lanes beside is a derivative, one instruction of the GPU.
//!
//! The title's main shading takes its slopes by hand: a value of the quad's
//! top right lane, or of its bottom left one, less that of the top left. That
//! is what D3D calls the coarse derivative (`ddx_coarse`, `ddy_coarse`), and
//! three reads of other lanes, twice a value.
//!
//! What it changes: the reads give all four lanes the same slope. Metal has one
//! kind of derivative, and on an M1 Max that is each row's own across and each
//! column's own down (a probe outside the game, 27 December 2026: all of 96,338
//! pixels). So the upper row's slope across and the left column's down are the
//! same numbers as before, the other ones are not. That is why it is asked for
//! by a switch, for the programs in [`PROGRAMS`] alone.
//!
//! No branch parts a quad where they are taken: in that program all ten stand
//! behind branches on constants of the draw (`s_cbranch` on scalars, no lane is
//! masked there), so all four pixels come to them or none does. Where some do
//! not, a row's own slope would ask a pixel that never made the value.
//!
//! Mac: the idea is vodka-macos's (its form of this program, GPL-3.0); nothing
//! of its shader is taken, this is a rule over what the lowering made.

use super::super::{Attr, Bin, Cast, Inst, Module, Op, TypeDef, V, for_each_operand};

/// `dx.op.unary.f32`'s operations.
const DDX_COARSE: u32 = 83;
const DDY_COARSE: u32 = 84;

/// The programs whose slopes are taken so, by the first 16 hex digits of their
/// container's BLAKE3 (as the shader cache names them): the title's main
/// shading of buildings, roads and cars.
const PROGRAMS: [&str; 1] = ["43e24028d4a1faef"];

/// Whether `VICTORY_QUAD_SLOPES` is for the program whose container has the
/// BLAKE3 `hash` (its first 16 hex digits): what a caller sets
/// `emit::Options::quad_slopes` by.
pub fn takes_quad_slopes(hash: &str) -> bool {
    PROGRAMS.contains(&hash)
}

impl Module {
    /// Makes derivatives of such differences. How many.
    pub(crate) fn quad_slopes(&mut self) -> usize {
        let Some(&read) = self.func_ids.get("dx.op.quadReadLaneAt.i32") else { return 0 };
        let mut made = 0;
        for b in 0..self.blocks.len() {
            let mut at = 0;
            while at < self.blocks[b].body.len() {
                let i = self.blocks[b].body[at];
                at += 1;
                let Some((x, slope)) = self.slope(read, b, i) else { continue };
                let float = self.insts[i as usize].ty;
                let x = match self.as_float(x) {
                    Some(x) => x,
                    None => {
                        let new = self.insts.len() as u32;
                        self.insts.push(Inst { ty: float, op: Op::Cast(Cast::Bitcast, x) });
                        self.blocks[b].body.insert(at - 1, new);
                        at += 1;
                        V::Inst(new)
                    }
                };
                let int = self.int(32);
                let unary = self.func_ty(float, vec![int, float]);
                self.ptr(unary);
                let V::Func(unary) = self.function("dx.op.unary.f32", unary, Some(Attr::ReadNone), false) else { unreachable!() };
                let slope = self.i32(slope);
                self.insts[i as usize].op = Op::Call(unary, vec![slope, x]);
                made += 1;
            }
        }
        if made != 0 {
            self.drop_unread(read);
        }
        made
    }

    /// What instruction `i` of block `b` is the slope of, and the derivative's
    /// number, where it is a difference of two reads made in the same block (so
    /// that the same lanes are there for all three).
    fn slope(&self, read: u32, b: usize, i: u32) -> Option<(V, u32)> {
        let Inst { ty, op: Op::Bin(Bin::Sub, there, here) } = self.insts[i as usize] else { return None };
        if self.types[ty.0 as usize] != TypeDef::Float {
            return None;
        }
        let (x, to) = self.read_beside(read, b, there)?;
        let (y, from) = self.read_beside(read, b, here)?;
        match (x == y, from, to) {
            (true, 0, 1) => Some((x, DDX_COARSE)),
            (true, 0, 2) => Some((x, DDY_COARSE)),
            _ => None,
        }
    }

    /// The value and the lane, where float `v` is a read of a quad's lane made
    /// in block `b`.
    fn read_beside(&self, read: u32, b: usize, v: V) -> Option<(V, i64)> {
        let V::Inst(i) = v else { return None };
        let Op::Cast(Cast::Bitcast, V::Inst(i)) = self.insts[i as usize].op else { return None };
        match &self.insts[i as usize].op {
            Op::Call(f, args) if *f == read && args.len() == 3 && self.blocks[b].body.contains(&i) => Some((args[1], self.int_value(args[2])?)),
            _ => None,
        }
    }

    /// The float integer `x` is the bits of.
    fn as_float(&self, x: V) -> Option<V> {
        let V::Inst(i) = x else { return None };
        let Op::Cast(Cast::Bitcast, V::Inst(of)) = self.insts[i as usize].op else { return None };
        (self.types[self.insts[of as usize].ty.0 as usize] == TypeDef::Float).then_some(V::Inst(of))
    }

    /// Takes out the reads nothing reads any more, and their casts.
    fn drop_unread(&mut self, read: u32) {
        let mut reads = vec![0u32; self.insts.len()];
        let mut count = |v: V| {
            if let V::Inst(j) = v {
                reads[j as usize] += 1;
            }
        };
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, &mut count);
            }
        }
        let insts = &self.insts;
        let of_read = |i: u32| matches!(&insts[i as usize].op, Op::Call(f, _) if *f == read);
        // Backwards: a cast goes before the read it is of is looked at.
        for blk in &mut self.blocks {
            let mut kept = Vec::with_capacity(blk.body.len());
            for &i in blk.body.iter().rev() {
                let cast = match insts[i as usize].op {
                    Op::Cast(Cast::Bitcast, V::Inst(j)) if of_read(j) => Some(j),
                    _ => None,
                };
                if reads[i as usize] == 0 && (cast.is_some() || of_read(i)) {
                    if let Some(j) = cast {
                        reads[j as usize] -= 1;
                    }
                } else {
                    kept.push(i);
                }
            }
            kept.reverse();
            blk.body = kept;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Term;
    use super::*;

    /// How a program takes its slopes.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Written {
        /// Across and down, as the title does.
        Plain,
        /// The top left lane less another.
        Turned,
        /// Down the diagonal.
        Diagonal,
        /// Between two values.
        TwoValues,
        /// The reads before a branch, the difference behind it.
        Apart,
        /// The top left lane's value is read, too.
        Read,
    }

    /// A program of one number: its slopes, stored. The value and what is stored.
    fn program(how: Written) -> (Module, V, Vec<V>) {
        let mut m = Module::default();
        let (i32t, f32t, void) = (m.int(32), m.float(), m.void());
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let input = m.func_ty(f32t, vec![i32t]);
        m.ptr(input);
        let input = m.function("dx.op.input.f32", input, Some(Attr::ReadNone), false);
        let sink = m.func_ty(void, vec![f32t]);
        m.ptr(sink);
        let sink = m.function("dx.op.sink", sink, None, false);
        let read = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(read);
        let read = m.function("dx.op.quadReadLaneAt.i32", read, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let zero = m.i32(0);
        let x = m.call(b, input, vec![zero]);
        let bits = m.cast(b, Cast::Bitcast, x, i32t);
        let other = m.call(b, input, vec![zero]);
        let other = m.cast(b, Cast::Bitcast, other, i32t);
        let op = m.i32(122);
        let [q0, q1, q2, q3] = [0, 1, 2, 3].map(|n| m.i32(n));
        let lane = |m: &mut Module, of, n| m.call(b, read, vec![op, of, n]);
        let pairs = match how {
            Written::Turned => vec![(q0, q1), (q0, q2)],
            Written::Diagonal => vec![(q3, q0), (q2, q1)],
            _ => vec![(q1, q0), (q2, q0)],
        };
        let reads: Vec<_> = pairs
            .into_iter()
            .map(|(there, here)| {
                let here = lane(&mut m, if how == Written::TwoValues { other } else { bits }, here);
                (lane(&mut m, bits, there), here)
            })
            .collect();
        let end = if how == Written::Apart {
            let next = m.new_block();
            m.terminate(b, Term::Br(next));
            next
        } else {
            b
        };
        let mut stored = Vec::new();
        for (there, here) in reads {
            let [there, here] = [there, here].map(|v| m.cast(end, Cast::Bitcast, v, f32t));
            stored.push(m.bin(end, Bin::Sub, there, here));
            if how == Written::Read {
                stored.push(here);
            }
        }
        for &r in &stored {
            m.call(end, sink, vec![r]);
        }
        m.terminate(end, Term::Ret);
        (m, x, stored)
    }

    /// `v` in lane `lane`, where `x` has these values in the quad.
    fn value(m: &Module, v: V, x: (V, [f32; 4]), lane: usize) -> u32 {
        if v == x.0 {
            return x.1[lane].to_bits();
        }
        let V::Inst(i) = v else { panic!("{v:?}") };
        let slope = |v, to: usize| (f32::from_bits(value(m, v, x, to)) - f32::from_bits(value(m, v, x, 0))).to_bits();
        match &m.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, of) => value(m, *of, x, lane),
            Op::Bin(Bin::Sub, a, b) => (f32::from_bits(value(m, *a, x, lane)) - f32::from_bits(value(m, *b, x, lane))).to_bits(),
            Op::Call(_, args) => match m.int_value(args[0]).unwrap() as u32 {
                122 => value(m, args[1], x, m.int_value(args[2]).unwrap() as usize),
                DDX_COARSE => slope(args[1], 1),
                DDY_COARSE => slope(args[1], 2),
                op => panic!("{op}"),
            },
            op => panic!("{op:?}"),
        }
    }

    fn reads_left(m: &Module) -> usize {
        let read = m.func_ids["dx.op.quadReadLaneAt.i32"];
        m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if *f == read)).count()
    }

    /// The same numbers in every lane, no read left that nothing reads, and
    /// the instructions in an order that holds.
    #[test]
    fn differences_across_and_down_are_derivatives() {
        for (how, reads) in [(Written::Plain, 0), (Written::Read, 2)] {
            let (old, x, stored) = program(how);
            let mut new = old.clone();
            assert_eq!((reads_left(&old), new.quad_slopes()), (4, 2), "{how:?}");
            assert_eq!(reads_left(&new), reads, "{how:?}");
            let mut seen = Vec::new();
            for &i in &new.blocks[0].body {
                for_each_operand(&new.insts[i as usize].op, |v| assert!(!matches!(v, V::Inst(j) if !seen.contains(&j)), "{how:?}"));
                seen.push(i);
            }
            for quad in [[1.0f32, 3.5, -2.0, 100.0], [0.25, 0.25, f32::MAX, 0.0], [-0.0, 0.0, 1e-30, 7.0]] {
                for lane in 0..4 {
                    for &v in &stored {
                        assert_eq!(value(&old, v, (x, quad), lane), value(&new, v, (x, quad), lane), "{how:?} {quad:?} {lane}");
                    }
                }
            }
            // Once is enough.
            assert_eq!(new.quad_slopes(), 0);
        }
    }

    #[test]
    fn any_other_difference_stays() {
        for how in [Written::Turned, Written::Diagonal, Written::TwoValues, Written::Apart] {
            let mut m = program(how).0;
            assert_eq!((m.quad_slopes(), reads_left(&m)), (0, 4), "{how:?}");
        }
    }

    #[test]
    fn the_listed_programs_take_them() {
        assert!(PROGRAMS.iter().all(|h| h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && takes_quad_slopes(h)));
        assert!(!takes_quad_slopes("43e24028d4a1faee") && !takes_quad_slopes(""));
    }
}
