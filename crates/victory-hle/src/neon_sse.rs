//! mac (`VICTORY_SOUND_SSE` in the native ARM64 build): the few SSE names that
//! `opus::celt::sse` and `dsp::convolve` are written in, each done by NEON, which
//! every ARM64 has: one text for both kinds of processor. Each gives the bits the
//! processor's own would for numbers; nothing is fused. The names, their
//! arguments and what they do are Intel's; only the shuffles that are used are here.
#![allow(non_camel_case_types, unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]

use std::arch::aarch64::*;

pub(crate) type __m128 = float32x4_t;
pub(crate) type __m128d = float64x2_t;

macro_rules! by_neon {
    ($($name:ident($($arg:ident: $of:ty),*) -> $to:ty = $does:expr;)*) => {
        $(#[inline(always)] pub(crate) unsafe fn $name($($arg: $of),*) -> $to { $does })*
    };
}

by_neon! {
    _mm_add_ps(a: __m128, b: __m128) -> __m128 = vaddq_f32(a, b);
    _mm_sub_ps(a: __m128, b: __m128) -> __m128 = vsubq_f32(a, b);
    _mm_mul_ps(a: __m128, b: __m128) -> __m128 = vmulq_f32(a, b);
    _mm_xor_ps(a: __m128, b: __m128) -> __m128 = vreinterpretq_f32_u32(veorq_u32(vreinterpretq_u32_f32(a), vreinterpretq_u32_f32(b)));
    _mm_set1_ps(a: f32) -> __m128 = vdupq_n_f32(a);
    _mm_setr_ps(a: f32, b: f32, c: f32, d: f32) -> __m128 = vld1q_f32([a, b, c, d].as_ptr());
    _mm_loadu_ps(at: *const f32) -> __m128 = vld1q_f32(at);
    _mm_storeu_ps(at: *mut f32, v: __m128) -> () = vst1q_f32(at, v);
    _mm_unpacklo_ps(a: __m128, b: __m128) -> __m128 = vzip1q_f32(a, b);
    _mm_unpackhi_ps(a: __m128, b: __m128) -> __m128 = vzip2q_f32(a, b);
    _mm_movelh_ps(a: __m128, b: __m128) -> __m128 = vcombine_f32(vget_low_f32(a), vget_low_f32(b));
    _mm_movehl_ps(a: __m128, b: __m128) -> __m128 = vcombine_f32(vget_high_f32(b), vget_high_f32(a));
    _mm_castpd_ps(a: __m128d) -> __m128 = vreinterpretq_f32_f64(a);
    // (By way of floats: eight bytes at a place that need only fit a float.)
    _mm_load_sd(at: *const f64) -> __m128d = vreinterpretq_f64_f32(vcombine_f32(vld1_f32(at.cast()), vdup_n_f32(0.0)));
    _mm_loadh_pd(a: __m128d, at: *const f64) -> __m128d = vreinterpretq_f64_f32(vcombine_f32(vget_low_f32(vreinterpretq_f32_f64(a)), vld1_f32(at.cast())));
}

/// The first two of `a` that `HOW` names, then the two of `b`.
#[inline(always)]
pub(crate) unsafe fn _mm_shuffle_ps<const HOW: i32>(a: __m128, b: __m128) -> __m128 {
    const {
        assert!(matches!(
            HOW,
            0b10_11_00_01 | 0b10_10_00_00 | 0b11_11_01_01 | 0b11_10_01_00 | 0b10_00_10_00 | 0b11_01_11_01 | 0b01_11_01_11 | 0b10_11_10_11 | 0b00_01_10_11
        ))
    };
    match HOW {
        0b11_10_01_00 => vcombine_f32(vget_low_f32(a), vget_high_f32(b)),
        0b10_00_10_00 => vuzp1q_f32(a, b),
        0b11_01_11_01 => vuzp2q_f32(a, b),
        0b01_11_01_11 => vrev64q_f32(vuzp2q_f32(a, b)),
        0b10_11_10_11 => vrev64q_f32(vcombine_f32(vget_high_f32(a), vget_high_f32(b))),
        0b10_11_00_01 => vrev64q_f32(vcombine_f32(vget_low_f32(a), vget_high_f32(b))),
        0b10_10_00_00 => {
            let v = vcombine_f32(vget_low_f32(a), vget_high_f32(b));
            vtrn1q_f32(v, v)
        }
        0b11_11_01_01 => {
            let v = vcombine_f32(vget_low_f32(a), vget_high_f32(b));
            vtrn2q_f32(v, v)
        }
        _ => {
            let v = vrev64q_f32(vcombine_f32(vget_low_f32(b), vget_high_f32(a)));
            vextq_f32::<2>(v, v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every shuffle, movement and load against what Intel says of it, of eight different numbers.
    #[test]
    fn the_names_do_what_they_say() {
        // SAFETY: NEON; four floats read and written.
        unsafe {
            let (x, y) = ([0f32, 1.0, 2.0, 3.0], [4f32, 5.0, 6.0, 7.0]);
            let (a, b) = (_mm_loadu_ps(x.as_ptr()), _mm_setr_ps(y[0], y[1], y[2], y[3]));
            let of = |v: __m128| {
                let mut to = [0f32; 4];
                _mm_storeu_ps(to.as_mut_ptr(), v);
                to
            };
            macro_rules! shuffles {
                ($($how:literal)*) => {
                    $({
                        let at = |k: usize| ($how >> (2 * k) & 3) as usize;
                        assert_eq!(of(_mm_shuffle_ps::<$how>(a, b)), [x[at(0)], x[at(1)], y[at(2)], y[at(3)]], "{:#010b}", $how);
                    })*
                };
            }
            shuffles!(0b10_11_00_01 0b10_10_00_00 0b11_11_01_01 0b11_10_01_00 0b10_00_10_00 0b11_01_11_01 0b01_11_01_11 0b10_11_10_11 0b00_01_10_11);
            assert_eq!(of(_mm_unpacklo_ps(a, b)), [0.0, 4.0, 1.0, 5.0]);
            assert_eq!(of(_mm_unpackhi_ps(a, b)), [2.0, 6.0, 3.0, 7.0]);
            assert_eq!(of(_mm_movelh_ps(a, b)), [0.0, 1.0, 4.0, 5.0]);
            assert_eq!(of(_mm_movehl_ps(a, b)), [6.0, 7.0, 2.0, 3.0]);
            let low = _mm_load_sd(x[1..].as_ptr().cast());
            assert_eq!(of(_mm_castpd_ps(low)), [1.0, 2.0, 0.0, 0.0]);
            assert_eq!(of(_mm_castpd_ps(_mm_loadh_pd(low, y[1..].as_ptr().cast()))), [1.0, 2.0, 5.0, 6.0]);
            assert_eq!(of(_mm_xor_ps(a, _mm_set1_ps(-0.0))).map(f32::to_bits), x.map(|v| (-v).to_bits()));
        }
    }
}
