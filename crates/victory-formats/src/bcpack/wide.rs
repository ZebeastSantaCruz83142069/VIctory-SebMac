//! mac: from HybridMac (https://github.com/TheHandsomeShr3k/HybridMac, a fork of WinMac v0.1.1; its commit 9921af4
//! of 26 December 2026, file crates/winmac-formats/src/bcpack/wide.rs; Copyright (C) 2026 WinMac contributors and
//! bobaknabe; GPL-3.0-or-later). Adapted from Animacustoms/ZverDVD v0.6.5
//! to use the existing decoder and locally supplied tables.
//!
//! mac: the lanes of [`super::lanes`], all of a round at once
//! ([`super::simd`]). It takes the same bytes in the same order and gives the
//! same symbols.
//!
//! A round is three things: every lane that is not stalled steps; the first
//! eight that ask for input get the next bytes; every lane with a symbol for
//! the current position delivers it. The state of the 12 or 16 lanes lies in
//! vectors, one byte or one word a lane, and each of the three is a handful
//! of operations over all lanes without a branch, so nothing is mispredicted
//! where the plain schedule guesses several times a round. Only the models
//! are looked up lane by lane.
//!
//! What a lane does seldom is left to [`State::step_one`]: headers, lengths
//! and the last bytes of a fragment. Such a lane is *special* and sits out
//! the wide step; [`State::round_plain`] does whole rounds that way, at the
//! ends of the input.
use super::simd::*;
use super::{Error, LOW, MODELS, ROUND_BYTES, Tables, bucket_of};

/// One bucket of a model.
#[derive(Clone, Copy, Default)]
#[repr(C, align(16))]
struct Bucket {
    /// The slot before its first, so that a slot less this counts from 1.
    before: u32,
    /// Slots a symbol.
    freq: u32,
    /// `(2^32 - 1) / freq`, rounded down: times a count from 1, the upper
    /// half is the symbols before it, exactly (`every_slot_decodes_alike`).
    recip: u32,
    /// Its first symbol, or [`UNSURE`].
    first: u32,
}

/// Where a window of slots has more than one bucket, its entry is a bucket
/// whose symbol shows this bit: the lane is looked at again ([`State::settle`]).
const UNSURE: u32 = 1 << 31;
const WINDOW_BITS: u32 = 5;
const WINDOWS: usize = (1 << 16) >> WINDOW_BITS;
/// Index of bucket 0 counted in buckets from the start of [`Model`].
const FIRST: usize = WINDOWS / size_of::<Bucket>();
const UNSURE_AT: usize = FIRST + 9;

/// One model. The windows' entries count buckets from the model's own start,
/// so one register addresses both.
#[repr(C, align(64))]
struct Model {
    windows: [u8; WINDOWS],
    buckets: [Bucket; 16],
}

/// The models of a table set for [`run`].
pub(super) struct Models(Box<[Model]>);

impl Models {
    pub(super) fn new(t: &Tables) -> Models {
        let model = |m: usize| {
            let mut buckets = [Bucket::default(); 16];
            for (b, bucket) in buckets.iter_mut().enumerate().take(m / 16 + 2) {
                // Bucket 0 is symbol 0, which owns every slot but slot 0.
                let less = u32::from(b == 0);
                let freq = t.freq[m][b] - less;
                *bucket = Bucket {
                    before: (t.start[m][b] + less).wrapping_sub(1),
                    freq,
                    recip: u32::MAX.checked_div(freq).unwrap_or(0),
                    first: (1u32 << b) >> 1,
                };
            }
            buckets[UNSURE_AT - FIRST].first = UNSURE;
            let mut windows = [0u8; WINDOWS];
            for (w, entry) in windows.iter_mut().enumerate() {
                let first = (w as u32) << WINDOW_BITS;
                let b = bucket_of(t, m as u8, first);
                let one = b == bucket_of(t, m as u8, first + (1 << WINDOW_BITS) - 1);
                *entry = (if one { FIRST + b } else { UNSURE_AT }) as u8;
            }
            Model { windows, buckets }
        };
        Models((0..MODELS).map(model).collect())
    }
}

