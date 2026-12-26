//! `Options::rect_vertices` (mac, `VICTORY_METAL_RECT_VERTEX=1`): a vertex
//! program that draws the console's rectangle lists by itself.
//!
//! The host has no rectangle lists: a geometry program adds each rectangle's
//! fourth corner (`emit::rect::rectangle_gs`), and Metal has no geometry
//! programs either, so that one runs as a mesh program behind the vertex
//! program as an object program. An indirect mesh draw costs Apple's GPU a
//! pass of its own before the render pass, drawn or empty.
//!
//! Here the vertex program makes the six vertices of a rectangle's two
//! triangles itself, drawn as a plain triangle list of six for every three of
//! the title's: it runs the title's program for all three corners, `3 r`,
//! `3 r + 1` and `3 r + 2` for vertex `n` of rectangle `r = n / 6`, completes
//! them as the geometry program does, to the same bits, and gives the one
//! corner `n % 6` asks for, in the geometry program's order.
//!
//! Not for every program: one with effects other than its outputs, with
//! outputs a path may pass by or make twice, with wave operations other than
//! a read of the first lane, with such a read of what is made of the vertex
//! or the instance (the lanes beside a vertex are others here), or that never
//! asks for its vertex, stays as it is (and the caller with it).

use super::opt::{Effect, effect, map_operands};
use super::{Bin, Module, Op, Term, V, for_each_operand, pred, successors};

/// An output element: its number in the signature, its columns, whether they
/// are floats.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Output {
    pub id: u32,
    pub cols: u8,
    pub float: bool,
}

