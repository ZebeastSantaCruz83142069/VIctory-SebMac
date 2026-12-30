//! mac: from HybridMac (https://github.com/TheHandsomeShr3k/HybridMac, a fork of WinMac v0.1.1; its commit 9921af4
//! of 26 December 2026, file crates/winmac-formats/src/bcpack/blocks.rs; Copyright (C) 2026 WinMac contributors and
//! bobaknabe; GPL-3.0-or-later). Adapted from Animacustoms/ZverDVD v0.6.5
//! to use the existing decoder and locally supplied tables.
//!
//! mac: the BCPack block rebuild for every format but BC6H: the same sums of
//! residuals and referenced blocks, and the same bits packed, all the
//! elements of a block at once ([`super::simd`]). Runs behind the wide lanes
//! ([`super::wide`]).
//!
//! The history of 256 blocks is a ring that starts out holding the
//! dictionary where blocks -1 to -255 would be, so a reference is one index
//! into it, whichever it means. Endpoints and indices of a block are
//! referenced apart from each other and lie in rings of their own.
use super::simd::*;
use super::*;

/// A ring of the last [`HISTORY`] entries, and behind them the empty one
/// that reference 0 means.
#[derive(Clone)]
struct Ring<T>(Box<[T]>);

impl<T: Copy + Default> Ring<T> {
    /// `before(k)` is the dictionary's entry for block `-1 - k`.
    fn new(before: impl Fn(usize) -> T) -> Ring<T> {
        let mut entries = vec![T::default(); HISTORY + 1];
        for k in 0..DICTIONARY {
            entries[HISTORY - 1 - k] = before(k);
        }
        Ring(entries.into_boxed_slice())
    }

    /// What reference `r` of block `i` means.
    #[inline(always)]
    fn pick(&self, i: usize, r: usize) -> &T {
        let at = if r == 0 { HISTORY } else { i.wrapping_sub(r) % HISTORY };
        // SAFETY: `at` is at most `HISTORY`, and there is one entry more.
        unsafe { self.0.get_unchecked(at) }
    }

    #[inline(always)]
    fn put(&mut self, i: usize, v: T) {
        // SAFETY: as above.
        unsafe { *self.0.get_unchecked_mut(i % HISTORY) = v };
    }
}

/// [`super::references`] of a paired record, and of one that is not.
#[inline(always)]
fn paired(s: &[u8; 32]) -> (usize, usize) {
    // Four symbols of 4 bits, their bits spread to the even places.
    let mut v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]) & 0x0f0f_0f0f;
    v = (v | v << 2) & 0x3333_3333;
    v = (v | v << 1) & 0x5555_5555;
    v |= v >> 7;
    signed(v as u8, (v >> 16) as u8)
}

#[inline(always)]
fn signed(d: u8, ix: u8) -> (usize, usize) {
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

/// Endpoints and indices of the plain formats, as in [`Plain`].
#[derive(Clone, Copy, Default)]
#[repr(C, align(8))]
struct Ends([u8; 8]);
#[derive(Clone, Copy, Default)]
#[repr(C, align(32))]
struct Indices([u8; 32]);

pub(super) struct PlainRings {
    ends: Ring<Ends>,
    indices: Ring<Indices>,
    /// The four 2-bit residuals of each quad symbol, a byte each (BC1, BC3).
    quads: Box<[u32; 256]>,
}

/// One BC7 block's endpoints. Rows it does not have repeat the first: that is
/// what a block that has more of them builds on.
#[derive(Clone, Copy, Default)]
#[repr(C, align(16))]
struct Rows([[u16; 8]; 3]);
/// Both index sets, each value at the top of its byte.
#[derive(Clone, Copy, Default)]
#[repr(C, align(32))]
struct Sets([[u8; 16]; 2]);

/// What a BC7 control code says, worked out for all of them once.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Control {
    /// Per column: the residual's way to the top of 16 bits, the bits that
    /// count, and the way back down of the field that is stored
    /// ([`left16`], [`right16`]).
    up: [u16; 8],
    mask: [u16; 8],
    down: [u16; 8],
    /// Where in the record the residuals of rows 0 and 1, and of row 2, are.
    rows: [[u8; 16]; 2],
    /// Per channel: a subset's second field [`beside`] its first, the bits
    /// of both, and their place in the block.
    beside: [u32; 4],
    bits: [u8; 4],
    at: [u8; 4],
    /// The bits below each anchor's top bit in index set 0, the last anchor
    /// first, and that of set 1's only one.
    below: [u64; 3],
    below1: u64,
    head: u64,
    /// The index sets' widths and places.
    width: [u8; 2],
    index_at: [u8; 2],
    /// p-bits: their place, the shift to one in red, and whether a subset has
    /// one or two.
    p_at: u8,
    p_shift: u8,
    p_mask: u8,
    p_shared: bool,
    subsets: u8,
}