/// All ones for "yes", a byte a lane.
type Mask = [u8; 16];
const YES: u8 = 0xff;

#[repr(C, align(16))]
struct State<'t> {
    t: &'t Tables,
    models: &'t Models,
    x: [u32; 16],
    /// Bytes the fragment has left.
    left: [u32; 16],
    latch: [u8; 16],
    /// `latch` holds a byte.
    held: Mask,
    out: [u8; 16],
    /// `out` holds a symbol.
    ready: Mask,
    /// The lane has delivered its symbol of the current position.
    done: Mask,
    stalled: Mask,
    /// The current position's symbols so far.
    current: [u8; 16],
    /// For special lanes: does not ask for input though it holds none.
    mute: Mask,
    model: [&'t Model; 16],
    number: [u8; 16],
    width: [u8; 16],
    phase: [u8; 16],
    long: [bool; 16],
    reset: [bool; 16],
    lanes: usize,
}

const PAYLOAD: u8 = 3;

impl State<'_> {
    /// [`super::Lane::step`] for one lane.
    #[inline(never)]
    fn step_one(&mut self, j: usize) {
        if self.phase[j] == PAYLOAD {
            let mut x = self.x[j];
            if x < LOW && self.held[j] != 0 {
                x = x << 8 | u32::from(self.latch[j]);
                self.left[j] = self.left[j].wrapping_sub(1);
                self.held[j] = 0;
            }
            let mut need = self.left[j] != 0 && self.held[j] == 0;
            if x > LOW {
                let b = bucket_of(self.t, self.number[j], x & 0xffff);
                let (symbol, next) = self.model[j].buckets[b].decode(x);
                self.x[j] = next;
                (self.out[j], self.ready[j]) = (symbol, YES);
            } else if self.left[j] != 0 {
                self.x[j] = x;
            } else {
                // The fragment ends; a byte read in this step does not reach the carried state.
                self.phase[j] = 0;
                need = self.held[j] == 0;
                if self.reset[j] {
                    self.x[j] = 0;
                }
            }
            self.mute[j] = if need { 0 } else { YES };
            return;
        }
        if self.held[j] == 0 {
            return;
        }
        let b = self.latch[j];
        (self.held[j], self.mute[j]) = (0, 0);
        match self.phase[j] {
            0 => {
                // The top two bits shrink the alphabet; width >= 3.
                self.number[j] = (self.width[j] - (b >> 6)) * 16 + (b & 15);
                self.model[j] = &self.models.0[usize::from(self.number[j])];
                self.reset[j] = b & 0x10 != 0;
                self.long[j] = b & 0x20 != 0;
                self.left[j] = 0;
                self.phase[j] = 1;
            }
            1 if self.long[j] => {
                self.left[j] = b.into();
                self.phase[j] = 2;
            }
            1 => {
                self.left[j] = u32::from(b) + 1;
                self.phase[j] = PAYLOAD;
            }
            _ => {
                self.left[j] = (u32::from(b) << 8 | self.left[j]) + 257;
                self.phase[j] = PAYLOAD;
            }
        }
    }

    /// A whole round the plain way, `src` from its next byte on. Gives the
    /// bytes taken, whether a symbol was delivered, and whether that filled
    /// the position (`current`).
    fn round_plain(&mut self, src: &[u8]) -> (usize, bool, bool) {
        let (mut taken, mut moved) = (0, false);
        for j in 0..self.lanes {
            let before = taken;
            if self.stalled[j] == 0 {
                self.step_one(j);
            }
            let need = self.held[j] == 0 && self.mute[j] == 0;
            let waiting = self.ready[j] & self.done[j] != 0;
            if need && !waiting && taken < ROUND_BYTES
                && let Some(&b) = src.get(taken)
            {
                (self.latch[j], self.held[j]) = (b, YES);
                taken += 1;
            }
            self.stalled[j] = if (need && before >= ROUND_BYTES) || waiting { YES } else { 0 };
            if self.stalled[j] == 0 && self.ready[j] != 0 {
                (self.current[j], self.ready[j], self.done[j]) = (self.out[j], 0, YES);
                moved = true;
            }
        }
        let full = self.done == [YES; 16];
        if full {
            self.done[..self.lanes].fill(0);
        }
        (taken, moved, full)
    }

    /// The symbols and next states of the lanes whose window has more than
    /// one bucket.
    #[cold]
    #[inline(never)]
    fn settle(&self, x: &[u32; 16], symbols: &mut [u32; 16], next: &mut [u32; 16]) {
        for j in 0..self.lanes {
            let slot = x[j] & 0xffff;
            if usize::from(self.model[j].windows[(slot >> WINDOW_BITS) as usize]) == UNSURE_AT {
                let b = bucket_of(self.t, self.number[j], slot);
                let (symbol, state) = self.model[j].buckets[b].decode(x[j]);
                (symbols[j], next[j]) = (symbol.into(), state);
            }
        }
    }
}

