// FFmpeg upstream copyright (c) 2007 Baptiste Coudurier, Benjamin Larsson, Ulion
// Copyright (c) 2008–2011 Sascha Sommer, Benjamin Larsson
//! XMA2, the console's hardware audio codec: mono or stereo WMA Pro frames of
//! 512 samples per channel, packed into 2048-byte packets.
//!
//! A packet starts with a 32-bit header (MSB first): the number of frames
//! that begin in it (6 bits), the number of bits that finish the previous
//! frame before the first new one (15), metadata (3) and how many packets of
//! other streams follow before this stream's next packet (8). Every frame
//! starts with its length in bits (15) and ends with a "more frames" bit.
//!
//! The frame decoder follows FFmpeg's `wmaprodec.c` (LGPL-2.1-or-later, used
//! under GPL-3.0-or-later) restricted to what XMA needs: at most two
//! channels, four subframe sizes (512 down to 128), no LFE channel.

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
mod neon;
#[cfg(target_arch = "x86_64")]
mod sse;
mod tables;

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
use neon as sse;

use std::sync::OnceLock;

use tables::*;

pub const PACKET_BYTES: usize = 2048;
const PACKET_BITS: usize = PACKET_BYTES * 8;
const HEADER_BITS: usize = 32;
/// Samples per channel in one frame.
pub const FRAME_SAMPLES: usize = 512;
/// Samples per channel in one subframe, the unit of skips and loop ends.
pub const SUBFRAME_SAMPLES: usize = 128;
const LENGTH_BITS: u32 = 15;
/// 512 >> 2: the smallest subframe.
const MIN_SUBFRAME: usize = SUBFRAME_SAMPLES;
const BLOCK_SIZES: usize = 3;
const MAX_BANDS: usize = 29;
const MAX_SUBFRAMES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XMA: {}", self.0)
    }
}

impl std::error::Error for Error {}

// Packets.

/// A packet's header fields.
#[derive(Debug, Clone, Copy)]
pub struct Packet {
    pub frames: u32,
    pub first_frame_bit: u32,
    pub skip: u32,
}

pub fn packet(data: &[u8], index: usize) -> Option<Packet> {
    let start = index.checked_mul(PACKET_BYTES)?;
    let b = data.get(start..)?.get(..4)?;
    let h = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    Some(Packet {
        frames: h >> 26,
        first_frame_bit: (h >> 11) & 0x7fff,
        skip: h & 0xff,
    })
}

/// One frame's bits gathered out of its packets.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The frame from its length field on, MSB first.
    pub data: Vec<u8>,
    pub bits: usize,
    /// Bit offset in the buffer where it starts, and where the next frame
    /// starts (`None` when the buffer has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

/// Bit positions in a buffer of packets, skipping each packet's header and
/// the packets of other streams.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn bit(&mut self) -> Option<u32> {
        if self.pos.is_multiple_of(PACKET_BITS) {
            // Leaving a packet: jump over the other streams' packets.
            let previous = self.pos / PACKET_BITS;
            if previous > 0 {
                let skip = packet(self.data, previous - 1)?.skip as usize;
                self.pos = (previous + skip) * PACKET_BITS;
            }
            self.pos += HEADER_BITS;
        }
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(bit as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }

    /// mac: [`Self::bits`] at once where all of them lie in the packet's payload.
    fn bits_at_once(&mut self, n: u32) -> Option<u32> {
        let in_packet = self.pos % PACKET_BITS;
        if in_packet != 0 && n <= 24 && in_packet + n as usize <= PACKET_BITS {
            if let Some(&[a, b, c, d]) = self.data.get(self.pos / 8..).and_then(|rest| rest.first_chunk::<4>()) {
                let word = u32::from_be_bytes([a, b, c, d]) << (self.pos % 8);
                self.pos += n as usize;
                return Some(word.checked_shr(32 - n).unwrap_or(0));
            }
        }
        self.bits(n)
    }

    /// mac: `count` of [`Self::byte`] put at the end of `out`, a packet's run of them at once.
    fn bytes_at_once(&mut self, mut count: usize, out: &mut Vec<u8>) -> Option<()> {
        while count > 0 {
            let in_packet = self.pos % PACKET_BITS;
            let run = if in_packet == 0 { 0 } else { count.min((PACKET_BITS - in_packet) / 8) };
            let (at, shift) = (self.pos / 8, self.pos % 8);
            match self.data.get(at..at + run + usize::from(shift != 0)) {
                Some(from) if run > 0 => {
                    if shift == 0 {
                        out.extend_from_slice(from);
                    } else {
                        out.extend(from.iter().zip(&from[1..]).map(|(&a, &b)| (a << shift) | (b >> (8 - shift))));
                    }
                    self.pos += run * 8;
                    count -= run;
                }
                _ => {
                    out.push(self.byte()?);
                    count -= 1;
                }
            }
        }
        Some(())
    }

    /// A payload byte, MSB first. At a packet edge the individual bits
    /// may be separated by a header and other streams' packets.
    fn byte(&mut self) -> Option<u8> {
        let in_packet = self.pos % PACKET_BITS;
        if in_packet == 0 || in_packet > PACKET_BITS - 8 {
            return self.bits(8).map(|v| v as u8);
        }
        let at = self.pos / 8;
        let shift = self.pos % 8;
        let first = *self.data.get(at)?;
        let byte = if shift == 0 {
            first
        } else {
            (first << shift) | (self.data.get(at + 1)? >> (8 - shift))
        };
        self.pos += 8;
        Some(byte)
    }
}

/// Reads the frame starting at bit `start` (a frame start inside a packet's
/// payload) of `data`, a buffer of whole packets of one stream.
pub fn read_frame(data: &[u8], start: usize) -> Option<Frame> {
    let mut cursor = Cursor { data, pos: start };
    let bits = cursor.bits(LENGTH_BITS)? as usize;
    if bits <= LENGTH_BITS as usize || bits == 0x7fff {
        return None;
    }
    let mut out = Vec::with_capacity(bits.div_ceil(8));
    let mut cursor = Cursor { data, pos: start };
    for _ in 0..bits / 8 {
        out.push(cursor.byte()?);
    }
    let tail = (bits % 8) as u32;
    if tail != 0 {
        out.push((cursor.bits(tail)? << (8 - tail)) as u8);
    }
    let end = cursor.pos;
    let next = next_frame(data, start, end, Cursor::bits);
    Some(Frame {
        data: out,
        bits,
        start,
        next,
    })
}

/// mac (`VICTORY_XMA_LEAN`): [`read_frame`] with the frame's bytes gathered a packet's run at once, into `buffer`, which
/// a caller hands on from frame to frame; the same frame, or none where that gives none.
pub fn read_frame_at_once(data: &[u8], start: usize, mut buffer: Vec<u8>) -> Option<Frame> {
    let bits = Cursor { data, pos: start }.bits_at_once(LENGTH_BITS)? as usize;
    if bits <= LENGTH_BITS as usize || bits == 0x7fff {
        return None;
    }
    buffer.clear();
    buffer.reserve(bits.div_ceil(8));
    let mut cursor = Cursor { data, pos: start };
    cursor.bytes_at_once(bits / 8, &mut buffer)?;
    let tail = (bits % 8) as u32;
    if tail != 0 {
        buffer.push((cursor.bits(tail)? << (8 - tail)) as u8);
    }
    let next = next_frame(data, start, cursor.pos, Cursor::bits_at_once);
    Some(Frame { data: buffer, bits, start, next })
}

/// Where [`read_frame`] gave none: whether a frame does begin at bit `start`
/// of `data` and only its end is missing (its length field too, perhaps).
pub fn frame_is_cut(data: &[u8], start: usize) -> bool {
    if start / 8 >= data.len() {
        return false;
    }
    match (Cursor { data, pos: start }).bits(LENGTH_BITS) {
        None => true,
        Some(bits) => bits > LENGTH_BITS && bits != 0x7fff,
    }
}

/// Where the frame after the one at `start`..`end` begins: right after it,
/// unless it was the last frame to begin in its packet and the rest of that
/// packet is padding.
fn next_frame<'a>(data: &'a [u8], start: usize, end: usize, read: impl Fn(&mut Cursor<'a>, u32) -> Option<u32>) -> Option<usize> {
    let index = start / PACKET_BITS;
    let header = packet(data, index)?;
    let mut at = index * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
    let mut number = 0;
    while at < start {
        let mut cursor = Cursor { data, pos: at };
        let bits = read(&mut cursor, LENGTH_BITS)? as usize;
        // The same rule as `read_frame`: a length that does not cover its own
        // field is not a frame. A zero length would never move `at`, so a
        // damaged packet would loop here for good.
        if bits <= LENGTH_BITS as usize {
            return None;
        }
        at += bits;
        number += 1;
    }
    let last = number + 1 >= header.frames;
    let mut end = end;
    // A frame that ends in a packet where no frame begins (the tail of a frame
    // that crossed packets, then padding) is the last one before the next
    // packet that has frames.
    let ends_in_packet_without_frames =
        end / PACKET_BITS != index && !end.is_multiple_of(PACKET_BITS) && packet(data, end / PACKET_BITS)?.frames == 0;
    if end.is_multiple_of(PACKET_BITS) || (last && end / PACKET_BITS == index) || ends_in_packet_without_frames {
        // The next frame begins in the next packet of this stream that has one;
        // a packet with none (a frame spans all of it) holds no start.
        let mut next = (end - 1) / PACKET_BITS + 1 + packet(data, (end - 1) / PACKET_BITS)?.skip as usize;
        let mut header = packet(data, next)?;
        while header.frames == 0 {
            next += 1 + header.skip as usize;
            header = packet(data, next)?;
        }
        end = next * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
    }
    (end / 8 < data.len()).then_some(end)
}

// XMA lookup tables and rounding adapted from ZverDVD 0.4.0,
// 0d9d74638b69a52e2448851d6c1ff1b790c46bd1 (GPL-3.0-or-later).
// The comparison path is compiled only for synthetic tests.
const FAST_OFF: u8 = 0;
const FAST_ON: u8 = 1;
#[cfg(test)]
const FAST_CHECK: u8 = 2;

static FAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(FAST_OFF);
#[cfg(test)]
static FAST_DIFFERENCES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Select the equivalent fast decoder once when the XMA worker starts.
/// Prepare the tables here, before the worker takes a voice lock.
pub fn set_fast(enabled: bool) {
    if enabled {
        let _ = codes();
    }
    FAST.store(u8::from(enabled), std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
fn fast_differences() -> u64 {
    FAST_DIFFERENCES.load(std::sync::atomic::Ordering::Relaxed)
}

#[inline]
fn fast() -> u8 {
    #[cfg(test)]
    if let Some(mode) = tests::FAST.with(std::cell::Cell::get) {
        return mode;
    }
    FAST.load(std::sync::atomic::Ordering::Relaxed)
}

/// `old()` or `new()` as the switch says; with `check` both, the old one's
/// answer, a difference counted.
#[inline]
fn either<T: PartialEq>(old: impl FnOnce() -> T, new: impl FnOnce() -> T) -> T {
    match fast() {
        FAST_ON => new(),
        #[cfg(test)]
        FAST_CHECK => {
            let (old, new) = (old(), new());
            if old != new {
                FAST_DIFFERENCES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            old
        }
        _ => old(),
    }
}

// Adapted from ZverDVD 0.6.5, 098a8d38 (GPL-3.0-or-later).
// mac: `VICTORY_SOUND_SSE` (off by default; the runtime sets it, [`set_sse`]):
// a decoder made with it reads eight bytes of the stream at once, does the
// inverse transform, the window and the 16-bit samples with SSE2 (`sse`) or NEON (`neon`) and
// takes the codes and steps of `VICTORY_XMA_FAST` from their tables. The
// operations and their order are the scalar ones', so the samples are the same.

static SSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_SOUND_SSE` for the decoders made from now on; false where the processor's kind has neither SSE2 nor NEON.
pub fn set_sse(on: bool) -> bool {
    let on = on && cfg!(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm64ec"));
    SSE.store(on, std::sync::atomic::Ordering::Relaxed);
    on
}

// Bitstream reading inside a frame.

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
    /// `VICTORY_SOUND_SSE`.
    quick: bool,
}

impl Bits<'_> {
    #[inline]
    fn peek32(&self) -> u32 {
        let byte = self.pos / 8;
        if self.quick
            && let Some(word) = self.data.get(byte..).and_then(|d| d.first_chunk::<8>())
        {
            return (u64::from_be_bytes(*word) << (self.pos % 8) >> 32) as u32;
        }
        let mut v = 0u64;
        for i in 0..5 {
            v = v << 8 | *self.data.get(byte + i).unwrap_or(&0) as u64;
        }
        (v << (24 + self.pos % 8) >> 32) as u32
    }

    fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek32() >> (32 - n);
        self.pos += n as usize;
        v
    }

    fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    fn signed(&mut self, n: u32) -> i32 {
        ((self.read(n) << (32 - n)) as i32) >> (32 - n)
    }

    fn consumed(&self) -> usize {
        self.pos
    }

    fn overread(&self) -> bool {
        self.pos > self.end
    }
}

/// A prefix code built like FFmpeg's `ff_vlc_init_from_lengths`: codes are
/// handed out in table order, each the next free one of its length.
struct Vlc {
    /// Left-aligned code, length, symbol; sorted by code.
    codes: Vec<(u32, u8, i32)>,
    /// mac (`VICTORY_XMA_FAST`): by a word's first [`Vlc::FIRST_BITS`] bits,
    /// the length and symbol of the code it begins with, where that code is
    /// no longer than those bits (every word with them then begins with
    /// it); length 0 where it is longer, and the code is searched for.
    first: Vec<(u8, i32)>,
}

impl Vlc {
    fn new(entries: impl Iterator<Item = (i32, u8)>) -> Vlc {
        let mut code = 0u64;
        let mut codes = Vec::new();
        for (symbol, len) in entries {
            codes.push((code as u32, len, symbol));
            code += 1 << (32 - len);
        }
        let mut vlc = Vlc { codes, first: Vec::new() };
        vlc.first = (0..1u32 << Self::FIRST_BITS)
            .map(|i| {
                let (len, symbol) = vlc.searched(i << (32 - Self::FIRST_BITS));
                if u32::from(len) <= Self::FIRST_BITS { (len, symbol) } else { (0, 0) }
            })
            .collect();
        vlc
    }

    const FIRST_BITS: u32 = 10;

    /// The length and symbol of the code word `v` begins with, by search.
    fn searched(&self, v: u32) -> (u8, i32) {
        let i = self.codes.partition_point(|c| c.0 <= v) - 1;
        let (_, len, symbol) = self.codes[i];
        (len, symbol)
    }

    /// [`Vlc::searched`], from the table where the code is short.
    fn tabled(&self, v: u32) -> (u8, i32) {
        match self.first[(v >> (32 - Self::FIRST_BITS)) as usize] {
            (0, _) => self.searched(v),
            found => found,
        }
    }

    fn read(&self, bits: &mut Bits) -> i32 {
        let v = bits.peek32();
        let (len, symbol) = if bits.quick { self.tabled(v) } else { either(|| self.searched(v), || self.tabled(v)) };
        bits.pos += len as usize;
        symbol
    }
}

struct Codes {
    scale: Vlc,
    scale_rl: Vlc,
    coef: [Vlc; 2],
    vec4: Vlc,
    vec2: Vlc,
    vec1: Vlc,
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        let pairs = |t: &'static [(u16, u8)], offset: i32| {
            Vlc::new(t.iter().map(move |&(s, l)| (s as i32 + offset, l)))
        };
        Codes {
            scale: pairs(&SCALE, -60),
            scale_rl: pairs(&SCALE_RL, 0),
            coef: [
                Vlc::new(
                    COEF0_SYMS
                        .iter()
                        .zip(COEF0_LENS)
                        .map(|(&s, l)| (s as i32, l)),
                ),
                pairs(&COEF1, 0),
            ],
            vec4: Vlc::new(
                VEC4_SYMS
                    .iter()
                    .zip(VEC4_LENS)
                    .map(|(&s, l)| (s as i32 - 1, l)),
            ),
            vec2: pairs(&VEC2, -1),
            vec1: pairs(&VEC1, 0),
        }
    })
}

/// `ff_wma_get_large_val`.
fn large_value(bits: &mut Bits) -> u32 {
    let mut n = 8;
    if bits.bit() {
        n += 8;
        if bits.bit() {
            n += 8;
            if bits.bit() {
                n += 7;
            }
        }
    }
    bits.read(n)
}

// The inverse transform.

/// Half-length inverse MDCT as FFmpeg defines it (`av_tx` MDCT, inverse):
/// `n` coefficients to the middle `n` samples of the 2n-sample window,
/// negated and scaled by `scale`. Computed as a DCT-IV through an
/// n/2-point complex FFT.
///
/// The rotations come from [`Rotations`], built once per subframe size, so
/// a subframe costs no sines or cosines and no allocation.
fn imdct_half(input: &[f32], out: &mut [f32], scale: f32) {
    let n = input.len();
    let m = n / 2;
    let built;
    let rotations = match rotations().get(n.max(1).ilog2().wrapping_sub(7) as usize) {
        Some(r) if r.pre_re.len() == m => r,
        _ => {
            built = Rotations::new(n);
            &built
        }
    };
    let mut stack = [0f64; FRAME_SAMPLES];
    let mut heap = Vec::new();
    let (re, im) = if m <= stack.len() / 2 {
        stack.split_at_mut(m)
    } else {
        heap.resize(2 * m, 0f64);
        heap.split_at_mut(m)
    };
    let im = &mut im[..m];
    // Pre-rotation, each point stored at its bit-reversed place, which is
    // where the FFT's input permutation would move it.
    let pre = rotations
        .pre_re
        .iter()
        .zip(&rotations.pre_im)
        .zip(&rotations.reversed);
    for (k, ((&c, &s), &to)) in pre.enumerate() {
        let (a, b) = (input[2 * k] as f64, input[n - 1 - 2 * k] as f64);
        re[to as usize] = a * c - b * s;
        im[to as usize] = a * s + b * c;
    }
    rotations.butterflies(re, im);
    let post = rotations.post_re.iter().zip(&rotations.post_im);
    for (k, ((&re, &im), (&c, &s))) in re.iter().zip(im.iter()).zip(post).enumerate() {
        let (wr, wi) = (re * c - im * s, re * s + im * c);
        // DCT-IV: c[2k] = Re, c[n-1-2k] = -Im; output j is c[n-1-j].
        out[n - 1 - 2 * k] = (wr as f32) * scale;
        out[2 * k] = -(wi as f32) * scale;
    }
}

/// [`imdct_half`] for `VICTORY_SOUND_SSE`: the same bits.
fn imdct_half_quick(input: &[f32], out: &mut [f32], scale: f32) {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm64ec"))]
    if let Some(rotations) = rotations().iter().find(|r| 2 * r.pre_re.len() == input.len()) {
        return sse::imdct_half(input, out, scale, rotations);
    }
    imdct_half(input, out, scale);
}

/// [`window_overlap`] for `VICTORY_SOUND_SSE`: the same bits.
fn window_overlap_quick(block: &mut [f32], window: &[f32]) {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm64ec"))]
    if block.len() % 8 == 0 && window.len() == block.len() {
        return sse::window_overlap(block, window);
    }
    window_overlap(block, window);
}

/// Everything [`imdct_half`] needs for one size `n` that does not depend on
/// the coefficients: the pre-rotation `exp(-iπk/n)` and post-rotation
/// `exp(-iπ(4k+1)/4n)` of each of the n/2 FFT points, the FFT's bit-reversed
/// order and its butterfly rotations. Each value is computed with the same
/// expression (for the butterflies the same running product) the transform
/// used to work out on every call, so it gives the same bits.
struct Rotations {
    pre_re: Vec<f64>,
    pre_im: Vec<f64>,
    post_re: Vec<f64>,
    post_im: Vec<f64>,
    /// Where the bit-reversal permutation puts each point.
    reversed: Vec<u16>,
    /// The butterfly rotations of every stage, the stage of length `len`
    /// starting at `len / 2 - 1`.
    twiddle_re: Vec<f64>,
    twiddle_im: Vec<f64>,
}

impl Rotations {
    fn new(n: usize) -> Rotations {
        let m = n / 2;
        let (pre_re, pre_im) = (0..m)
            .map(|k| {
                let (s, c) = (-std::f64::consts::PI * k as f64 / n as f64).sin_cos();
                (c, s)
            })
            .unzip();
        let (post_re, post_im) = (0..m)
            .map(|k| {
                let (s, c) =
                    (-std::f64::consts::PI * (4 * k + 1) as f64 / (4 * n) as f64).sin_cos();
                (c, s)
            })
            .unzip();
        // The swaps of the in-place bit-reversal, applied to the identity.
        let mut reversed: Vec<u16> = (0..m as u16).collect();
        let mut j = 0;
        for i in 1..m {
            let mut bit = m >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                reversed.swap(i, j);
            }
        }
        let mut twiddle_re = Vec::with_capacity(m.saturating_sub(1));
        let mut twiddle_im = Vec::with_capacity(m.saturating_sub(1));
        let mut len = 2;
        while len <= m {
            let (ws, wc) = (-2.0 * std::f64::consts::PI / len as f64).sin_cos();
            let (mut cr, mut ci) = (1.0, 0.0);
            for _ in 0..len / 2 {
                twiddle_re.push(cr);
                twiddle_im.push(ci);
                (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
            }
            len <<= 1;
        }
        Rotations {
            pre_re,
            pre_im,
            post_re,
            post_im,
            reversed,
            twiddle_re,
            twiddle_im,
        }
    }

    /// The butterfly stages of an in-place radix-2 forward DFT
    /// (`exp(-2πi nk/N)`) on points already in bit-reversed order.
    fn butterflies(&self, re: &mut [f64], im: &mut [f64]) {
        let m = re.len().min(im.len());
        let mut len = 2;
        while len <= m {
            let half = len / 2;
            let wr = &self.twiddle_re[half - 1..][..half];
            let wi = &self.twiddle_im[half - 1..][..half];
            let blocks = re[..m]
                .chunks_exact_mut(len)
                .zip(im[..m].chunks_exact_mut(len));
            for (re, im) in blocks {
                let (are, bre) = re.split_at_mut(half);
                let (aim, bim) = im.split_at_mut(half);
                butterfly_block(are, aim, bre, bim, wr, wi);
            }
            len <<= 1;
        }
    }
}

/// One block of butterflies: `a + w·b` into `a`, `a − w·b` into `b`.
#[inline(always)]
fn butterfly_block(
    are: &mut [f64],
    aim: &mut [f64],
    bre: &mut [f64],
    bim: &mut [f64],
    wr: &[f64],
    wi: &[f64],
) {
    let lanes = are
        .iter_mut()
        .zip(aim)
        .zip(bre.iter_mut().zip(bim))
        .zip(wr.iter().zip(wi));
    for (((ar, ai), (br, bi)), (&cr, &ci)) in lanes {
        let (tr, ti) = (*br * cr - *bi * ci, *br * ci + *bi * cr);
        (*br, *bi) = (*ar - tr, *ai - ti);
        (*ar, *ai) = (*ar + tr, *ai + ti);
    }
}

/// [`Rotations`] for subframes of 128, 256 and 512 samples.
fn rotations() -> &'static [Rotations; 3] {
    static ROTATIONS: OnceLock<[Rotations; 3]> = OnceLock::new();
    ROTATIONS.get_or_init(|| {
        [
            Rotations::new(128),
            Rotations::new(256),
            Rotations::new(512),
        ]
    })
}

/// `ff_sine_windows`: the rising half of a sine window of length `n`.
fn sine_window(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| ((i as f64 + 0.5) * std::f64::consts::PI / (2.0 * n as f64)).sin() as f32)
        .collect()
}

// The frame decoder.

#[derive(Clone)]
struct Channel {
    prev_block_len: usize,
    transmit_coefs: bool,
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    quant_step: i32,
    reuse_sf: bool,
    scale_factor_step: i32,
    max_scale_factor: i32,
    saved_scale_factors: [[i32; MAX_BANDS]; 2],
    scale_factor_idx: usize,
    /// Which of the two saved sets is in use for this subframe.
    scale_factors: usize,
    table_idx: usize,
    num_vec_coeffs: usize,
    coeffs: [f32; FRAME_SAMPLES],
    /// The frame's output, then half a frame of overlap for the next one.
    out: [f32; FRAME_SAMPLES + FRAME_SAMPLES / 2],
}

impl Channel {
    fn new() -> Self {
        Channel {
            prev_block_len: FRAME_SAMPLES,
            transmit_coefs: false,
            num_subframes: 0,
            subframe_len: [0; MAX_SUBFRAMES],
            cur_subframe: 0,
            decoded_samples: 0,
            quant_step: 0,
            reuse_sf: false,
            scale_factor_step: 1,
            max_scale_factor: 0,
            saved_scale_factors: [[0; MAX_BANDS]; 2],
            scale_factor_idx: 0,
            scale_factors: 0,
            table_idx: 0,
            num_vec_coeffs: 0,
            coeffs: [0.0; FRAME_SAMPLES],
            out: [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2],
        }
    }
}

/// Decodes the frames of one mono or stereo stream.
#[derive(Clone)]
pub struct Decoder {
    channels: usize,
    num_sfb: [usize; BLOCK_SIZES],
    sfb_offsets: [[usize; MAX_BANDS + 1]; BLOCK_SIZES],
    sf_offsets: [[[usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES],
    ch: [Channel; 2],
    // Per subframe.
    subframe_len: usize,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; 2],
    num_bands: usize,
    table_idx: usize,
    esc_len: u32,
    transmit_num_vec_coeffs: bool,
    transform: bool,
    transform_band: [bool; MAX_BANDS],
    parsed_all_subframes: bool,
    /// `VICTORY_SOUND_SSE`.
    sse: bool,
}

/// What the decoder needs from the stream format: the channel count and
/// the sample rate, which sets the scale factor band layout.
impl Decoder {
    pub fn new(channels: usize, sample_rate: u32) -> Decoder {
        let channels = channels.clamp(1, 2);
        let rate = match sample_rate {
            r if r > 44_100 => 48_000,
            r if r > 32_000 => 44_100,
            r if r > 24_000 => 32_000,
            _ => 24_000,
        };
        let mut sfb_offsets = [[0usize; MAX_BANDS + 1]; BLOCK_SIZES];
        let mut num_sfb = [0usize; BLOCK_SIZES];
        for i in 0..BLOCK_SIZES {
            let subframe_len = FRAME_SAMPLES >> i;
            let offsets = &mut sfb_offsets[i];
            let mut band = 1;
            for &freq in CRITICAL_FREQ.iter().take(MAX_BANDS - 1) {
                if offsets[band - 1] >= subframe_len {
                    break;
                }
                let offset = ((subframe_len * 2 * freq as usize) / rate + 2) & !3;
                if offset > offsets[band - 1] {
                    offsets[band] = offset;
                    band += 1;
                }
                if offset >= subframe_len {
                    break;
                }
            }
            offsets[band - 1] = subframe_len;
            num_sfb[i] = band - 1;
        }
        let mut sf_offsets = [[[0usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES];
        for i in 0..BLOCK_SIZES {
            for b in 0..num_sfb[i] {
                let offset = ((sfb_offsets[i][b] + sfb_offsets[i][b + 1] - 1) << i) >> 1;
                for x in 0..BLOCK_SIZES {
                    let mut v = 0;
                    while v + 1 < MAX_BANDS && (sfb_offsets[x][v + 1] << x) < offset {
                        v += 1;
                    }
                    sf_offsets[i][x][b] = v;
                }
            }
        }
        Decoder {
            channels,
            num_sfb,
            sfb_offsets,
            sf_offsets,
            ch: [Channel::new(), Channel::new()],
            subframe_len: FRAME_SAMPLES,
            channels_for_cur_subframe: 0,
            channel_indexes: [0, 1],
            num_bands: 0,
            table_idx: 0,
            esc_len: 0,
            transmit_num_vec_coeffs: false,
            transform: false,
            transform_band: [false; MAX_BANDS],
            parsed_all_subframes: false,
            sse: SSE.load(std::sync::atomic::Ordering::Relaxed),
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Forgets the overlap with earlier frames (a new stream or a seek).
    pub fn reset(&mut self) {
        self.ch = [Channel::new(), Channel::new()];
    }

    /// Decodes one frame (`frame.data`, `frame.bits`) and appends
    /// `FRAME_SAMPLES` interleaved samples per channel to `out`.
    pub fn decode(&mut self, data: &[u8], bits: usize, out: &mut Vec<i16>) -> Result<(), Error> {
        let mut b = Bits {
            data,
            pos: 0,
            // Past the data there are only zeros to read. A count beyond it
            // would never let a stereo tile header overread, and its loop
            // takes no subframe on zero bits, so it would spin for good.
            end: bits.min(data.len().saturating_mul(8)),
            quick: self.sse,
        };
        let len = b.read(LENGTH_BITS) as usize;
        let result = self.frame(&mut b, len);
        if result.is_err() {
            // Whatever the frame held is lost; keep the stream's timing.
            for c in 0..self.channels {
                self.ch[c].out = [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2];
            }
        }
        self.write_out(FRAME_SAMPLES, out);
        for c in 0..self.channels {
            self.ch[c].out.copy_within(FRAME_SAMPLES.., 0);
        }
        result
    }

    /// The overlap left after the last frame, then silence: half a frame of
    /// samples per channel.
    pub fn flush(&mut self, out: &mut Vec<i16>) {
        self.write_out(FRAME_SAMPLES / 2, out);
        self.reset();
    }

    /// Each channel's first `n` samples, interleaved, appended to `out`.
    fn write_out(&self, n: usize, out: &mut Vec<i16>) {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm64ec"))]
        if self.sse {
            let right = (self.channels > 1).then(|| &self.ch[1].out[..n]);
            return sse::append(&self.ch[0].out[..n], right, out);
        }
        for i in 0..n {
            for c in 0..self.channels {
                out.push(to_i16(self.ch[c].out[i]));
            }
        }
    }

    fn frame(&mut self, b: &mut Bits, len: usize) -> Result<(), Error> {
        self.tile_header(b)?;
        // Post-processing transform.
        if self.channels > 1 && b.bit() && b.bit() {
            b.read((self.channels * self.channels * 4) as u32);
        }
        // Dynamic range compression gain, unused.
        b.read(8);
        if b.bit() {
            // Trim at start and end, which only WMA Pro files apply.
            if b.bit() {
                b.read((FRAME_SAMPLES * 2).ilog2());
            }
            if b.bit() {
                b.read((FRAME_SAMPLES * 2).ilog2());
            }
        }
        self.parsed_all_subframes = false;
        for c in 0..self.channels {
            let ch = &mut self.ch[c];
            ch.decoded_samples = 0;
            ch.cur_subframe = 0;
            ch.reuse_sf = false;
        }
        while !self.parsed_all_subframes {
            self.subframe(b)?;
        }
        // FFmpeg flags `len != consumed + 2` but keeps the samples; so do we.
        if b.overread() || b.consumed() > len {
            return Err(Error("frame overread"));
        }
        Ok(())
    }

    fn subframe_length(&self, b: &mut Bits, offset: usize) -> Result<usize, Error> {
        if offset == FRAME_SAMPLES - MIN_SUBFRAME {
            return Ok(MIN_SUBFRAME);
        }
        // Four subframe sizes: a 1-bit "not maximal", then 1 bit of shift.
        let shift = if b.bit() { 1 + b.read(1) } else { 0 };
        let len = FRAME_SAMPLES >> shift;
        if len < MIN_SUBFRAME {
            return Err(Error("subframe length"));
        }
        Ok(len)
    }

    fn tile_header(&mut self, b: &mut Bits) -> Result<(), Error> {
        let mut num_samples = [0usize; 2];
        let mut contains = [false; 2];
        let mut channels_for_cur_subframe = self.channels;
        let mut min_channel_len = 0;
        for c in 0..self.channels {
            self.ch[c].num_subframes = 0;
        }
        let fixed = b.bit();
        loop {
            for c in 0..self.channels {
                contains[c] = num_samples[c] == min_channel_len
                    && (fixed
                        || channels_for_cur_subframe == 1
                        || min_channel_len == FRAME_SAMPLES - MIN_SUBFRAME
                        || b.bit());
            }
            let subframe_len = self.subframe_length(b, min_channel_len)?;
            min_channel_len += subframe_len;
            for c in 0..self.channels {
                let ch = &mut self.ch[c];
                if contains[c] {
                    if ch.num_subframes >= MAX_SUBFRAMES {
                        return Err(Error("too many subframes"));
                    }
                    ch.subframe_len[ch.num_subframes] = subframe_len;
                    num_samples[c] += subframe_len;
                    ch.num_subframes += 1;
                    if num_samples[c] > FRAME_SAMPLES {
                        return Err(Error("channel longer than a frame"));
                    }
                } else if num_samples[c] <= min_channel_len {
                    if num_samples[c] < min_channel_len {
                        channels_for_cur_subframe = 0;
                        min_channel_len = num_samples[c];
                    }
                    channels_for_cur_subframe += 1;
                }
            }
            if min_channel_len >= FRAME_SAMPLES || b.overread() {
                break;
            }
        }
        if b.overread() {
            return Err(Error("tile header"));
        }
        Ok(())
    }

    fn channel_transform(&mut self, b: &mut Bits) -> Result<(), Error> {
        self.transform = false;
        if self.channels == 1 {
            return Ok(());
        }
        if b.bit() {
            return Err(Error("channel transform bit"));
        }
        // One group holding every channel of the subframe.
        if self.channels_for_cur_subframe == 2 {
            if b.bit() {
                if b.bit() {
                    return Err(Error("channel transform type"));
                }
            } else {
                self.transform = true;
            }
        }
        if self.transform {
            if !b.bit() {
                for i in 0..self.num_bands {
                    self.transform_band[i] = b.bit();
                }
            } else {
                self.transform_band = [true; MAX_BANDS];
            }
        }
        Ok(())
    }

    fn coefficients(&mut self, b: &mut Bits, c: usize) -> Result<(), Error> {
        let codes = codes();
        let table = b.bit() as usize;
        let (run, level): (&[u16], &[f32]) = if table == 1 {
            (&COEF1_RUN, &COEF1_LEVEL)
        } else {
            (&COEF0_RUN, &COEF0_LEVEL)
        };
        let subframe_len = self.subframe_len;
        let ch = &mut self.ch[c];
        let mut rl_mode = false;
        let mut cur = 0;
        let mut num_zeros = 0;
        while (self.transmit_num_vec_coeffs || !rl_mode) && cur + 3 < ch.num_vec_coeffs {
            let mut vals = [0u32; 4];
            let idx = codes.vec4.read(b);
            if idx < 0 {
                for i in (0..4).step_by(2) {
                    let idx = codes.vec2.read(b);
                    if idx < 0 {
                        for v in &mut vals[i..i + 2] {
                            let mut x = codes.vec1.read(b) as u32;
                            if x as usize == VEC1.len() - 1 {
                                x += large_value(b);
                            }
                            *v = x;
                        }
                    } else {
                        vals[i] = (idx >> 4) as u32;
                        vals[i + 1] = (idx & 0xf) as u32;
                    }
                }
            } else {
                vals = [
                    (idx >> 12) as u32,
                    ((idx >> 8) & 0xf) as u32,
                    ((idx >> 4) & 0xf) as u32,
                    (idx & 0xf) as u32,
                ];
            }
            for v in vals {
                if v != 0 {
                    let negative = !b.bit();
                    ch.coeffs[cur] = if negative { -(v as f32) } else { v as f32 };
                    num_zeros = 0;
                } else {
                    ch.coeffs[cur] = 0.0;
                    num_zeros += 1;
                    rl_mode |= num_zeros > subframe_len >> 8;
                }
                cur += 1;
            }
            if b.overread() {
                return Err(Error("vector coefficients"));
            }
        }
        if cur < subframe_len {
            ch.coeffs[cur..subframe_len].fill(0.0);
            // `ff_wma_run_level_decode`, version 1.
            let mask = subframe_len - 1;
            let mut offset = cur;
            while offset < subframe_len {
                let code = codes.coef[table].read(b);
                if code > 1 {
                    offset += run[code as usize] as usize;
                    let negative = !b.bit();
                    let v = level[code as usize];
                    ch.coeffs[offset & mask] = if negative { -v } else { v };
                } else if code == 1 {
                    break;
                } else {
                    let value = large_value(b) as i32;
                    if b.bit() {
                        if b.bit() {
                            if b.bit() {
                                // A broken escape ends the channel's
                                // coefficients, as in FFmpeg.
                                break;
                            }
                            offset += b.read(self.esc_len) as usize + 4;
                        } else {
                            offset += b.read(2) as usize + 1;
                        }
                    }
                    let negative = !b.bit();
                    ch.coeffs[offset & mask] = if negative { -value } else { value } as f32;
                }
                if b.overread() {
                    return Err(Error("run level coefficients"));
                }
                offset += 1;
            }
        }
        Ok(())
    }

    fn scale_factors(&mut self, b: &mut Bits) -> Result<(), Error> {
        let codes = codes();
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let sf_offsets = self.sf_offsets[self.table_idx][self.ch[c].table_idx];
            let ch = &mut self.ch[c];
            let target = 1 - ch.scale_factor_idx;
            ch.scale_factors = target;
            if ch.reuse_sf {
                let from = ch.saved_scale_factors[ch.scale_factor_idx];
                for (sf, &offset) in ch.saved_scale_factors[target]
                    .iter_mut()
                    .zip(&sf_offsets)
                    .take(self.num_bands)
                {
                    *sf = from[offset];
                }
            }
            if ch.cur_subframe == 0 || b.bit() {
                if !ch.reuse_sf {
                    ch.scale_factor_step = b.read(2) as i32 + 1;
                    let mut val = 45 / ch.scale_factor_step;
                    for band in 0..self.num_bands {
                        val += codes.scale.read(b);
                        ch.saved_scale_factors[target][band] = val;
                    }
                } else {
                    let mut band = 0;
                    while band < self.num_bands {
                        let idx = codes.scale_rl.read(b);
                        let (skip, val, negative) = match idx {
                            0 => {
                                let code = b.read(14);
                                ((code & 0x3f) >> 1, (code >> 6) as i32, code & 1 == 0)
                            }
                            1 => break,
                            _ => (
                                SCALE_RL_RUN[idx as usize] as u32,
                                SCALE_RL_LEVEL[idx as usize] as i32,
                                !b.bit(),
                            ),
                        };
                        band += skip as usize;
                        if band >= self.num_bands {
                            return Err(Error("scale factor run"));
                        }
                        ch.saved_scale_factors[target][band] += if negative { -val } else { val };
                        band += 1;
                    }
                }
                ch.scale_factor_idx = target;
                ch.table_idx = self.table_idx;
                ch.reuse_sf = true;
            }
            let sf = &ch.saved_scale_factors[ch.scale_factors][..self.num_bands];
            ch.max_scale_factor = sf.iter().copied().max().unwrap_or(0);
        }
        Ok(())
    }

    fn subframe(&mut self, b: &mut Bits) -> Result<(), Error> {
        let mut offset = FRAME_SAMPLES;
        let mut subframe_len = FRAME_SAMPLES;
        let mut total_samples = FRAME_SAMPLES * self.channels;
        for c in 0..self.channels {
            let ch = &self.ch[c];
            if offset > ch.decoded_samples {
                offset = ch.decoded_samples;
                subframe_len = ch.subframe_len[ch.cur_subframe.min(MAX_SUBFRAMES - 1)];
            }
        }
        self.channels_for_cur_subframe = 0;
        for c in 0..self.channels {
            let ch = &mut self.ch[c];
            total_samples -= ch.decoded_samples;
            if offset == ch.decoded_samples
                && ch.cur_subframe < ch.num_subframes
                && subframe_len == ch.subframe_len[ch.cur_subframe]
            {
                total_samples -= subframe_len;
                ch.decoded_samples += subframe_len;
                self.channel_indexes[self.channels_for_cur_subframe] = c;
                self.channels_for_cur_subframe += 1;
            }
        }
        if self.channels_for_cur_subframe == 0 {
            return Err(Error("no channel in subframe"));
        }
        if total_samples == 0 {
            self.parsed_all_subframes = true;
        }
        self.table_idx = (FRAME_SAMPLES / subframe_len).max(1).ilog2() as usize;
        self.num_bands = self.num_sfb[self.table_idx];
        self.subframe_len = subframe_len;
        self.esc_len = (subframe_len - 1).max(1).ilog2() + 1;

        // Extended header: fill bits.
        if b.bit() {
            let mut fill = b.read(2) as usize;
            if fill == 0 {
                let len = b.read(4);
                fill = b.read(len) as usize + 1;
            }
            b.pos += fill;
        }
        if b.bit() {
            return Err(Error("reserved bit"));
        }
        self.channel_transform(b)?;

        let mut transmit_coeffs = false;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            self.ch[c].transmit_coefs = b.bit();
            transmit_coeffs |= self.ch[c].transmit_coefs;
        }
        if transmit_coeffs {
            self.transmit_num_vec_coeffs = b.bit();
            if self.transmit_num_vec_coeffs {
                let num_bits = subframe_len.div_ceil(4).max(1).ilog2() + 1;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    let n = (b.read(num_bits) << 2) as usize;
                    if n > subframe_len {
                        return Err(Error("vector coefficient count"));
                    }
                    self.ch[c].num_vec_coeffs = n;
                }
            } else {
                for i in 0..self.channels_for_cur_subframe {
                    self.ch[self.channel_indexes[i]].num_vec_coeffs = subframe_len;
                }
            }
            // Quantisation step (16-bit samples: 90 * 16 >> 4).
            let mut quant_step = 90;
            let step = b.signed(6);
            quant_step += step;
            if step == -32 || step == 31 {
                let more = step_extension(b);
                quant_step += if step == -32 { -more } else { more };
            }
            if self.channels_for_cur_subframe == 1 {
                self.ch[self.channel_indexes[0]].quant_step = quant_step;
            } else {
                let modifier_len = b.read(3);
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    self.ch[c].quant_step = quant_step;
                    if b.bit() {
                        self.ch[c].quant_step += if modifier_len > 0 {
                            b.read(modifier_len) as i32 + 1
                        } else {
                            1
                        };
                    }
                }
            }
            self.scale_factors(b)?;
        }

        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            if self.ch[c].transmit_coefs && b.pos < b.end {
                self.coefficients(b, c)?;
            } else {
                self.ch[c].coeffs[..subframe_len].fill(0.0);
            }
        }

        // Where this subframe's samples go in the channel output.
        let at = offset + FRAME_SAMPLES / 2;
        if transmit_coeffs {
            self.inverse_channel_transform();
            // Output in [-1, 1] for 16-bit streams.
            let scale = 2.0 / subframe_len as f32 / 32768.0;
            let sfb = self.sfb_offsets[self.table_idx];
            let mut tmp = [0f32; FRAME_SAMPLES];
            for i in 0..self.channels_for_cur_subframe {
                let ch = &mut self.ch[self.channel_indexes[i]];
                let sf = ch.saved_scale_factors[ch.scale_factors];
                for band in 0..self.num_bands {
                    let end = sfb[band + 1].min(subframe_len);
                    let exp =
                        ch.quant_step - (ch.max_scale_factor - sf[band]) * ch.scale_factor_step;
                    let quant = if self.sse {
                        quant_tabled(exp)
                    } else {
                        f32::from_bits(either(|| quant_computed(exp).to_bits(), || quant_tabled(exp).to_bits()))
                    };
                    for (t, &c) in tmp[sfb[band]..end]
                        .iter_mut()
                        .zip(&ch.coeffs[sfb[band]..end])
                    {
                        *t = c * quant;
                    }
                }
                let imdct = if self.sse { imdct_half_quick } else { imdct_half };
                imdct(
                    &tmp[..subframe_len],
                    &mut ch.out[at..at + subframe_len],
                    scale,
                );
            }
        } else {
            for i in 0..self.channels_for_cur_subframe {
                self.ch[self.channel_indexes[i]].out[at..at + subframe_len].fill(0.0);
            }
        }

        // Window and overlap-add with the previous block.
        for i in 0..self.channels_for_cur_subframe {
            let ch = &mut self.ch[self.channel_indexes[i]];
            let mut winlen = ch.prev_block_len;
            let mut start = at - winlen / 2;
            if subframe_len < winlen {
                start += (winlen - subframe_len) / 2;
                winlen = subframe_len;
            }
            let overlap = if self.sse { window_overlap_quick } else { window_overlap };
            overlap(
                &mut ch.out[start..start + winlen],
                &windows()[winlen.max(1).ilog2() as usize - 7],
            );
            ch.prev_block_len = subframe_len;
        }

        for i in 0..self.channels_for_cur_subframe {
            let ch = &mut self.ch[self.channel_indexes[i]];
            if ch.cur_subframe >= ch.num_subframes {
                return Err(Error("subframe overrun"));
            }
            ch.cur_subframe += 1;
        }
        if b.overread() {
            return Err(Error("subframe overread"));
        }
        Ok(())
    }

    fn inverse_channel_transform(&mut self) {
        if !self.transform || self.channels_for_cur_subframe != 2 {
            return;
        }
        let sfb = self.sfb_offsets[self.table_idx];
        let [a, b] = &mut self.ch;
        for band in 0..self.num_bands {
            let range = sfb[band]..sfb[band + 1].min(self.subframe_len);
            if self.transform_band[band] {
                for y in range {
                    let (l, r) = (a.coeffs[y], b.coeffs[y]);
                    (a.coeffs[y], b.coeffs[y]) = (l - r, l + r);
                }
            } else {
                for y in range {
                    a.coeffs[y] *= 181.0 / 128.0;
                    b.coeffs[y] *= 181.0 / 128.0;
                }
            }
        }
    }
}

/// Sine windows for blocks of 128, 256 and 512 samples.
fn windows() -> &'static [Vec<f32>; 3] {
    static WINDOWS: OnceLock<[Vec<f32>; 3]> = OnceLock::new();
    WINDOWS.get_or_init(|| [sine_window(128), sine_window(256), sine_window(512)])
}

/// FFmpeg's `vector_fmul_window` in place: the first half of `block` holds
/// the previous block's tail, the second half the current block's head.
fn window_overlap(block: &mut [f32], window: &[f32]) {
    let len = block.len() / 2;
    for k in 0..len {
        let (i, j) = (k, 2 * len - 1 - k);
        let (s0, s1) = (block[i], block[2 * len - 1 - k]);
        let (wi, wj) = (window[i], window[j]);
        block[i] = s0 * wj - s1 * wi;
        block[j] = s0 * wi + s1 * wj;
    }
}

/// A band's quantisation step for exponent `exp` (twentieths of a decade).
fn quant_computed(exp: i32) -> f32 {
    10f32.powf(exp as f32 / 20.0)
}

/// [`quant_computed`], kept by exponent from -256 to 255 once computed (the
/// same call; no step's bits are 0, which marks a place not filled yet).
fn quant_tabled(exp: i32) -> f32 {
    static STEPS: [std::sync::atomic::AtomicU32; 512] = [const { std::sync::atomic::AtomicU32::new(0) }; 512];
    let Some(step) = usize::try_from(i64::from(exp) + 256).ok().and_then(|i| STEPS.get(i)) else {
        return quant_computed(exp);
    };
    match step.load(std::sync::atomic::Ordering::Relaxed) {
        0 => {
            let made = quant_computed(exp);
            step.store(made.to_bits(), std::sync::atomic::Ordering::Relaxed);
            made
        }
        bits => f32::from_bits(bits),
    }
}

fn to_i16(v: f32) -> i16 {
    either(|| to_i16_rounded(v), || to_i16_plain(v))
}

fn to_i16_rounded(v: f32) -> i16 {
    (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

/// [`to_i16_rounded`] without the C library's `roundf`: clamped first
/// (whole numbers both ends, so the rounding stays inside), then rounded
/// half away from zero by the fraction left after truncation, which is
/// exact for a number of this size. A NaN gives 0 both ways.
fn to_i16_plain(v: f32) -> i16 {
    let x = (v * 32768.0).clamp(-32768.0, 32767.0);
    let t = x as i32;
    let d = x - t as f32;
    (if d >= 0.5 {
        t + 1
    } else if d <= -0.5 {
        t - 1
    } else {
        t
    }) as i16
}

/// What follows a quantisation step at the end of its range: numbers of 5
/// bits, summed, up to and with the first that is not 31, or the packet's last
/// 5 bits. (As WinMac #278, baba739, GPL-3.0: the last 5 were left unread, and
/// the sum ended by the packet counted its last number twice.)
fn step_extension(b: &mut Bits) -> i32 {
    let mut sum = 0;
    while b.pos + 5 <= b.end {
        let more = b.read(5) as i32;
        sum += more;
        if more != 31 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    thread_local! {
        /// `VICTORY_XMA_FAST` for this thread's decoding, in place of the process's.
        pub(super) static FAST: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    }

    /// `VICTORY_XMA_FAST`: a sample is rounded the same without `roundf`:
    /// every 65537th f32 of all, the halves around every 16-bit step, the ends
    /// and what is not a number.
    #[test]
    fn samples_round_the_same_without_roundf() {
        let same = |v: f32| assert_eq!(to_i16_plain(v), to_i16_rounded(v), "{v:e} ({:#010x})", v.to_bits());
        for bits in (0..=u32::MAX).step_by(65537) {
            same(f32::from_bits(bits));
        }
        for k in -140_000i32..=140_000 {
            // Quarters of a step: ..., -0.75, -0.5, -0.25, 0, 0.25, 0.5, ...
            let v = k as f32 / 4.0 / 32768.0;
            for near in [v, f32::from_bits(v.to_bits().wrapping_add(1)), f32::from_bits(v.to_bits().wrapping_sub(1))] {
                same(near);
            }
        }
        for v in [0.0, -0.0, 0.5 / 32768.0, -0.5 / 32768.0, 1.0, -1.0, 2.0, -2.0, f32::MAX, f32::MIN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::MIN_POSITIVE] {
            same(v);
        }
        assert_eq!((to_i16_plain(0.5 / 32768.0), to_i16_plain(-0.5 / 32768.0), to_i16_plain(1.5 / 32768.0), to_i16_plain(-1.5 / 32768.0)), (1, -1, 2, -2));
        assert_eq!((to_i16_plain(1.0), to_i16_plain(-1.0), to_i16_plain(32766.5 / 32768.0), to_i16_plain(-32767.5 / 32768.0)), (32767, -32768, 32767, -32768));
    }

    /// `VICTORY_XMA_FAST`: every code table gives the same length and symbol
    /// by its first-bits table as by search, at each code's first and last
    /// word and beside them, and at words of noise; and a quantisation step
    /// from the table has the computed one's bits, in the table and outside.
    #[test]
    fn codes_and_steps_are_the_same_from_their_tables() {
        let c = codes();
        let mut noise = Noise(0x2545_f491_4f6c_dd1d);
        for (name, vlc) in [("scale", &c.scale), ("scale_rl", &c.scale_rl), ("coef0", &c.coef[0]), ("coef1", &c.coef[1]), ("vec4", &c.vec4), ("vec2", &c.vec2), ("vec1", &c.vec1)] {
            let mut words: Vec<u32> = vec![0, u32::MAX];
            for &(code, len, _) in &vlc.codes {
                let last = code.wrapping_add((1u64 << (32 - len)) as u32).wrapping_sub(1);
                words.extend([code, code.wrapping_sub(1), code.wrapping_add(1), last, last.wrapping_add(1)]);
            }
            words.extend((0..4096).map(|_| noise.next() as u32));
            for v in words {
                assert_eq!(vlc.tabled(v), vlc.searched(v), "{name}: {v:#010x}");
            }
            assert!(vlc.first.iter().any(|&(len, _)| len != 0), "{name}: no code in the table");
        }
        for exp in -400..=400 {
            for _ in 0..2 {
                assert_eq!(quant_tabled(exp).to_bits(), quant_computed(exp).to_bits(), "{exp}");
            }
        }
    }

    /// `VICTORY_XMA_FAST=1` and `=check` decode the noise streams of
    /// [`noise_frames_decode_to_a_frame_of_samples`] to the same samples and
    /// results as without the switch, and `check` counts no difference.
    #[test]
    fn the_fast_ways_decode_the_same_samples() {
        let decoded = |mode: u8| {
            FAST.with(|f| f.set(Some(mode)));
            let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
            let (mut all, mut results) = (Vec::new(), Vec::new());
            for channels in [1, 2] {
                for rate in [24_000, 32_000, 44_100, 48_000] {
                    let mut decoder = Decoder::new(channels, rate);
                    for round in 0..96 {
                        // (Denser streams than the test above: more of them decode some way in.)
                        let data = noise.bytes(64 + round * 89 % 4096, [0, 0, 1, 2][round % 4]);
                        let bits = match round % 2 {
                            0 => data.len() * 8,
                            _ => noise.below(data.len() * 8 + 1),
                        };
                        results.push(decoder.decode(&data, bits, &mut all).is_ok());
                        if round % 16 == 15 {
                            decoder.reset();
                        }
                    }
                    decoder.flush(&mut all);
                }
            }
            FAST.with(|f| f.set(None));
            (all, results)
        };
        let differed = fast_differences();
        let (plain, fast, checked) = (decoded(FAST_OFF), decoded(FAST_ON), decoded(FAST_CHECK));
        assert!(plain.0.iter().any(|&s| s != 0), "the streams decode to silence alone");
        assert!(plain == fast, "VICTORY_XMA_FAST=1 decodes other samples");
        assert!(plain == checked, "VICTORY_XMA_FAST=check decodes other samples");
        assert_eq!(fast_differences(), differed, "check counted a difference");
    }
    use super::*;

    /// `VICTORY_SOUND_SSE`: a word of the stream is the same read at once, at every bit and past the end.
    #[test]
    fn a_word_is_the_same_read_at_once() {
        let data = Noise(0x9e37_79b9_7f4a_7c15).bytes(40, 0);
        for pos in 0..45 * 8 {
            let of = |quick| Bits { data: &data, pos, end: 320, quick }.peek32();
            assert_eq!(of(true), of(false), "bit {pos}");
        }
    }

    /// `VICTORY_SOUND_SSE`: each step gives the scalar one's bits.
    #[test]
    fn the_quick_steps_give_the_same_bits() {
        let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        for n in [128usize, 256, 512] {
            for seed in 0..40 {
                let mut input = noise(n, seed);
                if seed % 4 == 3 {
                    // Mostly nothing, as in a stream: the signs of zeros too.
                    input.iter_mut().enumerate().filter(|(i, _)| i % 7 != 0).for_each(|(i, v)| *v = if i % 2 == 0 { 0.0 } else { -0.0 });
                }
                let (mut a, mut b) = (vec![0f32; n], vec![0f32; n]);
                imdct_half(&input, &mut a, 2.0 / n as f32 / 32768.0);
                imdct_half_quick(&input, &mut b, 2.0 / n as f32 / 32768.0);
                assert_eq!(bits(&a), bits(&b), "transform of {n}, {seed}");
                let window = &windows()[n.ilog2() as usize - 7];
                let (mut a, mut b) = (input.clone(), input);
                window_overlap(&mut a, window);
                window_overlap_quick(&mut b, window);
                assert_eq!(bits(&a), bits(&b), "window of {n}, {seed}");
            }
        }
    }

    /// `VICTORY_SOUND_SSE`: the 16-bit samples, around every step's half and at the ends, one channel and two.
    #[test]
    fn the_quick_samples_are_the_same() {
        let mut values: Vec<f32> = (-131_200i32..=131_200).map(|k| k as f32 / 4.0 / 32768.0).collect();
        values.extend([0.0, -0.0, 1.0, -1.0, 2.0, -2.0, f32::MAX, f32::MIN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, -f32::NAN]);
        values.extend((0..=u32::MAX).step_by(65_537).map(f32::from_bits));
        for channels in [1, 2] {
            for piece in values.chunks(FRAME_SAMPLES) {
                let mut decoder = Decoder::new(channels, 48_000);
                for (c, ch) in decoder.ch.iter_mut().enumerate() {
                    for (i, v) in piece.iter().enumerate() {
                        ch.out[(i + 3 * c) % FRAME_SAMPLES] = *v;
                    }
                }
                let of = |sse| {
                    let (mut out, mut decoder) = (vec![7i16], decoder.clone());
                    decoder.sse = sse && cfg!(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm64ec"));
                    decoder.write_out(FRAME_SAMPLES, &mut out);
                    decoder.write_out(FRAME_SAMPLES / 2 - 3, &mut out);
                    out
                };
                assert!(of(true) == of(false), "{channels} channels from {}", piece[0]);
            }
        }
    }

    /// Whole streams of noise, with `VICTORY_SOUND_SSE` and without: the samples, what is left for the next frame, the
    /// results. Then the time of each (`--ignored --nocapture` prints it over more rounds).
    fn noise_both_ways(rounds: usize) -> [std::time::Duration; 2] {
        let mut took = [std::time::Duration::ZERO; 2];
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        let mut heard = false;
        for channels in [1, 2] {
            for rate in [24_000, 32_000, 44_100, 48_000] {
                let mut decoders = [false, true].map(|sse| {
                    let mut d = Decoder::new(channels, rate);
                    d.sse = sse && cfg!(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm64ec"));
                    d
                });
                for round in 0..rounds {
                    let data = noise.bytes(64 + round * 89 % 4096, [0, 0, 1, 2][round % 4]);
                    let bits = if round % 2 == 0 { data.len() * 8 } else { noise.below(data.len() * 8 + 1) };
                    let mut got = [Vec::new(), Vec::new()];
                    let mut good = [false; 2];
                    for way in [round % 2, 1 - round % 2] {
                        let began = std::time::Instant::now();
                        good[way] = decoders[way].decode(&data, bits, &mut got[way]).is_ok();
                        took[way] += began.elapsed();
                    }
                    let [a, b] = &decoders;
                    let left = |d: &Decoder| d.ch.iter().flat_map(|c| c.out.map(f32::to_bits)).collect::<Vec<_>>();
                    assert!(got[0] == got[1] && good[0] == good[1] && left(a) == left(b), "{channels} channels, {rate} Hz, round {round}");
                    heard |= got[0].iter().any(|&s| s != 0);
                    if round % 16 == 15 {
                        decoders.iter_mut().for_each(Decoder::reset);
                    }
                }
            }
        }
        assert!(heard, "the streams decode to silence alone");
        took
    }

    #[test]
    fn noise_decodes_the_same_with_sse() {
        noise_both_ways(192);
    }

    /// `cargo test --release -p victory-formats sound_sse_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn sound_sse_throughput() {
        // As the game has it: `VICTORY_XMA_FAST=1` on the way without.
        FAST.with(|f| f.set(Some(FAST_ON)));
        noise_both_ways(100);
        for _ in 0..5 {
            let [old, new] = noise_both_ways(2_000).map(|t| t.as_secs_f64() * 1e3);
            println!("XMA of noise: {old:.1} ms before, {new:.1} ms with VICTORY_SOUND_SSE ({:.2} times as fast)", old / new);
        }
        FAST.with(|f| f.set(None));
    }

    /// What a whole frame's arithmetic takes, part by part, a microsecond each: streams of noise mostly end early in their
    /// frames, so the time above is of reading more than of this. A frame a second of one channel is one of each part.
    #[test]
    #[ignore = "benchmark"]
    fn sound_sse_throughput_by_part() {
        use std::hint::black_box;
        const ROUNDS: usize = 20_000;
        FAST.with(|f| f.set(Some(FAST_ON)));
        let time = |work: &mut dyn FnMut()| {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let began = std::time::Instant::now();
                (0..ROUNDS).for_each(|_| work());
                best = best.min(began.elapsed().as_secs_f64() * 1e6 / ROUNDS as f64);
            }
            best
        };
        let say = |what: &str, old: f64, new: f64| println!("XMA {what}: {old:.2} us before, {new:.2} us with VICTORY_SOUND_SSE ({:.2} times as fast)", old / new);
        for n in [512usize, 256, 128] {
            let input = noise(n, 1);
            let of = |imdct: fn(&[f32], &mut [f32], f32)| {
                let mut out = vec![0f32; n];
                time(&mut || {
                    imdct(black_box(&input), &mut out, 2.0 / n as f32 / 32768.0);
                    black_box(&mut out);
                })
            };
            say(&format!("transform of {n}"), of(imdct_half), of(imdct_half_quick));
        }
        let of = |overlap: fn(&mut [f32], &[f32])| {
            let mut block = noise(512, 2);
            let window = &windows()[2];
            // (Turned back now and then: the window alone would make the numbers ever smaller.)
            let kept = block.clone();
            time(&mut || {
                block.copy_from_slice(&kept);
                overlap(black_box(&mut block), window);
                black_box(&mut block);
            })
        };
        say("window of 512", of(window_overlap), of(window_overlap_quick));
        for channels in [1, 2] {
            let of = |sse: bool| {
                let mut decoder = Decoder::new(channels, 48_000);
                decoder.sse = sse;
                for (c, ch) in decoder.ch.iter_mut().enumerate() {
                    ch.out[..FRAME_SAMPLES].copy_from_slice(&noise(FRAME_SAMPLES, 3 + c as u64));
                }
                let mut out = Vec::new();
                time(&mut || {
                    out.clear();
                    black_box(&decoder).write_out(FRAME_SAMPLES, &mut out);
                    black_box(&mut out);
                })
            };
            say(&format!("samples of a frame, {channels} channels"), of(false), of(true));
        }
        let data = Noise(0x9e37_79b9_7f4a_7c15).bytes(4_096, 0);
        let of = |quick: bool| {
            time(&mut || {
                let mut bits = Bits { data: black_box(&data), pos: 0, end: data.len() * 8, quick };
                let mut sum = 0i32;
                for _ in 0..128 {
                    sum = sum.wrapping_add(codes().vec4.read(&mut bits));
                }
                black_box(sum);
            })
        };
        say("128 codes", of(false), of(true));
        FAST.with(|f| f.set(None));
    }

    /// A step's extension that ends with the packet, one that the packet
    /// cuts off, and none.
    #[test]
    fn a_steps_extension_reads_to_the_packets_last_bit() {
        for (numbers, end, sum, read) in [
            (&[31u32, 31, 4][..], 15, 66, 15), // its last number is the packet's last
            (&[31, 31, 4], 40, 66, 15),
            (&[7, 31], 40, 7, 5),
            (&[31, 31], 10, 62, 10), // cut off: what was read, once
            (&[31, 31], 9, 31, 5),   // 4 bits are no number
            (&[], 4, 0, 0),
        ] {
            let mut data = [0u8; 8];
            for (i, &n) in numbers.iter().enumerate() {
                put_bits(&mut data, 5 * i, 5, n);
            }
            let mut b = Bits { data: &data, pos: 0, end, quick: false };
            assert_eq!((step_extension(&mut b), b.pos), (sum, read), "{numbers:?} in {end} bits");
        }
    }

    /// Writes `value` as `n` bits, MSB first, at bit `pos`.
    fn put_bits(data: &mut [u8], pos: usize, n: u32, value: u32) {
        for i in 0..n as usize {
            if value >> (n as usize - 1 - i) & 1 == 1 {
                data[(pos + i) / 8] |= 1 << (7 - (pos + i) % 8);
            }
        }
    }

    /// [`put_bits`] over what is there already, such as noise, which it only adds to.
    fn write_bits(data: &mut [u8], pos: usize, n: u32, value: u32) {
        (pos..pos + n as usize).for_each(|at| data[at / 8] &= !(1 << (7 - at % 8)));
        put_bits(data, pos, n, value);
    }

    /// A damaged packet whose first frame says it is 0 bits long: finding
    /// the frame after a later one must give up, not walk in place forever
    /// (found by random-input testing).
    #[test]
    fn a_zero_length_frame_before_the_start_ends_the_search() {
        let mut data = vec![0u8; PACKET_BYTES];
        // Two frames, the first at payload bit 0; its 15-bit length stays 0.
        put_bits(&mut data, 0, 32, 2 << 26);
        let start = HEADER_BITS + 100;
        put_bits(&mut data, start, LENGTH_BITS, 200);
        let frame = read_frame(&data, start).expect("the frame at `start` is well formed");
        assert_eq!(frame.bits, 200);
        assert_eq!(frame.next, None);
    }

    /// A frame that crosses a packet where no frame begins (a full
    /// continuation) and ends in another such packet, followed by padding: the
    /// next frame is the first one of the next packet that has frames, not the
    /// padding the frame ended in.
    #[test]
    fn the_frame_after_continuation_packets_starts_in_the_next_packet_with_frames() {
        let mut data = vec![0u8; 4 * PACKET_BYTES];
        let header = |frames: u32, first: u32| (frames << 26) | (first << 11);
        put_bits(&mut data, 0, 32, header(2, 0));
        // Packet 1 is all of one frame; packet 2 holds only its last 64 bits.
        put_bits(&mut data, PACKET_BITS, 32, header(0, 0x7fff));
        put_bits(&mut data, 2 * PACKET_BITS, 32, header(0, 64));
        put_bits(&mut data, 3 * PACKET_BITS, 32, header(1, 0));
        // A first frame of 16000 bits, then one from the end of its payload
        // through packets 1 and 2.
        let second = HEADER_BITS + 16000;
        put_bits(&mut data, HEADER_BITS, LENGTH_BITS, 16000);
        let tail = PACKET_BITS - second;
        let bits = tail + (PACKET_BITS - HEADER_BITS) + 64;
        put_bits(&mut data, second, LENGTH_BITS, bits as u32);
        put_bits(&mut data, 3 * PACKET_BITS + HEADER_BITS, LENGTH_BITS, 100);
        let first = read_frame(&data, HEADER_BITS).unwrap();
        assert_eq!(first.next, Some(second));
        let frame = read_frame(&data, second).unwrap();
        assert_eq!(frame.bits, bits);
        assert_eq!(frame.next, Some(3 * PACKET_BITS + HEADER_BITS));
        assert_eq!(read_frame(&data, 3 * PACKET_BITS + HEADER_BITS).unwrap().next, None);
    }

    /// The direct sum `imdct_half` stands for (FFmpeg's naive inverse MDCT:
    /// the standard formula, negated).
    fn imdct_reference(input: &[f32]) -> Vec<f32> {
        let n = input.len();
        (0..n)
            .map(|j| {
                let t = (j + n / 2) as f64 + 0.5 + n as f64 / 2.0;
                -(input
                    .iter()
                    .enumerate()
                    .map(|(k, &x)| {
                        x as f64 * (std::f64::consts::PI / n as f64 * t * (k as f64 + 0.5)).cos()
                    })
                    .sum::<f64>() as f32)
            })
            .collect()
    }

    #[test]
    fn fast_imdct_matches_the_direct_sum() {
        for n in [128usize, 256, 512] {
            let input: Vec<f32> = (0..n).map(|i| ((i * 7919) % 97) as f32 - 48.0).collect();
            let mut fast = vec![0f32; n];
            imdct_half(&input, &mut fast, 1.0);
            let reference = imdct_reference(&input);
            for (a, b) in fast.iter().zip(&reference) {
                assert!((a - b).abs() < 1e-2 * (1.0 + b.abs()), "n {n}: {a} vs {b}");
            }
        }
    }

    /// The transform as it was before [`Rotations`]: every rotation worked
    /// out again on each call, the FFT on two fresh buffers.
    fn imdct_half_untabled(input: &[f32], out: &mut [f32], scale: f32) {
        let n = input.len();
        let m = n / 2;
        let mut re = vec![0f64; m];
        let mut im = vec![0f64; m];
        for k in 0..m {
            let (a, b) = (input[2 * k] as f64, input[n - 1 - 2 * k] as f64);
            let (s, c) = (-std::f64::consts::PI * k as f64 / n as f64).sin_cos();
            (re[k], im[k]) = (a * c - b * s, a * s + b * c);
        }
        let mut j = 0;
        for i in 1..m {
            let mut bit = m >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= m {
            let (ws, wc) = (-2.0 * std::f64::consts::PI / len as f64).sin_cos();
            for start in (0..m).step_by(len) {
                let (mut cr, mut ci) = (1.0, 0.0);
                for k in 0..len / 2 {
                    let (a, b) = (start + k, start + k + len / 2);
                    let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                    (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                    (re[a], im[a]) = (re[a] + tr, im[a] + ti);
                    (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
                }
            }
            len <<= 1;
        }
        for k in 0..m {
            let (s, c) = (-std::f64::consts::PI * (4 * k + 1) as f64 / (4 * n) as f64).sin_cos();
            let (wr, wi) = (re[k] * c - im[k] * s, re[k] * s + im[k] * c);
            out[n - 1 - 2 * k] = (wr as f32) * scale;
            out[2 * k] = -(wi as f32) * scale;
        }
    }

    /// Pseudo-random coefficients spread over many magnitudes, as dequantised
    /// subframes are.
    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut state = seed | 1;
        (0..n)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let mantissa = (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
                mantissa * 2f32.powi((state % 24) as i32 - 4)
            })
            .collect()
    }

    /// The tables change nothing: every subframe size (and sizes the decoder
    /// never uses, which build their tables on the spot) gives the bits the
    /// untabled transform gives.
    #[test]
    fn tabled_imdct_gives_the_same_bits() {
        for n in [2usize, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048] {
            for seed in 0..16 {
                let input = noise(n, seed * 7919 + n as u64);
                let scale = 2.0 / n as f32 / 32768.0;
                let mut tabled = vec![0f32; n];
                let mut untabled = vec![0f32; n];
                imdct_half(&input, &mut tabled, scale);
                imdct_half_untabled(&input, &mut untabled, scale);
                let tabled: Vec<u32> = tabled.iter().map(|v| v.to_bits()).collect();
                let untabled: Vec<u32> = untabled.iter().map(|v| v.to_bits()).collect();
                assert_eq!(tabled, untabled, "n {n}, seed {seed}");
            }
        }
        let mut out = [0f32; 0];
        imdct_half(&[], &mut out, 1.0);
    }

    /// The cached tables are the ones the sizes ask for.
    #[test]
    fn cached_rotations_match_their_sizes() {
        for (r, n) in rotations().iter().zip([128usize, 256, 512]) {
            let fresh = Rotations::new(n);
            assert_eq!((&r.pre_re, &r.pre_im), (&fresh.pre_re, &fresh.pre_im));
            assert_eq!((&r.post_re, &r.post_im), (&fresh.post_re, &fresh.post_im));
            assert_eq!(r.reversed, fresh.reversed);
            assert_eq!(
                (&r.twiddle_re, &r.twiddle_im),
                (&fresh.twiddle_re, &fresh.twiddle_im)
            );
            assert_eq!(r.pre_re.len(), n / 2);
            assert_eq!(r.twiddle_re.len(), n / 2 - 1);
            // The order is a permutation that undoes itself.
            for (i, &to) in r.reversed.iter().enumerate() {
                assert_eq!(r.reversed[to as usize] as usize, i);
            }
        }
    }

    /// Release benchmark of one inverse transform per subframe size, tabled
    /// against untabled:
    /// `cargo test --release -p victory-formats imdct_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn imdct_throughput() {
        for n in [128usize, 256, 512] {
            let inputs: Vec<Vec<f32>> = (0..64).map(|seed| noise(n, seed)).collect();
            let mut out = vec![0f32; n];
            let rounds = 20_000;
            let mut time = |f: fn(&[f32], &mut [f32], f32)| {
                let mut best = f64::MAX;
                for _ in 0..3 {
                    let started = std::time::Instant::now();
                    for i in 0..rounds {
                        f(
                            std::hint::black_box(&inputs[i % inputs.len()]),
                            &mut out,
                            1.0,
                        );
                        std::hint::black_box(&out);
                    }
                    best = best.min(started.elapsed().as_secs_f64() * 1e9 / rounds as f64);
                }
                best
            };
            let before = time(imdct_half_untabled);
            let after = time(imdct_half);
            println!(
                "n {n}: untabled {before:.0} ns, tabled {after:.0} ns, {:.1}x",
                before / after
            );
        }
    }

    /// Windowed MDCT blocks of a signal, put back together the way the
    /// decoder does (half IMDCT, then window and overlap), give the signal.
    #[test]
    fn imdct_and_window_reconstruct_a_signal() {
        let n = 256;
        let signal: Vec<f32> = (0..n * 6).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        // The 2n-sample sine window; its rising half is `sine_window(n)`.
        let window = |i: usize| ((i as f64 + 0.5) * std::f64::consts::PI / (2.0 * n as f64)).sin();
        let mut out = vec![0f32; n * 7];
        for block in 0..5 {
            let base = block * n;
            let coeffs: Vec<f32> = (0..n)
                .map(|k| {
                    (0..2 * n)
                        .map(|i| {
                            let t = i as f64 + 0.5 + n as f64 / 2.0;
                            // FFmpeg's forward MDCT pairs with its inverse
                            // by sign.
                            -signal[base + i] as f64
                                * window(i)
                                * (std::f64::consts::PI / n as f64 * t * (k as f64 + 0.5)).cos()
                        })
                        .sum::<f64>() as f32
                })
                .collect();
            // The half output is the middle of the 2n window.
            let at = base + n / 2;
            imdct_half(&coeffs, &mut out[at..at + n], 2.0 / n as f32);
            if block > 0 {
                window_overlap(&mut out[at - n / 2..at + n / 2], &sine_window(n));
            }
        }
        for i in n..5 * n {
            assert!(
                (out[i] - signal[i]).abs() < 1e-3,
                "{i}: {} vs {}",
                out[i],
                signal[i]
            );
        }
    }

    #[test]
    fn packet_rejects_out_of_range_indices_and_partial_headers() {
        assert!(packet(&[0; 4], usize::MAX / PACKET_BYTES + 1).is_none());
        assert!(packet(&[0; 3], 0).is_none());
    }

    #[test]
    fn payload_bytes_match_bit_reads_at_packet_edges() {
        let mut data: Vec<u8> = (0..3 * PACKET_BYTES).map(|i| (i * 37 + 11) as u8).collect();
        data[..4].copy_from_slice(&1u32.to_be_bytes()); // packet 1 belongs to another stream
        data[PACKET_BYTES..2 * PACKET_BYTES].fill(0xee);
        for edge in [HEADER_BITS + 8, PACKET_BITS, 3 * PACKET_BITS] {
            for pos in edge - 8..=edge {
                let mut bytes = Cursor { data: &data, pos };
                let mut bits = Cursor { data: &data, pos };
                let expected = bits.bits(8).map(|v| v as u8);
                assert_eq!(bytes.byte(), expected, "bit {pos}");
                if expected.is_some() {
                    assert_eq!(bytes.pos, bits.pos);
                }
            }
        }
    }

    /// What `VICTORY_XMA_LEAN` gives a frame of 600 bytes: frame after frame through whole packets, each start's packet
    /// walked from its first frame, as a stream is read.
    #[test]
    #[ignore = "benchmark"]
    fn a_frame_read_at_once_throughput() {
        use std::hint::black_box;
        const BITS: usize = 4801;
        let mut data = Noise(0x2545_f491_4f6c_dd1d).bytes(40 * PACKET_BYTES, 0);
        let payload = PACKET_BITS - HEADER_BITS;
        let at = |n: usize| n / payload * PACKET_BITS + HEADER_BITS + n % payload;
        for p in 0..40 {
            let first = (BITS - p * payload % BITS) % BITS;
            let frames = (payload - first).div_ceil(BITS);
            write_bits(&mut data, p * PACKET_BITS, 32, (frames as u32) << 26 | (first as u32) << 11);
        }
        let starts: Vec<usize> = (0..38 * payload / BITS).map(|f| {
            (0..LENGTH_BITS as usize).for_each(|b| write_bits(&mut data, at(f * BITS + b), 1, (BITS as u32 >> (14 - b)) & 1));
            at(f * BITS)
        }).collect();
        let time = |work: &mut dyn FnMut(usize)| {
            (0..7).map(|_| {
                let began = std::time::Instant::now();
                (0..200).for_each(|_| starts.iter().for_each(|&start| work(start)));
                began.elapsed().as_secs_f64() * 1e6 / (200 * starts.len()) as f64
            }).fold(f64::MAX, f64::min)
        };
        let old = time(&mut |start| assert_eq!(black_box(read_frame(black_box(&data), start)).unwrap().bits, BITS));
        let mut buffer = Vec::new();
        let new = time(&mut |start| {
            let frame = read_frame_at_once(black_box(&data), start, std::mem::take(&mut buffer)).unwrap();
            assert_eq!(frame.bits, BITS);
            buffer = black_box(frame).data;
        });
        println!("XMA a frame read: {old:.2} us before, {new:.2} us with VICTORY_XMA_LEAN ({:.2} times as fast)", old / new);
    }

    /// `VICTORY_XMA_LEAN`: noise with headers made likely (few frames, small skips, short and long frames), read at every
    /// kind of start, in whole packets and in a buffer cut short: the same frame as [`read_frame`]'s, or none as well.
    #[test]
    fn a_frame_read_at_once_is_the_same_frame() {
        let mut noise = Noise(0x51_7cc1_b727_220a);
        let (mut frames, mut across, mut none, mut buffer) = (0, 0, 0, Vec::new());
        for round in 0..2000usize {
            let mut data = noise.bytes(4 * PACKET_BYTES, 0);
            for p in 0..4 {
                let first = (round * 37 + p * 911) % 3000;
                let header = (((round + p) % 4) as u32) << 26 | (first as u32) << 11 | u32::from(round % 5 == 0);
                write_bits(&mut data, p * PACKET_BITS, 32, header);
            }
            let whole = data.len();
            data.truncate(whole - [0, 1, 5, 700][round % 4]);
            for n in 0..64usize {
                let start = match n % 4 {
                    // Close to a packet's end, at it and behind it.
                    0 => (1 + n / 4 % 4) * PACKET_BITS - n / 2,
                    1 => n / 4 % 4 * PACKET_BITS + HEADER_BITS + n,
                    _ => (round * 7919 + n * 4099) % (4 * PACKET_BITS),
                };
                if n % 3 != 0 && start % PACKET_BITS >= HEADER_BITS && (start % PACKET_BITS) + 15 <= PACKET_BITS && start / 8 + 3 < data.len() {
                    write_bits(&mut data, start, LENGTH_BITS, [16, 23, 24, 700, 3001, 9000, 20000][(round + n) % 7]);
                }
                let old = read_frame(&data, start);
                let new = read_frame_at_once(&data, start, std::mem::take(&mut buffer));
                match (old, new) {
                    (Some(old), Some(new)) => {
                        assert_eq!((&old.data, old.bits, old.start, old.next), (&new.data, new.bits, new.start, new.next), "round {round}, start {start}");
                        frames += 1;
                        across += usize::from(start / PACKET_BITS != (start + old.bits - 1) / PACKET_BITS);
                        buffer = new.data;
                    }
                    (None, None) => none += 1,
                    (old, new) => panic!("round {round}, start {start}: {} and {}", old.is_some(), new.is_some()),
                }
            }
        }
        println!("{frames} frames the same, {across} of them across packets; none in both {none}");
        assert!(frames > 1000 && across > 100 && none > 100);
    }

    #[test]
    fn packet_headers_and_frame_walk() {
        // Two packets: frame A (100 bits) and B (16300 bits, crossing into
        // packet 1 by 48 bits), then C (60 bits) in packet 1; the rest is
        // padding.
        let mut data = vec![0xffu8; 2 * PACKET_BYTES];
        let header = |frames: u32, first: u32| (frames << 26) | (first << 11);
        let bits = [(0, header(2, 0), 32), (PACKET_BITS, header(1, 48), 32)];
        let put = |data: &mut Vec<u8>, at: usize, value: u32, width: u32| {
            for i in 0..width as usize {
                let bit = (value >> (width as usize - 1 - i)) & 1;
                let p = at + i;
                data[p / 8] = (data[p / 8] & !(1 << (7 - p % 8))) | ((bit as u8) << (7 - p % 8));
            }
        };
        for &(at, v, w) in &bits {
            put(&mut data, at, v, w);
        }
        put(&mut data, 32, 100, 15);
        put(&mut data, 132, 16300, 15);
        let c_start = PACKET_BITS + 32 + 48;
        put(&mut data, c_start, 60, 15);
        let a = read_frame(&data, 32).unwrap();
        assert_eq!((a.bits, a.next), (100, Some(132)));
        let b = read_frame(&data, 132).unwrap();
        assert_eq!((b.bits, b.next), (16300, Some(c_start)));
        // Its last bits come from after packet 1's header.
        assert_eq!(b.data.len(), 16300usize.div_ceil(8));
        assert_eq!(b.data.last(), Some(&0xf0)); // unused bits stay zero
        let c = read_frame(&data, c_start).unwrap();
        assert_eq!(c.bits, 60);
        // C was packet 1's only frame: the next would be in packet 2.
        assert_eq!(c.next, None);
    }

    /// Deterministic noise: xorshift64, as in BCPack's noise test.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A number below `n`.
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        /// `len` bytes of even noise, or of mostly zeros (`density` 1) or
        /// mostly ones (2), which take other paths through a frame.
        fn bytes(&mut self, len: usize, density: usize) -> Vec<u8> {
            (0..len)
                .map(|_| {
                    let r = self.next();
                    let (a, b, c) = (r as u8, (r >> 8) as u8, (r >> 16) as u8);
                    match density {
                        0 => a,
                        1 => a & b & c,
                        _ => a | b | c,
                    }
                })
                .collect()
        }
    }

    /// Writes `value` as `n` bits, MSB first, at bit `pos`, over what is there.
    fn set_bits(data: &mut [u8], pos: usize, n: u32, value: u32) {
        for i in 0..n as usize {
            let (p, bit) = (pos + i, (value >> (n as usize - 1 - i)) & 1);
            data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
        }
    }

    /// `packets` packets of one stream: back-to-back frames of noise after
    /// their length fields, 300 to 4299 bits long (so every packet but the
    /// last has a frame start, and at most 55 do), then padding of ones.
    /// The headers count the frames that begin in each packet. Also gives
    /// the number of frames.
    fn noise_stream(noise: &mut Noise, packets: usize, density: usize) -> (Vec<u8>, usize) {
        const PAYLOAD: usize = PACKET_BITS - HEADER_BITS;
        let mut data = noise.bytes(packets * PACKET_BYTES, density);
        // Where payload bit `q` of the stream is in the buffer.
        let at = |q: usize| q / PAYLOAD * PACKET_BITS + HEADER_BITS + q % PAYLOAD;
        let mut headers = vec![(0u32, 0u32); packets];
        let (mut q, mut frames) = (0, 0);
        loop {
            let len = 300 + noise.below(4000);
            if q + len > packets * PAYLOAD {
                break;
            }
            let header = &mut headers[q / PAYLOAD];
            if header.0 == 0 {
                header.1 = (q % PAYLOAD) as u32;
            }
            header.0 += 1;
            for i in 0..LENGTH_BITS {
                let bit = (len >> (LENGTH_BITS - 1 - i)) as u32 & 1;
                set_bits(&mut data, at(q + i as usize), 1, bit);
            }
            q += len;
            frames += 1;
        }
        for padding in q..packets * PAYLOAD {
            set_bits(&mut data, at(padding), 1, 1);
        }
        for (p, &(count, first)) in headers.iter().enumerate() {
            set_bits(&mut data, p * PACKET_BITS, 32, count << 26 | first << 11);
        }
        (data, frames)
    }

    /// Packets of noise, streams of frames of noise, and such streams with
    /// headers and bits damaged: walking the frames from the first packet
    /// and decoding each, mono and stereo, gives a frame of samples per
    /// frame and ends within the frames the buffer can hold (each is over
    /// 15 bits and the walk only moves on).
    #[test]
    fn noise_packets_walk_and_decode() {
        let mut noise = Noise(0x2545_f491_4f6c_dd1d);
        for round in 0..60 {
            let packets = 1 + round % 4;
            let density = [0, 0, 1, 2][round / 3 % 4];
            let (mut data, written) = match round % 3 {
                0 => (noise.bytes(packets * PACKET_BYTES, density), 0),
                _ => noise_stream(&mut noise, packets, density),
            };
            if round % 3 == 2 {
                for _ in 0..1 + noise.below(3) {
                    let p = noise.below(packets);
                    set_bits(&mut data, p * PACKET_BITS, 32, noise.next() as u32);
                }
                for _ in 0..noise.below(16) {
                    let bit = noise.below(data.len() * 8);
                    data[bit / 8] ^= 0x80 >> (bit % 8);
                }
            }
            let budget = data.len() * 8 / 16;
            for channels in [1, 2] {
                let mut decoder = Decoder::new(channels, 48_000);
                let per_frame = FRAME_SAMPLES * channels;
                let (mut pcm, mut frames) = (Vec::new(), 0);
                let mut at = packet(&data, 0).map(|p| HEADER_BITS + p.first_frame_bit as usize);
                while let Some(frame) = at.and_then(|bit| read_frame(&data, bit)) {
                    frames += 1;
                    let moves_on = frame.next.is_none_or(|next| next > frame.start);
                    assert!(frames <= budget && moves_on, "round {round}");
                    let _ = decoder.decode(&frame.data, frame.bits, &mut pcm);
                    assert_eq!(pcm.len(), frames * per_frame, "round {round}");
                    at = frame.next;
                }
                if round % 3 == 1 {
                    // A clean stream: every frame is walked.
                    assert_eq!(frames, written, "round {round}");
                }
                decoder.flush(&mut pcm);
                assert_eq!(pcm.len(), frames * per_frame + per_frame / 2);
            }
        }
    }

    /// Frames of noise, mono and stereo at each sample rate, with bit
    /// counts up to the end of the data: every decode gives one frame of
    /// samples, whether the frame decodes or not.
    #[test]
    fn noise_frames_decode_to_a_frame_of_samples() {
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        for channels in [1, 2] {
            for rate in [24_000, 32_000, 44_100, 48_000] {
                let mut decoder = Decoder::new(channels, rate);
                let mut pcm = Vec::new();
                for round in 0..48 {
                    let data = noise.bytes(round * 89 % 4096, [0, 0, 1, 2][round % 4]);
                    let bits = match round % 2 {
                        0 => data.len() * 8,
                        _ => noise.below(data.len() * 8 + 1),
                    };
                    pcm.clear();
                    let _ = decoder.decode(&data, bits, &mut pcm);
                    assert_eq!(
                        pcm.len(),
                        FRAME_SAMPLES * channels,
                        "{channels} channels, {rate} Hz, round {round}"
                    );
                    if round % 16 == 15 {
                        decoder.reset();
                    }
                }
                pcm.clear();
                decoder.flush(&mut pcm);
                assert_eq!(pcm.len(), FRAME_SAMPLES / 2 * channels);
            }
        }
    }

    /// Bit counts past the end of a frame's data, up to `usize::MAX`: the
    /// decoding ends, with a frame of samples. A stereo tile header that ran
    /// out of data used to loop on the zeros past it for good (found by
    /// this test).
    #[test]
    fn noise_frames_with_bit_counts_past_the_data() {
        let mut noise = Noise(0xd1b5_4a32_d192_ed03);
        for channels in [1, 2] {
            let mut decoder = Decoder::new(channels, 48_000);
            let mut pcm = Vec::new();
            for round in 0..48 {
                let len = [0, 1, 2, 3, 5, 8, 40, 300][round % 8];
                let data = noise.bytes(len, [0, 0, 1, 2][round / 8 % 4]);
                let bits = match round % 3 {
                    0 => data.len() * 8 + 1 + noise.below(1 << 16),
                    1 => usize::MAX / 2 + noise.below(1 << 20),
                    _ => usize::MAX,
                };
                pcm.clear();
                let _ = decoder.decode(&data, bits, &mut pcm);
                assert_eq!(
                    pcm.len(),
                    FRAME_SAMPLES * channels,
                    "{channels} channels, round {round}"
                );
            }
        }
    }

    /// `read_frame` from any bit of a buffer of noise and past it, and
    /// `packet` at any index: a frame read stays inside its limits.
    #[test]
    fn noise_offsets_read_a_frame_or_nothing() {
        let mut noise = Noise(0x6a09_e667_f3bc_c908);
        for round in 0..24 {
            let packets = 1 + round % 3;
            let data = noise.bytes(packets * PACKET_BYTES, [0, 0, 1, 2][round % 4]);
            let all = data.len() * 8;
            let edges = [
                0,
                1,
                HEADER_BITS - 1,
                HEADER_BITS,
                PACKET_BITS - LENGTH_BITS as usize,
                PACKET_BITS - 1,
                PACKET_BITS,
                all - 1,
                all,
                all + 1,
                usize::MAX / 2,
                usize::MAX - PACKET_BITS + 1,
                usize::MAX,
            ];
            let mut starts = edges.to_vec();
            starts.extend((0..32).map(|_| noise.below(all)));
            for start in starts {
                if let Some(frame) = read_frame(&data, start) {
                    let lengths = LENGTH_BITS as usize + 1..0x7fff;
                    assert!(lengths.contains(&frame.bits), "start {start}");
                    assert_eq!(frame.data.len(), frame.bits.div_ceil(8));
                    if let Some(next) = frame.next {
                        assert!(next > start && next / 8 < data.len(), "start {start}");
                    }
                }
            }
            let far = usize::MAX / PACKET_BYTES;
            for index in [0, packets - 1, packets, far, usize::MAX] {
                assert_eq!(packet(&data, index).is_some(), index < packets, "{index}");
            }
        }
    }

    /// Walks and decodes saved input buffers (`VICTORY_XMA_STREAMS=<dir>` of
    /// `*.xma` files with their `*.ctx` context words, made outside the
    /// repository): the frames walked from the first packet must be the
    /// frames the packet headers count, and every frame must decode.
    #[test]
    #[ignore = "needs streams outside the repository"]
    fn walks_saved_streams() {
        let dir = std::env::var("VICTORY_XMA_STREAMS").unwrap();
        let mut bad = 0;
        let mut streams = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "xma") {
                continue;
            }
            streams += 1;
            let data = std::fs::read(&path).unwrap();
            let counted: u32 = (0..data.len() / PACKET_BYTES)
                .map(|i| packet(&data, i).unwrap().frames)
                .sum();
            // Context word 1: sample rate in bits 27-28, stereo in bit 29.
            let ctx = std::fs::read(path.with_extension("ctx")).unwrap();
            let word = u32::from_le_bytes(ctx[4..8].try_into().unwrap());
            let rate = [24_000, 32_000, 44_100, 48_000][(word >> 27 & 3) as usize];
            let mut decoder = Decoder::new(1 + (word >> 29 & 1) as usize, rate);
            let (mut walked, mut errors, mut peak, mut pcm) = (0, 0, 0i16, Vec::new());
            let mut at = Some(HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize);
            while let Some(frame) = at.and_then(|bit| read_frame(&data, bit)) {
                pcm.clear();
                errors += decoder.decode(&frame.data, frame.bits, &mut pcm).is_err() as u32;
                peak = pcm.iter().fold(peak, |p, s| p.max(s.saturating_abs()));
                walked += 1;
                at = frame.next;
            }
            println!(
                "{}: {} packets, {counted} frames counted, {walked} walked, {errors} bad, peak {peak}",
                path.display(),
                data.len() / PACKET_BYTES
            );
            bad += u32::from(walked != counted || errors > 0);
        }
        assert!(streams > 0, "VICTORY_XMA_STREAMS contains no .xma files");
        assert_eq!(bad, 0);
    }

    /// Decodes a stream's packets and compares with a reference decode of
    /// the same file (16-bit PCM): `VICTORY_XMA_REFERENCE=<dir>` holding
    /// `mono.xmadata`/`mono.ref` and `stereo.xmadata`/`stereo.ref` (made
    /// outside the repository).
    #[test]
    #[ignore = "needs reference files outside the repository"]
    fn matches_a_reference_decoder() {
        let dir = std::path::PathBuf::from(std::env::var("VICTORY_XMA_REFERENCE").unwrap());
        for (name, channels) in [("mono", 1), ("stereo", 2)] {
            let data = std::fs::read(dir.join(format!("{name}.xmadata"))).unwrap();
            let reference: Vec<i16> = std::fs::read(dir.join(format!("{name}.ref")))
                .unwrap()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| i16::from_le_bytes(b))
                .collect();
            let mut decoder = Decoder::new(channels, 48_000);
            let mut pcm = Vec::new();
            let mut at = Some(HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize);
            let mut errors = 0;
            while let Some(frame) = at.and_then(|bit| read_frame(&data, bit)) {
                errors += decoder.decode(&frame.data, frame.bits, &mut pcm).is_err() as usize;
                at = frame.next;
            }
            // Find the decoder delay, then measure the error.
            let best = (0..2048 / channels)
                .map(|d| {
                    let n = reference.len().min(pcm.len() - d * channels);
                    let e: f64 = (0..n)
                        .map(|i| (pcm[d * channels + i] as f64 - reference[i] as f64).powi(2))
                        .sum();
                    (e, d, n)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap();
            let signal: f64 = reference.iter().map(|&s| (s as f64).powi(2)).sum();
            let snr = 10.0 * (signal / best.0.max(1.0)).log10();
            println!(
                "{name}: {} samples, {errors} bad frames, delay {} samples, SNR {snr:.1} dB",
                pcm.len() / channels,
                best.1
            );
            assert!(errors == 0 && snr > 40.0);
        }
    }
}