/// Immutable transforms of the BC7 tables. Each decoder still receives
/// private history rings. A table unsupported by the wide path must never
/// reach the index shifts in Bc7Start::new.
pub(super) struct Controls {
    codes: Option<Box<[Option<Control>]>>,
    initial: std::sync::OnceLock<Bc7Start>,
}

struct Bc7Start {
    rows: Ring<Rows>,
    sets: Ring<Sets>,
}

impl Controls {
    fn new(t: &Tables) -> Controls {
        // A control word of 0 is no block at all.
        let controls: Box<[Option<Control>]> =
            t.ctrl7.iter().map(|&c| if c == 0 { None } else { Control::new(c) }).collect();
        let fits = t.ctrl7.iter().zip(&controls).all(|(&c, made)| c == 0 || made.is_some())
            && t.bc7.iter().all(|(_, ix)| ix.bits.iter().all(|&b| b <= 8));
        Controls {
            codes: fits.then_some(controls),
            initial: std::sync::OnceLock::new(),
        }
    }
}

pub(super) struct Bc7Rings<'t> {
    rows: Ring<Rows>,
    sets: Ring<Sets>,
    controls: &'t [Option<Control>],
}

/// Index widths are 2 to 4 bits, or 0 for no index set.
const TOP: [Top; 5] = [Top::new(0), Top::new(1), Top::new(2), Top::new(3), Top::new(4)];
const PACKED: [Packed; 5] = [Packed::new(0), Packed::new(1), Packed::new(2), Packed::new(3), Packed::new(4)];