impl Bucket {
    /// The symbol and the next state of a state in this bucket.
    #[inline(always)]
    fn decode(&self, x: u32) -> (u8, u32) {
        let count = (x & 0xffff).wrapping_sub(self.before);
        let q = ((u64::from(count) * u64::from(self.recip)) >> 32) as u32;
        let next = (x >> 16).wrapping_sub(q).wrapping_mul(self.freq).wrapping_add(count).wrapping_sub(1);
        (self.first.wrapping_add(q) as u8, next)
    }
}

/// `t` byte by byte: lane `4 v + i`'s byte in word `i` of vector `v`, alone
/// or four times.
const LONE: [[u8; 16]; 4] = spread(false);
const FOURFOLD: [[u8; 16]; 4] = spread(true);

const fn spread(fourfold: bool) -> [[u8; 16]; 4] {
    let mut out = [[0xff; 16]; 4];
    let mut k = 0;
    while k < 64 {
        if fourfold || k % 4 == 0 {
            out[k / 16][k % 16] = (k / 4) as u8;
        }
        k += 1;
    }
    out
}

/// Four lanes' step.
#[derive(Clone, Copy)]
struct Step {
    /// Who took the byte it held, and the state after that.
    reads: V,
    x: V,
    /// Who decodes, its symbol and its next state; a symbol with [`UNSURE`]
    /// is yet to be settled.
    decodes: V,
    symbols: V,
    next: V,
}

impl Step {
    const NONE: Step = {
        // SAFETY: 16 bytes.
        let none: V = unsafe { core::mem::transmute([0u8; 16]) };
        Step { reads: none, x: none, decodes: none, symbols: none, next: none }
    };
}

/// The step of four lanes with the states `x`: each one's `latch`, whether
/// it holds that byte and may step (`fed`), and whether it may step.
///
/// # Safety
/// The machine has what [`super::simd`] takes; four models at `models`.
#[inline(always)]
unsafe fn step4(models: *const &Model, x: V, latch: V, fed: V, steps: V) -> Step {
    // SAFETY: the window index has 11 bits, and the entries of `windows`
    // count buckets inside the model.
    unsafe {
        let low = all32(LOW);
        // Below 2^24 a lane takes the byte it holds.
        let reads = and(below32(x, low), fed);
        let state = select(reads, append32(x, latch), x);
        // Each lane's bucket.
        let bucket = |j: usize, slots: u64| {
            let model: *const Model = *models.add(j);
            let entry = *model.cast::<u8>().add(slots as usize & (WINDOWS - 1));
            load(model.cast::<Bucket>().add(usize::from(entry)).cast())
        };
        let (a, b) = halves(state);
        let (b0, b1) = (bucket(0, a >> WINDOW_BITS), bucket(1, a >> (32 + WINDOW_BITS)));
        let (b2, b3) = (bucket(2, b >> WINDOW_BITS), bucket(3, b >> (32 + WINDOW_BITS)));
        let (e, f) = (zip32_low(b0, b2), zip32_low(b1, b3));
        let (g, h) = (zip32_high(b0, b2), zip32_high(b1, b3));
        let (before, freq) = (zip32_low(e, f), zip32_high(e, f));
        let (recip, first) = (zip32_low(g, h), zip32_high(g, h));
        // [`Bucket::decode`].
        let count = sub32(and(state, all32(0xffff)), before);
        let q = mul_high32(count, recip);
        let upper = sub32(high16of32(state), q);
        Step {
            reads,
            x: state,
            decodes: and(above32(state, low), steps),
            symbols: add32(first, q),
            next: add32(add_mul32(count, upper, freq), all32(u32::MAX)),
        }
    }
}

