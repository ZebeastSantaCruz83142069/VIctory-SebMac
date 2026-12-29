//! The least number a 32-bit value can never be above, from what it is made
//! of: for [`super::lds_bounds`] (a check of group memory's bounds that always
//! holds) and [`super::typed_fuse`] (a read of the table of views that stays
//! inside it wherever it is made).
//!
//! Mac: from Florida (codeberg.org/RobinWithoutBatman/florida-driving-sim,
//! v0.9.1, GPL-3.0-or-later), `emit/bitcode.rs`, `u32_bounds_with_threads`.
//! Changed: a lane's index within its wave is below 128, DXIL's largest wave,
//! whatever size the program asks for; a value that is not 32 bits wide has no
//! bound of its own; a value asked for again is not worked out again.

use std::collections::HashMap;

use super::super::{Bin, Cast, Module, Op, TypeDef, V, pred};

/// Of every value the instruction can have: none is above `most`, the bits of
/// `zeros` are 0 in each, those of `ones` 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bounds {
    pub most: u32,
    pub zeros: u32,
    pub ones: u32,
}

/// Anything.
const ANY: Bounds = Bounds { most: u32::MAX, zeros: 0, ones: 0 };

/// Values followed from one to the next, at most.
const DEEP: u32 = 16;

impl Bounds {
    /// (A number with the bits `zeros` clear is not above `!zeros`.)
    fn new(most: u32, zeros: u32, ones: u32) -> Self {
        debug_assert_eq!(zeros & ones, 0);
        Bounds { most: most.min(!zeros), zeros, ones }
    }

    /// Up to `most`, and nothing else known.
    fn up_to(most: u32) -> Self {
        Bounds::new(most, if most == 0 { u32::MAX } else { !(u32::MAX >> most.leading_zeros()) }, 0)
    }

    /// The one value it can be.
    fn known(self) -> Option<u32> {
        (self.zeros | self.ones == u32::MAX).then_some(self.ones)
    }
}

/// The bounds of a module's values, for one thread group size (`None`: not
/// known, or not a compute program).
pub(super) struct Asked<'m> {
    m: &'m Module,
    threads: Option<[u32; 3]>,
    /// The values on the way to the one being asked for: a loop's register
    /// comes back to itself.
    on_the_way: Vec<u32>,
    /// What was found with every value below looked at to its end.
    found: HashMap<u32, Bounds>,
    /// Whether the walk was cut short (its answer holds, but may be better
    /// from elsewhere: not kept).
    cut: bool,
}

impl<'m> Asked<'m> {
    pub(super) fn new(m: &'m Module, threads: Option<[u32; 3]>) -> Self {
        Asked { m, threads, on_the_way: Vec::new(), found: HashMap::new(), cut: false }
    }

    /// The bounds of the 32-bit value `v` ([`ANY`] for one of another type).
    pub(super) fn of(&mut self, v: V) -> Bounds {
        self.on_the_way.clear();
        self.walk(v, DEEP)
    }

    fn walk(&mut self, v: V, deep: u32) -> Bounds {
        if self.m.types[self.m.type_of(v).0 as usize] != TypeDef::Int(32) {
            return ANY;
        }
        if let Some(k) = self.m.int_value(v) {
            let k = k as u32;
            return Bounds { most: k, zeros: !k, ones: k };
        }
        let V::Inst(i) = v else { return ANY };
        if let Some(&b) = self.found.get(&i) {
            return b;
        }
        if deep == 0 || self.on_the_way.contains(&i) {
            self.cut = true;
            return ANY;
        }
        let cut = std::mem::replace(&mut self.cut, false);
        self.on_the_way.push(i);
        let b = self.made_of(i, deep - 1);
        self.on_the_way.pop();
        if !self.cut {
            self.found.insert(i, b);
        }
        self.cut |= cut;
        b
    }

