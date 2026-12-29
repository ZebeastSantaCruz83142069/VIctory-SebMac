//! mac: from HybridMac (https://github.com/TheHandsomeShr3k/HybridMac, a fork of WinMac v0.1.1; its commit 9921af4
//! of 26 December 2026, file crates/winmac-formats/src/bcpack/simd.rs; Copyright (C) 2026 WinMac contributors and
//! bobaknabe; GPL-3.0-or-later). Adapted from Animacustoms/ZverDVD v0.6.5
//! to use the existing decoder and locally supplied tables.
//!
//! mac: the vector operations of the wide lanes ([`super::wide`]) and of the
//! blocks behind them ([`super::blocks`]), alike on both machines: NEON on
//! ARM64, SSE up to 4.1 on x86-64. The title's process runs under Rosetta,
//! which makes one or two NEON instructions of nearly every one of them.
//!
//! On x86-64 they are for functions with SSSE3 and SSE4.1 enabled, on a
//! machine that has them ([`there`]); the build itself has only SSE3.

/// Whether the machine has what these take.
pub(super) fn there() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("ssse3") && std::arch::is_x86_feature_detected!("sse4.1");
    #[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
    true
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
mod ops {
    use core::arch::aarch64::*;

    /// 16 bytes, or 8 or 4 or 2 of the wider lanes.
    pub type V = uint8x16_t;

    // SAFETY (all of it): NEON is part of ARM64; pointers have the 16 or 32
    // bytes that are read or written.