/// `rounds` rounds of `4 W` lanes. With `MIXED` the lanes of `special` step
/// one by one.
///
/// # Safety
/// The machine has what [`super::simd`] takes. `src` has at least
/// `8 rounds + 16` bytes from here on and one before, `to` room for
/// `rounds + 1` positions of 16 bytes. Every lane that is not special is in
/// its payload with more than `rounds` bytes left.
#[cfg_attr(any(target_arch = "aarch64", target_arch = "arm64ec"), inline(always))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "ssse3,sse4.1"))]
unsafe fn rounds<const W: usize, const MIXED: bool>(
    s: &mut State,
    special: u32,
    rounds: usize,
    mut src: *const u8,
    mut to: *mut u8,
) -> (usize, usize) {
    // SAFETY: the pointers stay in the ranges above: `src` moves by at most
    // 8 a round and 16 bytes from one before it are read, `to` by at most
    // one position.
    unsafe {
        let (from, first) = (src, to);
        let none = all8(0);
        let (mut lone, mut fourfold, mut x) = ([none; 4], [none; 4], [none; 4]);
        for v in 0..W {
            lone[v] = load(LONE[v].as_ptr());
            fourfold[v] = load(FOURFOLD[v].as_ptr());
            x[v] = load32(s.x.as_ptr().add(4 * v));
        }
        let (mut latch, mut held) = (load(s.latch.as_ptr()), load(s.held.as_ptr()));
        let (mut out, mut ready) = (load(s.out.as_ptr()), load(s.ready.as_ptr()));
        let (mut done, mut stalled) = (load(s.done.as_ptr()), load(s.stalled.as_ptr()));
        let mut current = load(s.current.as_ptr());
        let mut mute = none;
        let mut read = none;
        // Lanes that are not there have always delivered.
        let absent: Mask = std::array::from_fn(|j| if j < 4 * W { 0 } else { YES });
        let absent = load(absent.as_ptr());
        let wide: Mask = std::array::from_fn(|j| if MIXED && special >> j & 1 != 0 { 0 } else { YES });
        let wide = load(wide.as_ptr());
        for _ in 0..rounds {
            if MIXED {
                for v in 0..W {
                    store32(s.x.as_mut_ptr().add(4 * v), x[v]);
                }
                store(s.latch.as_mut_ptr(), latch);
                store(s.held.as_mut_ptr(), held);
                store(s.out.as_mut_ptr(), out);
                store(s.ready.as_mut_ptr(), ready);
                store(s.stalled.as_mut_ptr(), stalled);
                let mut which = special;
                while which != 0 {
                    let j = which.trailing_zeros() as usize;
                    which &= which - 1;
                    if s.stalled[j] == 0 {
                        s.step_one(j);
                    }
                }
                for v in 0..W {
                    x[v] = load32(s.x.as_ptr().add(4 * v));
                }
                (latch, held) = (load(s.latch.as_ptr()), load(s.held.as_ptr()));
                (out, ready) = (load(s.out.as_ptr()), load(s.ready.as_ptr()));
                // Of lanes in their payload the wide step keeps no such mark.
                mute = without(load(s.mute.as_ptr()), wide);
            }
            // Every lane steps that may.
            let mut steps = not(stalled);
            if MIXED {
                steps = and(steps, wide);
            }
            let fed = and(held, steps);
            // Written out, not a loop: x86-64 has too few registers for the
            // compiler to see that it should.
            let step = |v: usize| {
                let models = s.model.as_ptr().add(4 * v);
                step4(models, x[v], look(latch, lone[v]), look(fed, fourfold[v]), look(steps, fourfold[v]))
            };
            let four = [step(0), step(1), step(2), if W == 4 { step(3) } else { Step::NONE }];
            let [mut symbols, mut next] = [four.map(|f| f.symbols), four.map(|f| f.next)];
            if any_top32(or(or(symbols[0], symbols[1]), or(symbols[2], symbols[3]))) {
                let (mut x_, mut symbols_, mut next_) = ([0u32; 16], [0u32; 16], [0u32; 16]);
                for v in 0..W {
                    store32(x_.as_mut_ptr().add(4 * v), four[v].x);
                    store32(symbols_.as_mut_ptr().add(4 * v), symbols[v]);
                    store32(next_.as_mut_ptr().add(4 * v), next[v]);
                }
                s.settle(&x_, &mut symbols_, &mut next_);
                for v in 0..W {
                    symbols[v] = load32(symbols_.as_ptr().add(4 * v));
                    next[v] = load32(next_.as_ptr().add(4 * v));
                }
            }
            for v in 0..W {
                x[v] = select(four[v].decodes, next[v], four[v].x);
            }
            let (took, decoded) = (narrow_masks(four.map(|f| f.reads)), narrow_masks(four.map(|f| f.decodes)));
            held = without(held, took);
            read = sub8(read, took);
            out = select(decoded, narrow(symbols), out);
            ready = or(ready, decoded);

            // The first eight that ask and do not wait for the others get a
            // byte each, in lane order; who asks after them sits out a round.
            let waiting = and(ready, done);
            let asking = not(or(or(held, waiting), mute));
            // How many ask up to and with each lane.
            let nth = sums8(and(asking, all8(1)));
            let given = and(asking, at_most8(nth, all8(ROUND_BYTES as u8)));
            latch = select(given, look(load(src.sub(1)), nth), latch);
            held = or(held, given);
            src = src.add(usize::from(last8(nth)).min(ROUND_BYTES));
            stalled = or(waiting, without(asking, given));

            // Who is not stalled delivers.
            let delivers = without(ready, stalled);
            current = select(delivers, out, current);
            ready = and(ready, stalled);
            done = or(done, delivers);
            store(to, current);
            let (step, full) = whole(done);
            to = to.add(step);
            done = or(without(done, full), absent);
        }
        for v in 0..W {
            store32(s.x.as_mut_ptr().add(4 * v), x[v]);
        }
        store(s.latch.as_mut_ptr(), latch);
        store(s.held.as_mut_ptr(), held);
        store(s.out.as_mut_ptr(), out);
        store(s.ready.as_mut_ptr(), ready);
        store(s.done.as_mut_ptr(), done);
        store(s.stalled.as_mut_ptr(), stalled);
        store(s.current.as_mut_ptr(), current);
        let mut reads = [0u8; 16];
        store(reads.as_mut_ptr(), read);
        for j in 0..4 * W {
            s.left[j] = s.left[j].wrapping_sub(reads[j].into());
        }
        (src.offset_from(from) as usize, to.offset_from(first) as usize / 16)
    }
}