    fn made_of(&mut self, i: u32, deep: u32) -> Bounds {
        let m = self.m;
        match &m.insts[i as usize].op {
            &Op::Bin(op, a, b) => self.arithmetic(op, a, b, deep),
            &Op::Cast(Cast::ZExt, x) => match m.types[m.type_of(x).0 as usize] {
                TypeDef::Int(bits) if bits < 32 => Bounds::up_to((1 << bits) - 1),
                _ => ANY,
            },
            &Op::Select(c, t, f) => {
                let (x, y) = (self.walk(t, deep), self.walk(f, deep));
                let mut most = x.most.max(y.most);
                if let V::Inst(c) = c
                    && let Op::Cmp(p, a, b) = m.insts[c as usize].op
                    && let Some(k) = m.int_value(b)
                {
                    let k = k as u32;
                    match p {
                        // The lesser of the two.
                        pred::IUGT | pred::IUGE if t == b && f == a => most = most.min(k),
                        pred::IULT | pred::IULE if t == a && f == b => most = most.min(k),
                        // The number where it is below `k`, else the other.
                        pred::IULT if t == a && k > 0 => most = most.min((k - 1).max(y.most)),
                        pred::IULE if t == a => most = most.min(k.max(y.most)),
                        _ => {}
                    }
                }
                Bounds::new(most, x.zeros & y.zeros, x.ones & y.ones)
            }
            Op::Call(f, args) => {
                let name = m.funcs[*f as usize].name.as_str();
                let int = |k: usize| args.get(k).and_then(|&v| m.int_value(v));
                match (name, int(0), args.len()) {
                    // UMin.
                    ("dx.op.binary.i32", Some(40), 3) => {
                        let (x, y) = (self.walk(args[1], deep), self.walk(args[2], deep));
                        Bounds::new(x.most.min(y.most), x.zeros & y.zeros, x.ones & y.ones)
                    }
                    // Ubfe: so many bits of a number.
                    ("dx.op.tertiary.i32", Some(52), 4) => match int(1) {
                        Some(w) => Bounds::up_to((1 << (w as u32 & 31)) - 1),
                        None => ANY,
                    },
                    // Countbits.
                    ("dx.op.unaryBits.i32", Some(31), _) => Bounds::up_to(32),
                    // Another lane's value of the same instruction.
                    ("dx.op.waveReadLaneAt.i32", Some(117), 3) | ("dx.op.waveReadLaneFirst.i32", Some(118), 2) => self.walk(args[1], deep),
                    ("dx.op.waveGetLaneIndex", Some(111), _) => Bounds::up_to(127),
                    ("dx.op.threadIdInGroup.i32", Some(95), 2) => match (self.threads, int(1)) {
                        (Some(t), Some(d @ 0..=2)) if t[d as usize] > 0 => Bounds::up_to(t[d as usize] - 1),
                        _ => ANY,
                    },
                    ("dx.op.flattenedThreadIdInGroup.i32", Some(96), _) => match self.threads.and_then(|t| t[0].checked_mul(t[1])?.checked_mul(t[2])) {
                        Some(n) if n > 0 => Bounds::up_to(n - 1),
                        _ => ANY,
                    },
                    _ => ANY,
                }
            }
            Op::Phi(from) if !from.is_empty() => {
                let mut all = Bounds { most: 0, zeros: u32::MAX, ones: u32::MAX };
                for &(v, _) in from {
                    let b = self.walk(v, deep);
                    all = Bounds { most: all.most.max(b.most), zeros: all.zeros & b.zeros, ones: all.ones & b.ones };
                }
                Bounds::new(all.most, all.zeros, all.ones)
            }
            _ => ANY,
        }
    }