/// Rebuilds blocks from records of `16 per` bytes ([`super::wide::run`]).
pub(super) enum Blocks<'t> {
    Plain(u8, &'t Tables, PlainRings),
    Bc7(Bc7Rings<'t>),
    Bc6(&'t [(Bc6Ep, Bc6Ix)], Vec<(Bc6Ep, Bc6Ix)>),
}

impl<'t> Blocks<'t> {
    /// The models, controls and prepared history must belong to the
    /// exact tables being decoded. Never accept them independently.
    pub(super) fn new(bc: u8, t: &'t Tables) -> Option<(&'t super::wide::Models, Self)> {
        let (models, controls) = t.wide.get_or_init(|| (super::wide::Models::new(t), Controls::new(t)));
        let plain = |entries: &[Plain], rank: &[u8; 256]| PlainRings {
            ends: Ring::new(|k| Ends(entries[k].ep)),
            indices: Ring::new(|k| Indices(entries[k].ix)),
            quads: Box::new(rank.map(|r| u32::from_le_bytes([r & 3, r >> 2 & 3, r >> 4 & 3, r >> 6]))),
        };
        let blocks = match bc {
            1 => Blocks::Plain(1, t, plain(&t.bc1, &t.rank1)),
            3 => Blocks::Plain(3, t, plain(&t.bc3, &t.rank3c)),
            4 => Blocks::Plain(4, t, plain(&t.bc4, &[0; 256])),
            5 => Blocks::Plain(5, t, plain(&t.bc5, &[0; 256])),
            6 => Blocks::Bc6(&t.bc6, vec![Default::default(); HISTORY]),
            7 => Blocks::Bc7(Bc7Rings::new(t, controls)?),
            _ => return None,
        };
        Some((models, blocks))
    }

    /// Blocks `first..`, one per record, into `out`.
    ///
    /// # Safety
    /// The machine has what [`super::simd`] takes.
    #[cfg_attr(target_arch = "x86_64", target_feature(enable = "ssse3,sse4.1"))]
    pub(super) unsafe fn run(&mut self, first: usize, records: &[u8], out: &mut [u8]) -> Result<(), Error> {
        match self {
            // SAFETY: as above.
            Blocks::Plain(bc, t, rings) => unsafe {
                let (single, double) = (records.as_chunks::<16>().0, records.as_chunks::<32>().0);
                match bc {
                    1 => {
                        for (i, (s, block)) in (first..).zip(single.iter().zip(out.as_chunks_mut::<8>().0)) {
                            *block = rings.bc1(i, s).to_le_bytes();
                        }
                    }
                    4 => {
                        for (i, (s, block)) in (first..).zip(single.iter().zip(out.as_chunks_mut::<8>().0)) {
                            *block = rings.bc4(t, i, s).to_le_bytes();
                        }
                    }
                    3 => {
                        for (i, (s, block)) in (first..).zip(double.iter().zip(out.as_chunks_mut::<16>().0)) {
                            *block = rings.bc3(t, i, s).to_le_bytes();
                        }
                    }
                    _ => {
                        for (i, (s, block)) in (first..).zip(double.iter().zip(out.as_chunks_mut::<16>().0)) {
                            *block = rings.bc5(t, i, s).to_le_bytes();
                        }
                    }
                }
                Ok(())
            },
            Blocks::Bc7(rings) => {
                for (i, (s, block)) in (first..).zip(records.as_chunks::<32>().0.iter().zip(out.as_chunks_mut::<16>().0)) {
                    let code = usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31);
                    let Some(c) = &rings.controls[code & 511] else {
                        return Err(Error("unused BC7 control code"));
                    };
                    // SAFETY: as above.
                    *block = unsafe { block_of(&mut rings.rows, &mut rings.sets, c, i, s) }.to_le_bytes();
                }
                Ok(())
            }
            Blocks::Bc6(dictionary, history) => bc6_chunk(
                first, history, records.chunks_exact(32), out.chunks_exact_mut(16), dictionary,
            ),
        }
    }
}

/// Of a 4 x 4 block's pixels, the place of each among four 2 x 2 quads of
/// four.
const QUADS: [u8; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];
const CODE1: [u8; 16] = [0, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const CODE4: [u8; 16] = [0, 2, 3, 4, 5, 6, 7, 1, 0, 0, 0, 0, 0, 0, 0, 0];
const TWO_BITS: Packed = Packed::new(2);
const THREE_BITS: Packed = Packed::new(3);

/// `rank` of up to 16 6-bit symbols: two 3-bit residuals each, with other
/// bits above them.
#[inline(always)]
unsafe fn ranks(rank: &[u8; 64], symbols: V) -> (V, V) {
    // SAFETY: 64 bytes.
    unsafe { split4(look64(rank.as_ptr(), and(symbols, all8(63)))) }
}

/// 2-bit residuals of 16 pixels from the four quads' symbols.
#[inline(always)]
unsafe fn quads(of: &[u32; 256], s: [u8; 4]) -> V {
    let four = s.map(|v| of[usize::from(v)]);
    // SAFETY: 16 bytes each.
    unsafe { look(load32(four.as_ptr()), load(QUADS.as_ptr())) }
}

#[inline(always)]
unsafe fn add(a: V, b: V, mask: u8) -> V {
    // SAFETY: the callers' ([`super::simd`]).
    unsafe { and(add8(a, b), all8(mask)) }
}

/// Endpoint residuals (`s`, zigzag) on top of `of`, each modulo its width.
#[inline(always)]
unsafe fn ends(s: u64, of: &Ends, widths: [u8; 8]) -> u64 {
    // SAFETY: as above.
    unsafe {
        let sum = halves(add8(zigzag8(of64(s)), of64(u64::from_le_bytes(of.0)))).0;
        sum & u64::from_le_bytes(widths.map(|w| ((1u16 << w) - 1) as u8))
    }
}

/// Two 565 colours from their six channels.
#[inline(always)]
fn colours(e: u64) -> u64 {
    let e = e.to_le_bytes().map(u64::from);
    (e[0] << 11 | e[1] << 5 | e[2]) | (e[3] << 11 | e[4] << 5 | e[5]) << 16
}

/// A BC1 half from its endpoints and indices along the line.
#[inline(always)]
unsafe fn half1(e: u64, ix: V) -> u64 {
    // SAFETY: as above.
    unsafe { colours(e) | pack(look(load(CODE1.as_ptr()), ix), &TWO_BITS) << 32 }
}

/// A BC4 half; endpoints are kept 128 below their stored value.
#[inline(always)]
unsafe fn half4(e: u64, ix: V) -> u64 {
    // SAFETY: as above.
    unsafe { ((e & 0xffff) ^ 0x8080) | pack(look(load(CODE4.as_ptr()), ix), &THREE_BITS) << 16 }
}

// SAFETY (all of it): the loads and stores are of whole arrays.
impl PlainRings {
    #[inline(always)]
    unsafe fn bc1(&mut self, i: usize, s: &[u8; 16]) -> u64 {
        unsafe {
            let (er, ir) = signed(s[0], s[1]);
            let [_, _, a, b, c, d, e, f, q @ .., _, _, _, _] = *s;
            let ep = ends(u64::from_le_bytes([a, b, c, d, e, f, 0, 0]), self.ends.pick(i, er), [5, 6, 5, 5, 6, 5, 0, 0]);
            let ix = add(quads(&self.quads, q), load(self.indices.pick(i, ir).0.as_ptr()), 3);
            self.ends.put(i, Ends(ep.to_le_bytes()));
            let mut kept = Indices::default();
            store(kept.0.as_mut_ptr(), ix);
            self.indices.put(i, kept);
            half1(ep, ix)
        }
    }

    #[inline(always)]
    unsafe fn bc4(&mut self, t: &Tables, i: usize, s: &[u8; 16]) -> u64 {
        unsafe {
            let (er, ir) = signed(s[0], s[1]);
            let ep = ends(u64::from(u16::from_le_bytes([s[2], s[3]])), self.ends.pick(i, er), [8, 8, 0, 0, 0, 0, 0, 0]);
            // The first eight count.
            let symbols = of64((u128::from_le_bytes(*s) >> 32) as u64);
            let ix = add(ranks(&t.rank4, symbols).0, load(self.indices.pick(i, ir).0.as_ptr()), 7);
            self.ends.put(i, Ends(ep.to_le_bytes()));
            let mut kept = Indices::default();
            store(kept.0.as_mut_ptr(), ix);
            self.indices.put(i, kept);
            half4(ep, ix)
        }
    }

    #[inline(always)]
    unsafe fn bc3(&mut self, t: &Tables, i: usize, s: &[u8; 32]) -> u128 {
        unsafe {
            let (er, ir) = paired(s);
            let ep = ends(
                u64::from_le_bytes([s[14], s[16], s[18], s[15], s[17], s[19], s[4], s[5]]),
                self.ends.pick(i, er),
                [5, 6, 5, 5, 6, 5, 8, 8],
            );
            let of = load2(self.indices.pick(i, ir).0.as_ptr());
            let alpha = add(ranks(&t.rank3a, load(s.as_ptr().add(6))).0, of.0, 7);
            let colour = add(quads(&self.quads, [s[20], s[21], s[22], s[23]]), of.1, 3);
            self.ends.put(i, Ends(ep.to_le_bytes()));
            let mut kept = Indices::default();
            store2(kept.0.as_mut_ptr(), alpha, colour);
            self.indices.put(i, kept);
            u128::from(half4(ep >> 48, alpha)) | u128::from(half1(ep, colour)) << 64
        }
    }

    #[inline(always)]
    unsafe fn bc5(&mut self, t: &Tables, i: usize, s: &[u8; 32]) -> u128 {
        unsafe {
            let (er, ir) = paired(s);
            let ep = ends(
                u64::from(u32::from_le_bytes([s[4], s[5], s[6], s[7]])),
                self.ends.pick(i, er),
                [8, 8, 8, 8, 0, 0, 0, 0],
            );
            let of = load2(self.indices.pick(i, ir).0.as_ptr());
            let (a, b) = ranks(&t.rank5, load(s.as_ptr().add(8)));
            let (a, b) = (add(a, of.0, 7), add(b, of.1, 7));
            self.ends.put(i, Ends(ep.to_le_bytes()));
            let mut kept = Indices::default();
            store2(kept.0.as_mut_ptr(), a, b);
            self.indices.put(i, kept);
            u128::from(half4(ep, a)) | u128::from(half4(ep >> 16, b)) << 64
        }
    }
}

impl Control {
    /// What control word `ctrl` means, `None` where its fields do not make a
    /// block of 128 bits.
    fn new(ctrl: u16) -> Option<Control> {
        let mode = ctrl & 7;
        let subsets = usize::from((ctrl & 0xff) >> 6);
        if subsets != [3, 2, 3, 2, 1, 1, 1, 2][usize::from(mode)] {
            return None;
        }
        let part = usize::from(ctrl >> 8 & 63);
        let rot = usize::from(ctrl >> 3 & 3);
        // Only modes 4 and 5 carry rotation. Send unusual tables through
        // the same scalar implementation as before.
        if rot != 0 && !matches!(mode, 4 | 5) {
            return None;
        }
        let prec = bc7_precision(ctrl);
        let widths = BC7_INDEX[usize::from(mode)];
        let mut head = Bits::default();
        head.put(1 << mode, u32::from(mode) + 1);
        match mode {
            0 => head.put(part as u64, 4),
            1 | 2 | 3 | 7 => head.put(part as u64, 6),
            4 => {
                head.put(rot as u64, 2);
                head.put(u64::from(ctrl >> 5 & 1), 1);
            }
            5 => head.put(rot as u64, 2),
            _ => {}
        }
        let mut order = [0, 1, 2, 3];
        if rot != 0 {
            order.swap(3, rot - 1);
        }
        let mut place = head.at as usize;
        let (mut bits, mut at) = ([0u8; 4], [0u8; 4]);
        for ch in order {
            if prec[ch] != 0 {
                bits[ch] = prec[ch] - u8::from(ch == 0 && pbits(mode));
                at[ch] = place as u8;
                place += 2 * subsets * usize::from(bits[ch]);
            }
        }
        let p_at = place;
        place += if mode == 1 { subsets } else if pbits(mode) { 2 * subsets } else { 0 };
        let mut index_at = [0usize; 2];
        let anchors: &[u8] = match subsets {
            2 => &[ANCHOR2[part], 0],
            3 => &[ANCHOR3A[part].max(ANCHOR3B[part]), ANCHOR3A[part].min(ANCHOR3B[part]), 0],
            _ => &[0],
        };
        let sizes = [16 * usize::from(widths[0]) - anchors.len(), (16 * usize::from(widths[1])).saturating_sub(1)];
        for set in if mode == 4 { [1, 0] } else { [0, 1] } {
            index_at[set] = place;
            place += sizes[set];
        }
        if place != 128 {
            return None;
        }
        let mut below = [u64::MAX; 3];
        for (below, &a) in below.iter_mut().zip(anchors) {
            *below = (1 << ((u32::from(a) + 1) * u32::from(widths[0]) - 1)) - 1;
        }
        // To the top of 16 bits, or down from there.
        let to_top = |c: usize| 16 - prec[c / 2];
        // Residuals in the record, by [`super::bc7`]'s `stored`; 255 is none.
        let three = subsets == 3;
        let rows = if three {
            [
                [4, 5, 6, 7, 8, 9, 255, 255, 12, 13, 14, 15, 16, 17, 255, 255],
                [20, 21, 10, 11, 18, 19, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255],
            ]
        } else {
            [[4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19], [255; 16]]
        };
        Some(Control {
            up: std::array::from_fn(|c| left16(to_top(c))),
            mask: std::array::from_fn(|c| if prec[c / 2] == 0 { 0 } else { 0xffff << (16 - prec[c / 2]) }),
            down: std::array::from_fn(|c| right16(to_top(c) + u8::from(c < 2 && pbits(mode)))),
            rows,
            beside: bits.map(beside),
            bits: bits.map(|b| 2 * b),
            at,
            below,
            below1: if widths[1] == 0 { u64::MAX } else { (1 << (widths[1] - 1)) - 1 },
            head: head.v as u64,
            width: widths,
            index_at: index_at.map(|a| (a & 127) as u8),
            p_at: (p_at & 127) as u8,
            p_shift: 16 - prec[0],
            p_mask: if !pbits(mode) { 0 } else { u8::MAX },
            p_shared: mode == 1,
            subsets: subsets as u8,
        })
    }
}

impl<'t> Bc7Rings<'t> {
    fn new(t: &Tables, controls: &'t Controls) -> Option<Self> {
        let codes = controls.codes.as_deref()?;
        let start = controls.initial.get_or_init(|| Bc7Start::new(t));
        Some(Self {
            rows: start.rows.clone(),
            sets: start.sets.clone(),
            controls: codes,
        })
    }
}

impl Bc7Start {
    fn new(t: &Tables) -> Self {
        Self {
            rows: Ring::new(|k| {
                let ep = &t.bc7[k].0;
                let has = usize::from((ep.ctrl & 0xff) >> 6);
                Rows(std::array::from_fn(|row| ep.rows[if row < has { row } else { 0 }]))
            }),
            sets: Ring::new(|k| {
                let ix = &t.bc7[k].1;
                Sets(std::array::from_fn(|set| {
                    ix.ix[set].map(|v| if ix.bits[set] == 0 { 0 } else { ((v as u16) << (8 - ix.bits[set])) as u8 })
                }))
            }),
        }
    }
}

/// Bytes of index sets 0 and 1 in the record, twice each, and which half of
/// a byte's bits comes first: the odd ones but for the last four pixels.
const SET: [[u8; 16]; 2] = [
    [22, 22, 23, 23, 24, 24, 25, 25, 26, 26, 27, 27, 28, 28, 29, 29],
    [12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 20, 20, 21, 21],
];
const HALF: [i8; 16] = [-1, 0, -1, 0, -1, 0, -1, 0, -1, 0, -1, 0, 0, -1, 0, -1];

/// One BC7 block: [`super::bc7`] and [`super::bc7_pack`].
#[inline(always)]
unsafe fn block_of(rows: &mut Ring<Rows>, sets: &mut Ring<Sets>, c: &Control, i: usize, s: &[u8; 32]) -> u128 {
    // SAFETY: the loads and stores are of whole arrays; the callers'
    // machine ([`super::simd`]).
    unsafe {
        let (er, ir) = paired(s);
        let record = load2(s.as_ptr());

        // Endpoints.
        let of: *const u8 = rows.pick(i, er).0.as_ptr().cast();
        let mask = load(c.mask.as_ptr().cast());
        let row = |residual: V, of: V| add16(and(of, mask), raise16(residual, &c.up));
        let two = widen(zigzag8(look2(record, load(c.rows[0].as_ptr()))));
        let last = widen(zigzag8(look2(record, load(c.rows[1].as_ptr()))));
        let r0 = row(two.0, load(of));
        let r1 = row(two.1, load(of.add(16)));
        let r2 = row(last.0, load(of.add(32)));
        let has1 = all8(if c.subsets > 1 { 0xff } else { 0 });
        let has2 = all8(if c.subsets > 2 { 0xff } else { 0 });
        let mut kept = Rows::default();
        let to: *mut u8 = kept.0.as_mut_ptr().cast();
        store(to, r0);
        store(to.add(16), select(has1, r1, r0));
        store(to.add(32), select(has2, r2, r0));
        rows.put(i, kept);
        // Per channel the subset's two fields side by side.
        let fields = |r: V| halves(join16(lower16(r, &c.down), &c.beside));
        let (r1, r2) = (and(r1, has1), and(r2, has2));
        let (f0, f1, f2) = (fields(r0), fields(r1), fields(r2));
        let channel = |a: u64, b: u64, d: u64, ch: usize| {
            let n = c.bits[ch] & 31;
            u128::from((a & 0xffff_ffff) | (b & 0xffff_ffff) << n | (d & 0xffff_ffff) << (2 * n)) << (c.at[ch] & 127)
        };
        let mut block = u128::from(c.head)
            | channel(f0.0, f1.0, f2.0, 0)
            | channel(f0.0 >> 32, f1.0 >> 32, f2.0 >> 32, 1)
            | channel(f0.1, f1.1, f2.1, 2)
            | channel(f0.1 >> 32, f1.1 >> 32, f2.1 >> 32, 3);
        // Red's lowest bits are the p-bits.
        let red = |r: V| {
            let r = first32(r) >> (c.p_shift & 15);
            (r & 1, (r >> 15 & 2) | (r & 1))
        };
        let (p0, p1, p2) = (red(r0), red(r1), red(r2));
        let p = if c.p_shared { p0.0 | p1.0 << 1 | p2.0 << 2 } else { p0.1 | p1.1 << 2 | p2.1 << 4 };
        block |= u128::from(p & u32::from(c.p_mask)) << (c.p_at & 127);

        // Indices: every second bit of each byte is a zigzag code of 4 bits.
        let of = load2(sets.pick(i, ir).0.as_ptr().cast());
        let set = |k: usize, of: V| {
            let v = every_other_bit(look2(record, load(SET[k].as_ptr())), &HALF);
            let width = usize::from(c.width[k]).min(4);
            let (kept, sum) = on_top(zigzag8(v), of, &TOP[width]);
            (kept, pack(sum, &PACKED[width]))
        };
        let ((a, mut w0), (b, w1)) = (set(0, of.0), set(1, of.1));
        let mut kept = Sets::default();
        store2(kept.0.as_mut_ptr().cast(), a, b);
        sets.put(i, kept);
        // An anchor's top bit is left out.
        let left_out = |w: u64, below: u64| (w & below) | (w >> 1 & !below);
        for below in c.below {
            w0 = left_out(w0, below);
        }
        block | u128::from(w0) << (c.index_at[0] & 127) | u128::from(left_out(w1, c.below1)) << (c.index_at[1] & 127)
    }
}