/// Rounds in a go: the counts of bytes read are bytes themselves.
const MOST: usize = 255;
/// Rounds in a go while lanes are special.
const FEW: usize = 8;
/// Room for positions decoded past a chunk's last.
const SPARE: usize = MOST + 1;

/// [`super::lanes`]: `per` symbols a block from each lane, `chunk` blocks at
/// a time. `sink` gets their records, `16 per` bytes a block with the lanes'
/// symbols side by side as in [`super::lanes`], and the block count.
pub(super) fn run(
    t: &Tables,
    models: &Models,
    widths: &[u8],
    per: usize,
    blocks: usize,
    src: &[u8],
    chunk: usize,
    mut sink: impl FnMut(&mut [u8], usize) -> Result<(), Error>,
) -> Result<(), Error> {
    let lanes = widths.len();
    if !there() {
        return Err(Error("the machine lacks SSE4.1"));
    }
    if !(lanes == 12 || lanes == 16) || !(per == 1 || per == 2) || widths.iter().any(|w| !(3..=7).contains(w)) {
        return Err(Error("unsupported lane layout"));
    }
    let mut s = State {
        t,
        models,
        x: [0; 16],
        left: [0; 16],
        latch: [0; 16],
        held: std::array::from_fn(|j| if j < lanes { 0 } else { YES }),
        out: [0; 16],
        ready: std::array::from_fn(|j| if j < lanes { 0 } else { YES }),
        done: std::array::from_fn(|j| if j < lanes { 0 } else { YES }),
        stalled: std::array::from_fn(|j| if j < lanes { 0 } else { YES }),
        current: [0; 16],
        mute: [0; 16],
        model: [&models.0[0]; 16],
        number: [0; 16],
        width: std::array::from_fn(|j| widths.get(j).copied().unwrap_or(3)),
        phase: [0; 16],
        long: [false; 16],
        reset: [false; 16],
        lanes,
    };
    let chunk = chunk.min(blocks) * per;
    let mut symbols = vec![0u8; (chunk + SPARE) * 16];
    // Positions in `symbols`, and those still to come, with them.
    let (mut at, mut to_come) = (0, blocks * per);
    let (mut next, mut idle, mut plainly) = (0, 0, 0);
    loop {
        // Which lanes may take the wide step, and for how many rounds.
        let mut go = MOST.min(to_come - at).min((src.len() - next).saturating_sub(16) / ROUND_BYTES);
        let mut special = 0u32;
        for j in 0..lanes {
            if s.phase[j] == PAYLOAD && s.left[j] as usize > FEW {
                go = go.min(s.left[j] as usize - 1);
                s.mute[j] = 0;
            } else {
                special |= 1 << j;
            }
        }
        if special != 0 {
            go = go.min(FEW);
        }
        if go == 0 || next == 0 || plainly != 0 {
            let (bytes, delivered, full) = s.round_plain(&src[next..]);
            if full {
                symbols[16 * at..][..16].copy_from_slice(&s.current);
                at += 1;
            }
            next += bytes;
            plainly = usize::saturating_sub(plainly, 1);
            idle = if bytes > 0 || delivered || full { 0 } else { idle + 1 };
            if idle > 3 {
                return Err(Error("the stream ends early or is corrupt"));
            }
        } else {
            let (from, to) = (src[next..].as_ptr(), symbols[16 * at..].as_mut_ptr());
            // SAFETY: checked above; `go` keeps to the input and to every wide lane's
            // bytes; `at` is below `chunk`, so there is room for `MOST`
            // positions and one more; a byte is before `from`.
            let (bytes, positions) = unsafe {
                match (lanes, special) {
                    (12, 0) => rounds::<3, false>(&mut s, 0, go, from, to),
                    (12, _) => rounds::<3, true>(&mut s, special, go, from, to),
                    (_, 0) => rounds::<4, false>(&mut s, 0, go, from, to),
                    (_, _) => rounds::<4, true>(&mut s, special, go, from, to),
                }
            };
            at += positions;
            next += bytes;
            // No byte and no position in all these rounds: maybe nothing
            // will ever move again, which the plain rounds find out.
            (plainly, idle) = (if bytes == 0 && positions == 0 { 8 } else { 0 }, 0);
        }
        if at >= chunk || at == to_come {
            let whole = at / per;
            if per == 2 {
                // Lane by lane instead of position by position.
                for pair in symbols[..32 * whole].as_chunks_mut::<32>().0 {
                    // SAFETY: 32 bytes, read and written.
                    unsafe {
                        let (a, b) = load2(pair.as_ptr());
                        store2(pair.as_mut_ptr(), zip8_low(a, b), zip8_high(a, b));
                    }
                }
            }
            sink(&mut symbols[..16 * per * whole], whole)?;
            let rest = at - whole * per;
            symbols.copy_within(16 * per * whole..16 * at, 0);
            to_come -= whole * per;
            at = rest;
            if to_come == 0 {
                return Ok(());
            }
        }
    }
}

const _: () = assert!(size_of::<Bucket>() == 16 && FIRST == 128);