    fn arithmetic(&mut self, op: Bin, a: V, b: V, deep: u32) -> Bounds {
        let low = |n: u32| if n >= 32 { u32::MAX } else { (1 << n) - 1 };
        match op {
            Bin::And | Bin::Or | Bin::Add | Bin::Mul => {}
            // (A shift by a number that is not known, or is too large, gives anything.)
            Bin::LShr | Bin::Shl => {
                let Some(k) = self.walk(b, deep).known().filter(|&k| k < 32) else { return ANY };
                let x = self.walk(a, deep);
                return if op == Bin::LShr {
                    Bounds::new(x.most >> k, x.zeros >> k | !(u32::MAX >> k), x.ones >> k)
                } else {
                    Bounds::new(u32::try_from(u64::from(x.most) << k).unwrap_or(u32::MAX), x.zeros << k | low(k), x.ones << k)
                };
            }
            Bin::UDiv | Bin::URem => {
                let Some(k) = self.m.int_value(b).map(|k| k as u32).filter(|&k| k > 0) else { return ANY };
                let x = self.walk(a, deep);
                return Bounds::up_to(if op == Bin::UDiv { x.most / k } else { x.most.min(k - 1) });
            }
            _ => return ANY,
        }
        let (x, y) = (self.walk(a, deep), self.walk(b, deep));
        match op {
            Bin::And => Bounds::new(x.most.min(y.most), x.zeros | y.zeros, x.ones & y.ones),
            // (Not above the sum: a bit of both counts once.)
            Bin::Or => Bounds::new(x.most.saturating_add(y.most), x.zeros & y.zeros, x.ones | y.ones),
            Bin::Mul => {
                let zeros = (!x.zeros).trailing_zeros() + (!y.zeros).trailing_zeros();
                Bounds::new(x.most.saturating_mul(y.most), low(zeros), 0)
            }
            // The low bits known of both are known of the sum.
            _ => {
                let both = low((!((x.zeros | x.ones) & (y.zeros | y.ones))).trailing_zeros());
                let sum = (x.ones & both).wrapping_add(y.ones & both) & both;
                Bounds::new(x.most.saturating_add(y.most), both & !sum, sum)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Attr;
    use super::*;

    /// A module of one block with a thread's number in a group of 64, whose
    /// other values are unknown reads.
    fn module() -> (Module, usize, V, V) {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let main = m.func_ty(void, vec![]);
        m.function("main", main, None, true);
        let b = m.new_block();
        let ty = m.func_ty(i32t, vec![i32t]);
        let id = m.function("dx.op.flattenedThreadIdInGroup.i32", ty, Some(Attr::ReadNone), false);
        let read = m.function("dx.op.unknown.i32", ty, Some(Attr::ReadNone), false);
        let (c96, c1) = (m.i32(96), m.i32(1));
        let (id, any) = (m.call(b, id, vec![c96]), m.call(b, read, vec![c1]));
        (m, b, id, any)
    }

    fn most(m: &Module, v: V) -> u32 {
        Asked::new(m, Some([8, 8, 1])).of(v).most
    }

    /// Never too low, at both ends of what the values can be.
    #[test]
    fn bounds_hold_for_every_value() {
        let (mut m, b, id, any) = module();
        let k = |m: &mut Module, k: u32| m.i32(k);
        assert_eq!((most(&m, id), most(&m, any)), (63, u32::MAX));
        let c = [0, 1, 2, 4, 8, 63, 256].map(|x| k(&mut m, x));
        let times8 = m.bin(b, Bin::Mul, id, c[4]);
        let plus4 = m.bin(b, Bin::Add, times8, c[3]);
        let index = m.bin(b, Bin::LShr, plus4, c[2]);
        assert_eq!((most(&m, times8), most(&m, plus4), most(&m, index)), (504, 508, 127));
        // A sum that may go round, a difference: anything.
        let round = m.bin(b, Bin::Add, any, c[1]);
        let below = m.bin(b, Bin::Sub, id, c[1]);
        let shifted = m.bin(b, Bin::Shl, any, c[2]);
        assert_eq!((most(&m, round), most(&m, below), most(&m, shifted)), (u32::MAX, u32::MAX, u32::MAX - 3));
        // Bits of both.
        let or = m.bin(b, Bin::Or, id, c[6]);
        let and = m.bin(b, Bin::And, any, c[5]);
        assert_eq!((most(&m, or), most(&m, and)), (319, 63));
        // The lesser of a number and a constant, and the wrong way about.
        let over = m.cmp(b, pred::IUGT, any, c[5]);
        let (held, loose) = (m.select(b, over, c[5], any), m.select(b, over, any, c[5]));
        assert_eq!((most(&m, held), most(&m, loose)), (63, u32::MAX));
    }

    /// Sums and products of every pair of small numbers stay within the bounds
    /// of numbers known by their most alone, or by their low bits.
    #[test]
    fn known_bits_are_those_of_every_sum_and_product() {
        for (sa, sb) in [(0, 0), (1, 2), (3, 1), (2, 2)] {
            let (mut m, b, id, _) = module();
            let (ka, kb, five) = (m.i32(sa), m.i32(sb), m.i32(5));
            let (x, y) = (m.bin(b, Bin::Shl, id, ka), m.bin(b, Bin::Shl, id, kb));
            let y5 = m.bin(b, Bin::Add, y, five);
            for op in [Bin::Add, Bin::Mul, Bin::Or, Bin::And] {
                let v = m.bin(b, op, x, y5);
                let got = Asked::new(&m, Some([8, 8, 1])).of(v);
                for p in 0..64u32 {
                    for q in 0..64u32 {
                        let (x, y) = (p << sa, (q << sb) + 5);
                        let r = match op {
                            Bin::Add => x + y,
                            Bin::Mul => x * y,
                            Bin::Or => x | y,
                            _ => x & y,
                        };
                        assert!(r <= got.most && r & got.zeros == 0 && r & got.ones == got.ones, "{x} {y} {r}: {got:?}");
                    }
                }
            }
        }
    }
}