impl Module {
    /// The change of the module notes; `vertex` is the signature's number of
    /// `SV_VertexID`, `position` the place in `outputs` of the position. Why
    /// not, and the module as it was, where it cannot be made.
    pub(crate) fn complete_rectangles(&mut self, vertex: u32, outputs: &[Output], position: usize) -> Result<(), &'static str> {
        if self.blocks.is_empty() {
            return Err("it is empty");
        }
        let forward = self.forward();
        let inside = self.in_loops(&forward);
        let live = self.live();
        let terms: Vec<Option<Term>> = (0..self.blocks.len()).map(|b| self.term(b)).collect();
        if forward.iter().filter(|&&b| matches!(terms[b], Some(Term::Ret) | None)).count() != 1 {
            return Err("it ends in more than one place");
        }
        // What it stores, by element and column; and whether that is all it does.
        let mut stored: std::collections::HashMap<(u32, u32), ()> = std::collections::HashMap::new();
        let mut asks = false;
        for &b in &forward {
            for &i in self.blocks[b].body.iter().filter(|&&i| live[i as usize]) {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    if matches!(self.insts[i as usize].op, Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..)) {
                        return Err("it writes memory");
                    }
                    continue;
                };
                let name = self.funcs[*f as usize].name.as_str();
                if name.starts_with("dx.op.storeOutput.") {
                    let at = self.output_of(args).ok_or("an output at no fixed place")?;
                    if inside[b] || !self.always_runs(b) || stored.insert(at, ()).is_some() {
                        return Err("an output not made once in every run");
                    }
                    continue;
                }
                match effect(&self.funcs[*f as usize]) {
                    Effect::Writes => return Err("it has other effects"),
                    Effect::Lanes if !name.starts_with("dx.op.waveReadLaneFirst.") => return Err("it asks other lanes"),
                    Effect::Lanes if self.made_of_inputs(i) => return Err("it takes the first lane's of a vertex's own value"),
                    _ => {}
                }
                asks |= self.reads_input(i, vertex);
            }
        }
        if !asks {
            return Err("it never asks for its vertex");
        }

        let old = std::mem::take(&mut self.blocks);
        let i32t = self.int(32);
        let entry = self.new_block();
        // The host's vertex: the title's program's own question, asked once.
        let question = forward.iter().flat_map(|&b| &old[b].body).copied().find(|&i| live[i as usize] && self.reads_input(i, vertex)).expect("asked");
        let (ty, op) = (self.insts[question as usize].ty, self.insts[question as usize].op.clone());
        let n = self.push(entry, ty, op);
        let (three, six) = (self.i32(3), self.i32(6));
        let rect = self.bin(entry, Bin::UDiv, n, six);
        let start = self.bin(entry, Bin::Mul, rect, six);
        let corner = self.bin(entry, Bin::Sub, n, start);
        let first = self.bin(entry, Bin::Mul, rect, three);

        // The program for each of the three, one after the other.
        let mut made: [std::collections::HashMap<(u32, u32), V>; 3] = Default::default();
        let mut from = entry;
        for (k, made) in made.iter_mut().enumerate() {
            let number = match k {
                0 => first,
                k => {
                    let k = self.i32(k as u32);
                    self.bin(entry, Bin::Add, first, k)
                }
            };
            let mut block_of = vec![usize::MAX; old.len()];
            for &b in &forward {
                block_of[b] = self.new_block();
            }
            let next = self.new_block();
            self.terminate(from, Term::Br(block_of[0]));
            let mut value: Vec<Option<V>> = vec![None; live.len()];
            let of = |value: &[Option<V>], v: V| match v {
                V::Inst(i) => value[i as usize].expect("made before what reads it"),
                v => v,
            };
            for &b in &forward {
                for &i in old[b].phis.iter().filter(|&&i| live[i as usize]) {
                    let ty = self.insts[i as usize].ty;
                    value[i as usize] = Some(self.phi(block_of[b], ty));
                }
                for &i in old[b].body.iter().filter(|&&i| live[i as usize]) {
                    if self.reads_input(i, vertex) {
                        value[i as usize] = Some(number);
                        continue;
                    }
                    let mut inst = self.insts[i as usize].clone();
                    map_operands(&mut inst.op, |v| of(&value, v));
                    if let Op::Call(f, args) = &inst.op
                        && self.funcs[*f as usize].name.starts_with("dx.op.storeOutput.")
                    {
                        made.insert(self.output_of(args).expect("looked at"), args[4]);
                        continue;
                    }
                    value[i as usize] = Some(self.push(block_of[b], inst.ty, inst.op));
                }
            }
            for &b in &forward {
                for &i in old[b].phis.iter().filter(|&&i| live[i as usize]) {
                    let Op::Phi(incoming) = &self.insts[i as usize].op else { continue };
                    let incoming: Vec<(V, usize)> = incoming
                        .iter()
                        .filter(|(_, p)| block_of[*p] != usize::MAX && successors(terms[*p]).contains(&b))
                        .map(|&(v, p)| (of(&value, v), block_of[p]))
                        .collect();
                    self.set_phi(value[i as usize].expect("made"), incoming);
                }
                let term = match terms[b] {
                    Some(Term::Br(t)) => Term::Br(block_of[t]),
                    Some(Term::CondBr(c, t, f)) => Term::CondBr(of(&value, c), block_of[t], block_of[f]),
                    Some(Term::Ret) | None => Term::Br(next),
                };
                self.terminate(block_of[b], term);
            }
            from = next;
        }

        // The fourth corner, as `emit::rect::rectangle_gs` has it.
        let b = from;
        let f32t = self.float();
        let at = |m: &mut Module, k: usize, o: &Output, col: u8| match made[k].get(&(o.id, u32::from(col))) {
            Some(&v) => v,
            None => m.undef(if o.float { f32t } else { i32t }),
        };
        let side = |m: &mut Module, i: usize, j: usize| {
            let [x, y] = [0, 1].map(|col| {
                let (p, q) = (at(m, i, &outputs[position], col), at(m, j, &outputs[position], col));
                let d = m.bin(b, Bin::Sub, p, q);
                m.bin(b, Bin::Mul, d, d)
            });
            m.bin(b, Bin::Add, x, y)
        };
        let (d12, d20, d01) = (side(self, 1, 2), side(self, 2, 0), side(self, 0, 1));
        let longest = |m: &mut Module, d: V, others: [V; 2]| {
            let [x, y] = others.map(|o| m.cmp(b, pred::OGT, d, o));
            m.bin(b, Bin::And, x, y)
        };
        let (at0, at2) = (longest(self, d12, [d20, d01]), longest(self, d01, [d12, d20]));
        // `x0` if the right angle is at corner 0, `x2` if at 2, else `x1`.
        let pick = |m: &mut Module, [x0, x1, x2]: [V; 3]| {
            let x = m.select(b, at2, x2, x1);
            m.select(b, at0, x0, x)
        };
        let is: Vec<V> = (0..5u32)
            .map(|k| {
                let k = self.i32(k);
                self.cmp(b, pred::EQ, corner, k)
            })
            .collect();
        let void = self.void();
        let i8t = self.int(8);
        for o in outputs {
            let ty = if o.float { f32t } else { i32t };
            let store = self.func_ty(void, vec![i32t, i32t, i32t, i8t, ty]);
            let store = self.function(if o.float { "dx.op.storeOutput.f32" } else { "dx.op.storeOutput.i32" }, store, Some(super::Attr::NoUnwind), false);
            for col in 0..o.cols {
                let [v0, v1, v2] = [0, 1, 2].map(|k| at(self, k, o, col));
                let va = pick(self, [v2, v0, v1]);
                let vb = pick(self, [v1, v2, v0]);
                let v3 = if o.float {
                    let vc = pick(self, [v0, v1, v2]);
                    let sum = self.bin(b, Bin::Add, va, vb);
                    self.bin(b, Bin::Sub, sum, vc)
                } else {
                    va
                };
                let mut v = v3;
                for (is, of) in is.iter().zip([v0, v1, v2, va, vb]) {
                    v = self.select(b, *is, of, v);
                }
                let (code, id, row, col) = (self.i32(5), self.i32(o.id), self.i32(0), self.i8(col));
                self.call(b, store, vec![code, id, row, col, v]);
            }
        }
        self.terminate(b, Term::Ret);
        Ok(())
    }

    /// Whether an input of the signature (a vertex program of rectangle lists
    /// has its vertex and its instance alone) is among what `i` is made of.
    fn made_of_inputs(&self, i: u32) -> bool {
        let mut seen = std::collections::HashSet::from([i]);
        let mut work = vec![i];
        while let Some(i) = work.pop() {
            if self.op_name(i).is_some_and(|n| n.starts_with("loadInput.")) {
                return true;
            }
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(of) = v
                    && seen.insert(of)
                {
                    work.push(of);
                }
            });
        }
        false
    }

    /// Whether `i` reads input `id` of the signature.
    fn reads_input(&self, i: u32, id: u32) -> bool {
        self.op_name(i).is_some_and(|n| n.starts_with("loadInput."))
            && matches!(&self.insts[i as usize].op, Op::Call(_, args) if args.get(1).and_then(|&a| self.int_value(a)) == Some(i64::from(id)))
    }

    /// The element and column an output's store names (row 0 of it).
    fn output_of(&self, args: &[V]) -> Option<(u32, u32)> {
        let n = |k: usize| args.get(k).and_then(|&a| self.int_value(a)).and_then(|x| u32::try_from(x).ok());
        (n(2)? == 0).then_some(())?;
        Some((n(1)?, n(3)?))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Cast};
    use super::*;

    const VERTEX: u32 = 1;
    const OUTPUTS: [Output; 2] = [Output { id: 0, cols: 4, float: true }, Output { id: 1, cols: 1, float: false }];

    /// A vertex program whose position is made of its vertex in a loop of one
    /// block (as the lighting's walks), with a whole number beside it.
    /// `how`: what else it does.
    fn program(how: &str) -> Module {
        let mut m = Module::default();
        let (i32t, f32t, i8t, void, i1) = (m.int(32), m.float(), m.int(8), m.void(), m.int(1));
        let load = m.func_ty(i32t, vec![i32t, i32t, i32t, i8t, i32t]);
        let load = m.function("dx.op.loadInput.i32", load, Some(Attr::ReadNone), false);
        let storef = m.func_ty(void, vec![i32t, i32t, i32t, i8t, f32t]);
        let storef = m.function("dx.op.storeOutput.f32", storef, Some(Attr::NoUnwind), false);
        let storei = m.func_ty(void, vec![i32t, i32t, i32t, i8t, i32t]);
        let storei = m.function("dx.op.storeOutput.i32", storei, Some(Attr::NoUnwind), false);
        let [entry, body, end] = [0; 3].map(|_| m.new_block());
        let (four, zero, none) = (m.i32(4), m.i32(0), m.undef(i32t));
        let (id, col) = (m.i32(if how == "asks another input" { 0 } else { VERTEX }), m.i8(0));
        let n = m.call(entry, load, vec![four, id, zero, col, none]);
        m.terminate(entry, Term::Br(body));
        let (at, sum) = (m.phi(body, i32t), m.phi(body, i32t));
        let one = m.i32(1);
        let (at1, sum1) = (m.bin(body, Bin::Add, at, one), m.bin(body, Bin::Add, sum, n));
        m.set_phi(at, vec![(zero, entry), (at1, body)]);
        m.set_phi(sum, vec![(zero, entry), (sum1, body)]);
        let three = m.i32(3);
        let more = m.cmp(body, pred::IULT, at1, three);
        m.terminate(body, Term::CondBr(more, body, end));
        if how == "writes" {
            let g = m.global("g", i32t, 3);
            m.store(end, g, n);
        }
        if how == "asks other lanes" {
            let ty = m.func_ty(i1, vec![i32t]);
            let f = m.function("dx.op.waveIsFirstLane", ty, None, false);
            let code = m.i32(110);
            m.call(end, f, vec![code]);
        }
        if let Some(of) = match how {
            "takes the first lane's of a constant" => Some(three),
            "takes the first lane's of its sum" => Some(sum1),
            _ => None,
        } {
            let ty = m.func_ty(i32t, vec![i32t, i32t]);
            let f = m.function("dx.op.waveReadLaneFirst.i32", ty, None, false);
            let code = m.i32(118);
            m.call(end, f, vec![code, of]);
        }
        let five = m.i32(5);
        let x = m.cast(end, Cast::UiToFp, sum1, f32t);
        for col in 0..4u8 {
            let (id, c) = (m.i32(0), m.i8(col));
            let place = if how == "stores in the loop" && col == 3 { body } else { end };
            let x = if place == body { m.f32(0) } else { x };
            m.call(place, storef, vec![five, id, zero, c, x]);
        }
        let (id, c) = (m.i32(1), m.i8(0));
        m.call(end, storei, vec![five, id, zero, c, n]);
        m.terminate(end, Term::Ret);
        m
    }

    #[test]
    fn a_program_runs_for_each_corner_and_stores_one() {
        let mut m = program("");
        assert_eq!(m.complete_rectangles(VERTEX, &OUTPUTS, 0), Ok(()));
        assert_eq!((m.written_calls("dx.op.loadInput.i32"), m.written_calls("dx.op.storeOutput.f32"), m.written_calls("dx.op.storeOutput.i32")), (1, 4, 1));
        // The entry, three times the program and the block behind it.
        assert_eq!(m.blocks.len(), 1 + 3 * (3 + 1));
        assert_eq!(m.written_bins(Bin::UDiv), 1);
        m.write();
    }

    #[test]
    fn the_first_lanes_of_a_constant_is_every_lanes() {
        let mut m = program("takes the first lane's of a constant");
        assert_eq!(m.complete_rectangles(VERTEX, &OUTPUTS, 0), Ok(()));
        assert_eq!(m.written_calls("dx.op.waveReadLaneFirst.i32"), 3);
    }

    #[test]
    fn programs_that_do_more_stay_as_they_are() {
        for (how, why) in [
            ("asks another input", "it never asks for its vertex"),
            ("writes", "it writes memory"),
            ("asks other lanes", "it asks other lanes"),
            ("takes the first lane's of its sum", "it takes the first lane's of a vertex's own value"),
            ("stores in the loop", "an output not made once in every run"),
        ] {
            let mut m = program(how);
            let was = m.write();
            assert_eq!(m.complete_rectangles(VERTEX, &OUTPUTS, 0), Err(why));
            assert_eq!(m.write(), was, "{how}");
        }
    }
}