    macro_rules! ops {
        ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $out:ty $body:block)*) => {
            $($(#[$doc])* #[inline(always)] pub unsafe fn $name($($arg: $ty),*) -> $out { unsafe { $body } })*
        };
    }

    const fn u32s(v: V) -> uint32x4_t {
        // SAFETY: the same 16 bytes.
        unsafe { core::mem::transmute(v) }
    }
    const fn u16s(v: V) -> uint16x8_t {
        // SAFETY: the same 16 bytes.
        unsafe { core::mem::transmute(v) }
    }

    ops! {
        fn load(p: *const u8) -> V { vld1q_u8(p) }
        fn load2(p: *const u8) -> (V, V) { let v = vld1q_u8_x2(p); (v.0, v.1) }
        fn store2(p: *mut u8, a: V, b: V) -> () { vst1q_u8_x2(p, uint8x16x2_t(a, b)) }
        fn all8(v: u8) -> V { vdupq_n_u8(v) }
        fn all32(v: u32) -> V { vreinterpretq_u8_u32(vdupq_n_u32(v)) }
        /// `v`, and 8 bytes that hold anything.
        fn of64(v: u64) -> V { vreinterpretq_u8_u64(vdupq_n_u64(v)) }
        /// The first 8 bytes and the others.
        fn halves(v: V) -> (u64, u64) {
            let v = vreinterpretq_u64_u8(v);
            (vgetq_lane_u64::<0>(v), vgetq_lane_u64::<1>(v))
        }
        fn first32(v: V) -> u32 { vgetq_lane_u32::<0>(u32s(v)) }
        fn last8(v: V) -> u8 { vgetq_lane_u8::<15>(v) }

        fn and(a: V, b: V) -> V { vandq_u8(a, b) }
        fn or(a: V, b: V) -> V { vorrq_u8(a, b) }
        /// `a` without the bits of `b`.
        fn without(a: V, b: V) -> V { vbicq_u8(a, b) }
        fn not(a: V) -> V { vmvnq_u8(a) }
        /// The bits of `a` where `mask` has ones, those of `b` elsewhere.
        fn select(mask: V, a: V, b: V) -> V { vbslq_u8(mask, a, b) }

        fn add8(a: V, b: V) -> V { vaddq_u8(a, b) }
        fn sub8(a: V, b: V) -> V { vsubq_u8(a, b) }
        fn at_most8(a: V, b: V) -> V { vcleq_u8(a, b) }
        /// Bytes of `t` at the places `at`, 0 where a place is 128 or more.
        /// Places from 16 to 127 give any byte of `t`, or 0.
        fn look(t: V, at: V) -> V { vqtbl1q_u8(t, at) }
        /// The same for 32 bytes; places from 32 to 143 must not occur.
        fn look2(t: (V, V), at: V) -> V { vqtbl2q_u8(uint8x16x2_t(t.0, t.1), at) }
        fn zip8_low(a: V, b: V) -> V { vzip1q_u8(a, b) }
        fn zip8_high(a: V, b: V) -> V { vzip2q_u8(a, b) }
        /// Each byte with all before it added.
        fn sums8(v: V) -> V {
            let zero = vdupq_n_u8(0);
            let v = vaddq_u8(v, vextq_u8::<15>(zero, v));
            let v = vaddq_u8(v, vextq_u8::<14>(zero, v));
            let v = vaddq_u8(v, vextq_u8::<12>(zero, v));
            vaddq_u8(v, vextq_u8::<8>(zero, v))
        }
        /// `v` as zigzag codes: 0, -1, 1, -2, ...
        fn zigzag8(v: V) -> V {
            let odd = vreinterpretq_u8_s8(vnegq_s8(vreinterpretq_s8_u8(vandq_u8(v, vdupq_n_u8(1)))));
            veorq_u8(vshrq_n_u8::<1>(v), odd)
        }

        fn add32(a: V, b: V) -> V { vreinterpretq_u8_u32(vaddq_u32(u32s(a), u32s(b))) }
        fn sub32(a: V, b: V) -> V { vreinterpretq_u8_u32(vsubq_u32(u32s(a), u32s(b))) }
        /// `a + b * c`.
        fn add_mul32(a: V, b: V, c: V) -> V { vreinterpretq_u8_u32(vmlaq_u32(u32s(a), u32s(b), u32s(c))) }
        /// The upper half of each product.
        fn mul_high32(a: V, b: V) -> V {
            let (a, b) = (u32s(a), u32s(b));
            let low = vreinterpretq_u32_u64(vmull_u32(vget_low_u32(a), vget_low_u32(b)));
            let high = vreinterpretq_u32_u64(vmull_high_u32(a, b));
            vreinterpretq_u8_u32(vuzp2q_u32(low, high))
        }
        fn below32(a: V, b: V) -> V { vreinterpretq_u8_u32(vcltq_u32(u32s(a), u32s(b))) }
        fn above32(a: V, b: V) -> V { vreinterpretq_u8_u32(vcgtq_u32(u32s(a), u32s(b))) }
        /// `x << 8` with `byte`, which is below 256, in the free place.
        fn append32(x: V, byte: V) -> V { vreinterpretq_u8_u32(vsliq_n_u32::<8>(u32s(byte), u32s(x))) }
        fn high16of32(v: V) -> V { vreinterpretq_u8_u32(vshrq_n_u32::<16>(u32s(v))) }
        fn zip32_low(a: V, b: V) -> V { vreinterpretq_u8_u32(vzip1q_u32(u32s(a), u32s(b))) }
        fn zip32_high(a: V, b: V) -> V { vreinterpretq_u8_u32(vzip2q_u32(u32s(a), u32s(b))) }
        /// Whether a word has its top bit set.
        fn any_top32(v: V) -> bool { vmaxvq_u32(u32s(v)) >> 31 != 0 }
        /// The bytes of 16 words below 256; other words give anything.
        fn narrow(w: [V; 4]) -> V {
            let half = |a, b| vreinterpretq_u8_u16(vuzp1q_u16(u16s(a), u16s(b)));
            vuzp1q_u8(half(w[0], w[1]), half(w[2], w[3]))
        }
        /// The same of masks.
        fn narrow_masks(w: [V; 4]) -> V { narrow(w) }
        /// Of a mask of bytes: 16 and all ones if all are set, else zeros.
        fn whole(mask: V) -> (usize, V) {
            let least = vminvq_u8(mask);
            (usize::from(least) & 16, vdupq_n_u8(least))
        }

        /// Two rounds of [`zip8_low`] and [`zip8_high`]: `v`'s bytes, each
        /// followed by its upper half.
        fn split4(v: V) -> (V, V) {
            let upper = vshrq_n_u8::<4>(v);
            (vzip1q_u8(v, upper), vzip2q_u8(v, upper))
        }
        /// [`look`] in 64 bytes, for places below 64.
        fn look64(t: *const u8, at: V) -> V { vqtbl4q_u8(vld1q_u8_x4(t), at) }

        /// The first 8 bytes as signed 16-bit lanes, and the others.
        fn widen(v: V) -> (V, V) {
            let v = vreinterpretq_s8_u8(v);
            (vreinterpretq_u8_s16(vmovl_s8(vget_low_s8(v))), vreinterpretq_u8_s16(vmovl_high_s8(v)))
        }
        fn add16(a: V, b: V) -> V { vreinterpretq_u8_u16(vaddq_u16(u16s(a), u16s(b))) }
        /// 16-bit lanes shifted left by [`left16`] or right by [`right16`].
        fn raise16(v: V, by: &[u16; 8]) -> V {
            vreinterpretq_u8_u16(vshlq_u16(u16s(v), vld1q_s16(by.as_ptr().cast())))
        }
        fn lower16(v: V, by: &[u16; 8]) -> V {
            vreinterpretq_u8_u16(vshlq_u16(u16s(v), vld1q_s16(by.as_ptr().cast())))
        }
        /// Per pair of 16-bit lanes, both below 256: the first, and the
        /// second above it by [`beside`].
        fn join16(v: V, by: &[u32; 4]) -> V {
            let v = u32s(v);
            let second = vshlq_u32(vshrq_n_u32::<16>(v), vld1q_s32(by.as_ptr().cast()));
            vreinterpretq_u8_u32(vorrq_u32(vandq_u32(v, vdupq_n_u32(0xffff)), second))
        }

        /// 8 bytes twice each (`v`): of a byte's 4 pairs of bits the even or
        /// the odd bits as one number of 4 bits, the odd ones where `odd`
        /// has -1.
        fn every_other_bit(v: V, odd: &[i8; 16]) -> V {
            let v = vandq_u8(vshlq_u8(v, vld1q_s8(odd.as_ptr())), vdupq_n_u8(0x55));
            let v = vandq_u8(vsraq_n_u8::<1>(v, v), vdupq_n_u8(0x33));
            vandq_u8(vsraq_n_u8::<2>(v, v), vdupq_n_u8(0x0f))
        }
        /// `v` on top of `of`, whose value is in the upper bits of its byte,
        /// modulo the width: the sum in the upper bits, and as a number.
        fn on_top(v: V, of: V, top: &Top) -> (V, V) {
            let up = vdupq_n_s8(top.0);
            let sum = vshlq_u8(vaddq_u8(vshlq_u8(v, up), of), vnegq_s8(up));
            (vshlq_u8(sum, up), sum)
        }
        /// 16 numbers of a few bits side by side.
        fn pack(v: V, bits: &Packed) -> u64 {
            let bits = bits.0;
            let v = u16s(v);
            let v = vorrq_u16(vandq_u16(v, vdupq_n_u16(0xff)), vshlq_u16(vshrq_n_u16::<8>(v), vdupq_n_s16(bits as i16)));
            let v = vreinterpretq_u32_u16(v);
            let v = vorrq_u32(vandq_u32(v, vdupq_n_u32(0xffff)), vshlq_u32(vshrq_n_u32::<16>(v), vdupq_n_s32(2 * bits)));
            let v = vreinterpretq_u64_u32(v);
            let low = vandq_u64(v, vdupq_n_u64(0xffff_ffff));
            let v = vorrq_u64(low, vshlq_u64(vshrq_n_u64::<32>(v), vdupq_n_s64(4 * i64::from(bits))));
            vgetq_lane_u64::<0>(v) | vgetq_lane_u64::<1>(v) << (8 * bits)
        }
    }

    pub const fn left16(n: u8) -> u16 {
        n as u16
    }
    pub const fn right16(n: u8) -> u16 {
        (n as u16).wrapping_neg()
    }
    pub const fn beside(n: u8) -> u32 {
        n as u32
    }

    /// Where numbers of a width sit in the upper bits of a byte.
    #[derive(Clone, Copy)]
    pub struct Top(i8);
    impl Top {
        pub const fn new(width: u8) -> Top {
            Top(8 - width as i8)
        }
    }

    /// How [`pack`] puts numbers of a width side by side.
    #[derive(Clone, Copy)]
    pub struct Packed(i32);
    impl Packed {
        pub const fn new(width: u8) -> Packed {
            Packed(width as i32)
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod ops {
    use core::arch::x86_64::*;

    /// 16 bytes, or 8 or 4 or 2 of the wider lanes.
    pub type V = __m128i;

    // SAFETY (all of it): the callers have SSSE3 and SSE4.1; pointers have
    // the 16 or 32 bytes that are read or written.

    macro_rules! ops {
        ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $out:ty $body:block)*) => {
            $($(#[$doc])* #[inline(always)] pub unsafe fn $name($($arg: $ty),*) -> $out { unsafe { $body } })*
        };
    }

    /// Lanes of half the width. The intrinsics (`_mm_packs_epi16`) make the
    /// compiler clamp the lanes first, as if the instruction did not.
    macro_rules! pack {
        ($name:literal, $a:expr, $b:expr) => {{
            let mut a: V = $a;
            core::arch::asm!(concat!($name, " {}, {}"), inout(xmm_reg) a, in(xmm_reg) $b, options(pure, nomem, nostack, preserves_flags));
            a
        }};
    }

    ops! {
        fn load(p: *const u8) -> V { _mm_loadu_si128(p.cast()) }
        fn load2(p: *const u8) -> (V, V) { (load(p), load(p.add(16))) }
        fn store2(p: *mut u8, a: V, b: V) -> () {
            _mm_storeu_si128(p.cast(), a);
            _mm_storeu_si128(p.add(16).cast(), b);
        }
        fn all8(v: u8) -> V { _mm_set1_epi8(v as i8) }
        fn all32(v: u32) -> V { _mm_set1_epi32(v as i32) }
        /// `v`, and 8 bytes that hold anything.
        fn of64(v: u64) -> V { _mm_cvtsi64_si128(v as i64) }
        /// The first 8 bytes and the others.
        fn halves(v: V) -> (u64, u64) { (_mm_cvtsi128_si64(v) as u64, _mm_extract_epi64::<1>(v) as u64) }
        fn first32(v: V) -> u32 { _mm_cvtsi128_si32(v) as u32 }
        fn last8(v: V) -> u8 { _mm_extract_epi8::<15>(v) as u8 }

        fn and(a: V, b: V) -> V { _mm_and_si128(a, b) }
        fn or(a: V, b: V) -> V { _mm_or_si128(a, b) }
        /// `a` without the bits of `b`.
        fn without(a: V, b: V) -> V { _mm_andnot_si128(b, a) }
        fn not(a: V) -> V { _mm_xor_si128(a, _mm_set1_epi8(-1)) }
        /// The bits of `a` where `mask` has ones, those of `b` elsewhere.
        fn select(mask: V, a: V, b: V) -> V { _mm_or_si128(_mm_and_si128(mask, a), _mm_andnot_si128(mask, b)) }

        fn add8(a: V, b: V) -> V { _mm_add_epi8(a, b) }
        fn sub8(a: V, b: V) -> V { _mm_sub_epi8(a, b) }
        fn at_most8(a: V, b: V) -> V { _mm_cmpeq_epi8(_mm_min_epu8(a, b), a) }
        /// Bytes of `t` at the places `at`, 0 where a place is 128 or more.
        /// Places from 16 to 127 give any byte of `t`, or 0.
        fn look(t: V, at: V) -> V { _mm_shuffle_epi8(t, at) }
        /// The same for 32 bytes; places from 32 to 143 must not occur.
        fn look2(t: (V, V), at: V) -> V {
            // Places of the other half get their top bit set.
            let low = _mm_shuffle_epi8(t.0, _mm_adds_epu8(at, _mm_set1_epi8(0x70)));
            let high = _mm_shuffle_epi8(t.1, _mm_sub_epi8(at, _mm_set1_epi8(16)));
            _mm_or_si128(low, high)
        }
        fn zip8_low(a: V, b: V) -> V { _mm_unpacklo_epi8(a, b) }
        fn zip8_high(a: V, b: V) -> V { _mm_unpackhi_epi8(a, b) }
        /// Each byte with all before it added.
        fn sums8(v: V) -> V {
            let v = _mm_add_epi8(v, _mm_slli_si128::<1>(v));
            let v = _mm_add_epi8(v, _mm_slli_si128::<2>(v));
            let v = _mm_add_epi8(v, _mm_slli_si128::<4>(v));
            _mm_add_epi8(v, _mm_slli_si128::<8>(v))
        }
        /// `v` as zigzag codes: 0, -1, 1, -2, ...
        fn zigzag8(v: V) -> V {
            let odd = _mm_sub_epi8(_mm_setzero_si128(), _mm_and_si128(v, _mm_set1_epi8(1)));
            _mm_xor_si128(_mm_and_si128(_mm_srli_epi16::<1>(v), _mm_set1_epi8(0x7f)), odd)
        }

        fn add32(a: V, b: V) -> V { _mm_add_epi32(a, b) }
        fn sub32(a: V, b: V) -> V { _mm_sub_epi32(a, b) }
        /// `a + b * c`.
        fn add_mul32(a: V, b: V, c: V) -> V { _mm_add_epi32(a, _mm_mullo_epi32(b, c)) }
        /// The upper half of each product.
        fn mul_high32(a: V, b: V) -> V {
            let even = _mm_srli_epi64::<32>(_mm_mul_epu32(a, b));
            let odd = _mm_mul_epu32(_mm_srli_epi64::<32>(a), _mm_srli_epi64::<32>(b));
            _mm_blend_epi16::<0b1100_1100>(even, odd)
        }
        fn below32(a: V, b: V) -> V { above32(b, a) }
        fn above32(a: V, b: V) -> V {
            let middle = _mm_set1_epi32(i32::MIN);
            _mm_cmpgt_epi32(_mm_xor_si128(a, middle), _mm_xor_si128(b, middle))
        }
        /// `x << 8` with `byte`, which is below 256, in the free place.
        fn append32(x: V, byte: V) -> V { _mm_or_si128(_mm_slli_epi32::<8>(x), byte) }
        fn high16of32(v: V) -> V { _mm_srli_epi32::<16>(v) }
        fn zip32_low(a: V, b: V) -> V { _mm_unpacklo_epi32(a, b) }
        fn zip32_high(a: V, b: V) -> V { _mm_unpackhi_epi32(a, b) }
        /// Whether a word has its top bit set.
        fn any_top32(v: V) -> bool { _mm_movemask_ps(_mm_castsi128_ps(v)) != 0 }
        /// The bytes of 16 words below 256; other words give anything.
        fn narrow(w: [V; 4]) -> V { pack!("packuswb", pack!("packusdw", w[0], w[1]), pack!("packusdw", w[2], w[3])) }
        /// The same of masks.
        fn narrow_masks(w: [V; 4]) -> V { pack!("packsswb", pack!("packssdw", w[0], w[1]), pack!("packssdw", w[2], w[3])) }
        /// Of a mask of bytes: 16 and all ones if all are set, else zeros.
        fn whole(mask: V) -> (usize, V) {
            let (a, b) = halves(mask);
            let all = a & b == u64::MAX;
            (usize::from(all) << 4, _mm_set1_epi64x(-i64::from(all)))
        }

        /// Two rounds of [`zip8_low`] and [`zip8_high`]: `v`'s bytes, each
        /// followed by its upper half (and anything above that).
        fn split4(v: V) -> (V, V) {
            let upper = _mm_srli_epi16::<4>(v);
            (_mm_unpacklo_epi8(v, upper), _mm_unpackhi_epi8(v, upper))
        }
        /// [`look`] in 64 bytes, for places below 64.
        fn look64(t: *const u8, at: V) -> V {
            _mm_or_si128(
                _mm_or_si128(quarter(t, at, 0), quarter(t, at, 16)),
                _mm_or_si128(quarter(t, at, 32), quarter(t, at, 48)),
            )
        }
        /// [`look64`] in the 16 bytes from `first` on, 0 for places outside.
        fn quarter(t: *const u8, at: V, first: u8) -> V {
            // As in [`look2`]: a place outside gets its top bit set.
            let own = _mm_adds_epu8(_mm_sub_epi8(at, _mm_set1_epi8(first as i8)), _mm_set1_epi8(0x70));
            _mm_shuffle_epi8(load(t.add(usize::from(first))), own)
        }

        /// The first 8 bytes as signed 16-bit lanes, and the others.
        fn widen(v: V) -> (V, V) { (_mm_cvtepi8_epi16(v), _mm_srai_epi16::<8>(_mm_unpackhi_epi8(v, v))) }
        fn add16(a: V, b: V) -> V { _mm_add_epi16(a, b) }
        /// 16-bit lanes shifted left by [`left16`] or right by [`right16`]:
        /// SSE has no such shift, so they are factors.
        fn raise16(v: V, by: &[u16; 8]) -> V { _mm_mullo_epi16(v, load(by.as_ptr().cast())) }
        fn lower16(v: V, by: &[u16; 8]) -> V { _mm_mulhi_epu16(v, load(by.as_ptr().cast())) }
        /// Per pair of 16-bit lanes, both below 256: the first, and the
        /// second above it by [`beside`].
        fn join16(v: V, by: &[u32; 4]) -> V { _mm_madd_epi16(v, load(by.as_ptr().cast())) }

        /// 8 bytes twice each (`v`): of a byte's 4 pairs of bits the even or
        /// the odd bits as one number of 4 bits, the odd ones where `odd`
        /// has -1.
        fn every_other_bit(v: V, odd: &[i8; 16]) -> V {
            let (bits, odd) = (_mm_set1_epi8(0x55), load(odd.as_ptr().cast()));
            let (odd, even) = (_mm_and_si128(odd, bits), _mm_andnot_si128(odd, bits));
            let v = _mm_or_si128(_mm_and_si128(_mm_srli_epi16::<1>(v), odd), _mm_and_si128(v, even));
            // What crosses from the upper byte lands on a bit masked out.
            let v = _mm_and_si128(_mm_or_si128(v, _mm_srli_epi16::<1>(v)), _mm_set1_epi8(0x33));
            _mm_and_si128(_mm_or_si128(v, _mm_srli_epi16::<2>(v)), _mm_set1_epi8(0x0f))
        }
        /// `v` on top of `of`, whose value is in the upper bits of its byte,
        /// modulo the width: the sum in the upper bits, and as a number.
        fn on_top(v: V, of: V, top: &Top) -> (V, V) {
            let mask = load(top.mask.as_ptr());
            // A byte's upper bits run over into the next byte's lower ones,
            // which are masked out.
            let v = _mm_and_si128(_mm_mullo_epi16(v, load(top.up.as_ptr().cast())), mask);
            let sum = _mm_and_si128(_mm_add_epi8(v, of), mask);
            (sum, _mm_mulhi_epu16(sum, load(top.down.as_ptr().cast())))
        }
        /// 16 numbers of a few bits side by side.
        fn pack(v: V, bits: &Packed) -> u64 {
            let second = _mm_mullo_epi16(_mm_srli_epi16::<8>(v), load(bits.two.as_ptr().cast()));
            let v = _mm_or_si128(_mm_and_si128(v, _mm_set1_epi16(0xff)), second);
            let (a, b) = halves(_mm_madd_epi16(v, load(bits.four.as_ptr().cast())));
            let eight = |v: u64| (v & 0xffff_ffff) | (v >> 32) << (4 * bits.bits & 63);
            eight(a) | eight(b) << (8 * bits.bits & 63)
        }
    }

    /// Left by up to 16.
    pub const fn left16(n: u8) -> u16 {
        (1u32 << n) as u16
    }
    /// Right by 1 to 17.
    pub const fn right16(n: u8) -> u16 {
        (0x1_0000u32 >> n) as u16
    }
    pub const fn beside(n: u8) -> u32 {
        1 | 1 << (16 + n)
    }

    /// Where numbers of a width sit in the upper bits of a byte.
    #[derive(Clone, Copy)]
    #[repr(C, align(16))]
    pub struct Top {
        up: [u16; 8],
        down: [u16; 8],
        mask: [u8; 16],
    }
    impl Top {
        pub const fn new(width: u8) -> Top {
            let top = 8 - width;
            Top { up: [1 << top; 8], down: [1 << (16 - top); 8], mask: [(0xff << top) as u8; 16] }
        }
    }

    /// How [`pack`] puts numbers of a width side by side.
    #[derive(Clone, Copy)]
    #[repr(C, align(16))]
    pub struct Packed {
        two: [u16; 8],
        four: [u32; 4],
        bits: u32,
    }
    impl Packed {
        pub const fn new(width: u8) -> Packed {
            Packed { two: [1 << width; 8], four: [1 | 1 << (16 + 2 * width); 4], bits: width as u32 }
        }
    }
}

pub(super) use ops::*;

#[inline(always)]
pub(super) unsafe fn load32(p: *const u32) -> V {
    // SAFETY: the caller's pointer has four words.
    unsafe { load(p.cast()) }
}

#[inline(always)]
pub(super) unsafe fn store(p: *mut u8, v: V) {
    // SAFETY: the caller's pointer has room for 16 bytes.
    unsafe { p.cast::<V>().write_unaligned(v) }
}

#[inline(always)]
pub(super) unsafe fn store32(p: *mut u32, v: V) {
    // SAFETY: as above.
    unsafe { store(p.cast(), v) }
}
