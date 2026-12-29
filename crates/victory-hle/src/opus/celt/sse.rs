//! The inverse transform's steps for SSE2, which every x86-64 has: the
//! scalar functions of `kiss_fft.rs` and `mdct.rs`, their operations in their
//! order, on two complex numbers or four floats at once. What a sum's sign
//! says is put on the number (`x - y` is `x + -y` to the bit), so nothing is
//! rounded another way.
//!
//! ZverDVD's own (GPL-3.0-or-later), after the crate's scalar functions
//! (BSD-3-Clause).

use super::kiss_fft::KissCpx;
#[cfg(target_arch = "arm64ec")]
use crate::neon_sse::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

/// Signs to put on (real, imaginary, real, imaginary).
#[inline(always)]
unsafe fn signs(a: f32, b: f32, c: f32, d: f32) -> __m128 {
    _mm_setr_ps(a, b, c, d)
}

/// (-, +, -, +): on a swapped product's halves, or on `i·x` for `x` swapped.
#[inline(always)]
unsafe fn minus_plus() -> __m128 {
    signs(-0.0, 0.0, -0.0, 0.0)
}

#[inline(always)]
unsafe fn plus_minus() -> __m128 {
    signs(0.0, -0.0, 0.0, -0.0)
}

#[inline(always)]
unsafe fn load(at: *const KissCpx) -> __m128 {
    _mm_loadu_ps(at.cast())
}

#[inline(always)]
unsafe fn store(at: *mut KissCpx, v: __m128) {
    _mm_storeu_ps(at.cast(), v)
}

/// Two twiddles, `step` apart.
#[inline(always)]
unsafe fn twiddles_of(twiddles: *const KissCpx, at: usize, step: usize) -> __m128 {
    let low = _mm_load_sd(twiddles.add(at).cast());
    _mm_castpd_ps(_mm_loadh_pd(low, twiddles.add(at + step).cast()))
}

/// Real and imaginary changed over.
#[inline(always)]
unsafe fn swap(v: __m128) -> __m128 {
    _mm_shuffle_ps::<0b10_11_00_01>(v, v)
}

/// `c_mul` of each: (a.r·b.r - a.i·b.i, a.r·b.i + a.i·b.r).
#[inline(always)]
unsafe fn mul(a: __m128, b: __m128) -> __m128 {
    let re = _mm_mul_ps(_mm_shuffle_ps::<0b10_10_00_00>(a, a), b);
    let im = _mm_mul_ps(_mm_shuffle_ps::<0b11_11_01_01>(a, a), swap(b));
    _mm_add_ps(re, _mm_xor_ps(im, minus_plus()))
}

/// `kf_bfly2` for `m` = 4: `n` groups of eight.
pub(super) fn bfly2_m4(fout: &mut [KissCpx], n: usize) {
    let tw = std::f32::consts::FRAC_1_SQRT_2;
    for group in fout[..n * 8].chunks_exact_mut(8) {
        let p = group.as_mut_ptr();
        // SAFETY: eight complex numbers from `p`.
        unsafe {
            let (a0, a1) = (load(p), load(p.add(2)));
            let (b0, b1) = (load(p.add(4)), load(p.add(6)));
            // The first of b0 as it is; the second (r + i, i - r)·tw.
            let turned = _mm_mul_ps(_mm_add_ps(b0, _mm_xor_ps(swap(b0), plus_minus())), _mm_set1_ps(tw));
            let t0 = _mm_shuffle_ps::<0b11_10_01_00>(b0, turned);
            // The first of b1 as (i, -r); the second (i - r, -(i + r))·tw.
            let swapped = swap(b1);
            let first = _mm_xor_ps(swapped, plus_minus());
            let sums = _mm_add_ps(swapped, _mm_xor_ps(b1, minus_plus()));
            let second = _mm_mul_ps(_mm_xor_ps(sums, plus_minus()), _mm_set1_ps(tw));
            let t1 = _mm_shuffle_ps::<0b11_10_01_00>(first, second);
            store(p.add(4), _mm_sub_ps(a0, t0));
            store(p.add(6), _mm_sub_ps(a1, t1));
            store(p, _mm_add_ps(a0, t0));
            store(p.add(2), _mm_add_ps(a1, t1));
        }
    }
}

/// `kf_bfly4_m1_scalar`: `n` groups of four without twiddles.
pub(super) fn bfly4_m1(fout: &mut [KissCpx], n: usize) {
    for group in fout[..n * 4].chunks_exact_mut(4) {
        let p = group.as_mut_ptr();
        // SAFETY: four complex numbers from `p`.
        unsafe {
            let (a, b) = (load(p), load(p.add(2)));
            let (sum, diff) = (_mm_add_ps(a, b), _mm_sub_ps(a, b));
            // (sum02 + sum13, sum02 - sum13).
            let even = _mm_add_ps(
                _mm_movelh_ps(sum, sum),
                _mm_xor_ps(_mm_movehl_ps(sum, sum), signs(0.0, 0.0, -0.0, -0.0)),
            );
            // diff02 with (i, -r) of diff13 added, and taken away.
            let turned = _mm_shuffle_ps::<0b10_11_10_11>(diff, diff);
            let odd = _mm_add_ps(_mm_movelh_ps(diff, diff), _mm_xor_ps(turned, signs(0.0, -0.0, -0.0, 0.0)));
            store(p, _mm_movelh_ps(even, odd));
            store(p.add(2), _mm_movehl_ps(odd, even));
        }
    }
}

/// Two butterflies of four, their inputs' twiddles already on: outputs 0 to 3.
#[inline(always)]
unsafe fn four(f: __m128, s0: __m128, s1: __m128, s2: __m128) -> [__m128; 4] {
    let s5 = _mm_sub_ps(f, s1);
    let f = _mm_add_ps(f, s1);
    let (s3, s4) = (_mm_add_ps(s0, s2), _mm_sub_ps(s0, s2));
    let turned = _mm_xor_ps(swap(s4), plus_minus());
    [_mm_add_ps(f, s3), _mm_add_ps(s5, turned), _mm_sub_ps(f, s3), _mm_sub_ps(s5, turned)]
}

/// `kf_bfly4` for an even `m`.
pub(super) fn bfly4(fout: &mut [KissCpx], fstride: usize, twiddles: &[KissCpx], m: usize, n: usize, mm: usize) {
    assert!(m >= 2 && m % 2 == 0 && 3 * (m - 1) * fstride < twiddles.len());
    let tw = twiddles.as_ptr();
    for i in 0..n {
        let p = fout[i * mm..][..4 * m].as_mut_ptr();
        for j in (0..m).step_by(2) {
            // SAFETY: j + 1 < m; 4·m numbers from `p`, the twiddles' last asked for above.
            unsafe {
                let p = p.add(j);
                let out = four(
                    load(p),
                    mul(load(p.add(m)), twiddles_of(tw, j * fstride, fstride)),
                    mul(load(p.add(2 * m)), twiddles_of(tw, 2 * j * fstride, 2 * fstride)),
                    mul(load(p.add(3 * m)), twiddles_of(tw, 3 * j * fstride, 3 * fstride)),
                );
                for (k, v) in out.into_iter().enumerate() {
                    store(p.add(k * m), v);
                }
            }
        }
    }
}

/// `kf_bfly3` for an even `m`.
pub(super) fn bfly3(fout: &mut [KissCpx], fstride: usize, twiddles: &[KissCpx], m: usize, n: usize, mm: usize) {
    assert!(m >= 2 && m % 2 == 0 && 2 * (m - 1) * fstride < twiddles.len());
    let tw = twiddles.as_ptr();
    let epi3_i: f32 = -0.866_025_4;
    for i in 0..n {
        let p = fout[i * mm..][..3 * m].as_mut_ptr();
        for j in (0..m).step_by(2) {
            // SAFETY: as in `bfly4`.
            unsafe {
                let p = p.add(j);
                let f = load(p);
                let s1 = mul(load(p.add(m)), twiddles_of(tw, j * fstride, fstride));
                let s2 = mul(load(p.add(2 * m)), twiddles_of(tw, 2 * j * fstride, 2 * fstride));
                let (s3, s0) = (_mm_add_ps(s1, s2), _mm_sub_ps(s1, s2));
                let half = _mm_sub_ps(f, _mm_mul_ps(s3, _mm_set1_ps(0.5)));
                // (-i, r) of what is scaled.
                let turned = _mm_xor_ps(swap(_mm_mul_ps(s0, _mm_set1_ps(epi3_i))), minus_plus());
                store(p, _mm_add_ps(f, s3));
                store(p.add(m), _mm_add_ps(half, turned));
                store(p.add(2 * m), _mm_sub_ps(half, turned));
            }
        }
    }
}

/// `kf_bfly5` for an even `m`.
pub(super) fn bfly5(fout: &mut [KissCpx], fstride: usize, twiddles: &[KissCpx], m: usize, n: usize, mm: usize) {
    assert!(m >= 2 && m % 2 == 0 && 4 * (m - 1) * fstride < twiddles.len());
    let tw = twiddles.as_ptr();
    let (ya_r, ya_i) = (0.309_017f32, -0.95105652f32);
    let (yb_r, yb_i) = (-0.809_017f32, -0.58778525f32);
    for i in 0..n {
        let p = fout[i * mm..][..5 * m].as_mut_ptr();
        for j in (0..m).step_by(2) {
            // SAFETY: as in `bfly4`.
            unsafe {
                let p = p.add(j);
                let (ya_r, ya_i) = (_mm_set1_ps(ya_r), _mm_set1_ps(ya_i));
                let (yb_r, yb_i) = (_mm_set1_ps(yb_r), _mm_set1_ps(yb_i));
                let at = |k: usize| mul(load(p.add(k * m)), twiddles_of(tw, k * j * fstride, k * fstride));
                let s0 = load(p);
                let (s1, s2, s3, s4) = (at(1), at(2), at(3), at(4));
                let (s7, s10) = (_mm_add_ps(s1, s4), _mm_sub_ps(s1, s4));
                let (s8, s9) = (_mm_add_ps(s2, s3), _mm_sub_ps(s2, s3));
                let s5 = _mm_add_ps(_mm_add_ps(s0, _mm_mul_ps(s7, ya_r)), _mm_mul_ps(s8, yb_r));
                let s11 = _mm_add_ps(_mm_add_ps(s0, _mm_mul_ps(s7, yb_r)), _mm_mul_ps(s8, ya_r));
                // (i·a + i·b, -(r·a + r·b)).
                let s6 = _mm_xor_ps(
                    _mm_add_ps(_mm_mul_ps(swap(s10), ya_i), _mm_mul_ps(swap(s9), yb_i)),
                    plus_minus(),
                );
                // (i9·ya - i10·yb, r10·yb - r9·ya): the signs on the products, for a difference of nothing is +0.
                let s12 = _mm_sub_ps(
                    _mm_xor_ps(_mm_mul_ps(swap(s9), ya_i), plus_minus()),
                    _mm_xor_ps(_mm_mul_ps(swap(s10), yb_i), plus_minus()),
                );
                store(p, _mm_add_ps(_mm_add_ps(s0, s7), s8));
                store(p.add(m), _mm_sub_ps(s5, s6));
                store(p.add(4 * m), _mm_add_ps(s5, s6));
                store(p.add(2 * m), _mm_add_ps(s11, s12));
                store(p.add(3 * m), _mm_sub_ps(s11, s12));
            }
        }
    }
}

/// Four floats, last first.
#[inline(always)]
unsafe fn reversed(v: __m128) -> __m128 {
    _mm_shuffle_ps::<0b00_01_10_11>(v, v)
}

/// `mdct_backward_pre_rotation_scalar`. `n4` is a multiple of 4.
pub(super) fn pre_rotation(input: &[f32], f2: &mut [KissCpx], trig: &[f32], bitrev: &[i16], n4: usize, n2: usize, stride: usize) {
    assert!(n4 % 4 == 0 && n2 == 2 * n4 && stride >= 1 && input.len() > stride * (n2 - 1));
    let (t0, t1) = trig[..2 * n4].split_at(n4);
    let bitrev = &bitrev[..n4];
    for i in (0..n4).step_by(4) {
        let mut out = [KissCpx { r: 0.0, i: 0.0 }; 4];
        // SAFETY: the places read are those the scalar way reads, in `input` as asked above; four of each table.
        unsafe {
            let (x1, x2) = if stride == 1 {
                let p = input.as_ptr().add(2 * i);
                let q = input.as_ptr().add(n2 - 8 - 2 * i);
                (
                    _mm_shuffle_ps::<0b10_00_10_00>(_mm_loadu_ps(p), _mm_loadu_ps(p.add(4))),
                    // n2 - 1 - 2·i first, and down by two.
                    _mm_shuffle_ps::<0b01_11_01_11>(_mm_loadu_ps(q.add(4)), _mm_loadu_ps(q)),
                )
            } else {
                let x = |at: usize| *input.get_unchecked(stride * at);
                (
                    _mm_setr_ps(x(2 * i), x(2 * i + 2), x(2 * i + 4), x(2 * i + 6)),
                    _mm_setr_ps(x(n2 - 1 - 2 * i), x(n2 - 3 - 2 * i), x(n2 - 5 - 2 * i), x(n2 - 7 - 2 * i)),
                )
            };
            let (t0, t1) = (_mm_loadu_ps(t0.as_ptr().add(i)), _mm_loadu_ps(t1.as_ptr().add(i)));
            let yr = _mm_add_ps(_mm_mul_ps(x2, t0), _mm_mul_ps(x1, t1));
            let yi = _mm_sub_ps(_mm_mul_ps(x1, t0), _mm_mul_ps(x2, t1));
            store(out.as_mut_ptr(), _mm_unpacklo_ps(yi, yr));
            store(out.as_mut_ptr().add(2), _mm_unpackhi_ps(yi, yr));
        }
        for (v, &to) in out.iter().zip(&bitrev[i..i + 4]) {
            f2[to as usize] = *v;
        }
    }
}

/// `mdct_backward_post_rotation_scalar`. Point `k` gives `yr` to `2·k` and `yi` to `n2 - 1 - 2·k`; four from the
/// front and the four that mirror them fill eight places at each end. `n4` is a multiple of 4.
pub(super) fn post_rotation(f2: &[KissCpx], trig: &[f32], output: &mut [f32], n4: usize, n2: usize, overlap2: usize) {
    assert!(n4 % 4 == 0 && n2 == 2 * n4);
    let f2 = &f2[..n4];
    let (t0, t1) = trig[..2 * n4].split_at(n4);
    let output = &mut output[overlap2..overlap2 + n2];
    let rotated = |k: usize| unsafe {
        // SAFETY: four points and four of each table from `k`.
        assert!(k + 4 <= n4);
        let (a, b) = (load(f2.as_ptr().add(k)), load(f2.as_ptr().add(k + 2)));
        let im = _mm_shuffle_ps::<0b10_00_10_00>(a, b);
        let re = _mm_shuffle_ps::<0b11_01_11_01>(a, b);
        let (t0, t1) = (_mm_loadu_ps(t0.as_ptr().add(k)), _mm_loadu_ps(t1.as_ptr().add(k)));
        (
            _mm_add_ps(_mm_mul_ps(re, t0), _mm_mul_ps(im, t1)),
            _mm_sub_ps(_mm_mul_ps(re, t1), _mm_mul_ps(im, t0)),
        )
    };
    let mut put = |k: usize, yr: __m128, yi: __m128| {
        let to = &mut output[2 * k..2 * k + 8];
        // SAFETY: eight floats.
        unsafe {
            let yi = reversed(yi);
            _mm_storeu_ps(to.as_mut_ptr(), _mm_unpacklo_ps(yr, yi));
            _mm_storeu_ps(to.as_mut_ptr().add(4), _mm_unpackhi_ps(yr, yi));
        }
    };
    let mut k = 0;
    while 2 * k + 8 <= n4 {
        let mirror = n4 - 4 - k;
        let (yr, yi) = rotated(k);
        let (mirror_yr, mirror_yi) = rotated(mirror);
        put(k, yr, mirror_yi);
        put(mirror, mirror_yr, yi);
        k += 4;
    }
    if 2 * k < n4 {
        // The four in the middle mirror themselves.
        let (yr, yi) = rotated(k);
        put(k, yr, yi);
    }
}

/// `mdct_tdac_scalar`.
pub(super) fn tdac(output: &mut [f32], window: &[f32], overlap: usize) {
    let half = overlap / 2;
    let (left, right) = output[..2 * half].split_at_mut(half);
    let (rising, falling) = window[..2 * half].split_at(half);
    let blocks = left
        .chunks_exact_mut(4)
        .zip(right.rchunks_exact_mut(4))
        .zip(rising.chunks_exact(4).zip(falling.rchunks_exact(4)));
    for ((left, right), (rising, falling)) in blocks {
        // SAFETY: four floats of each.
        unsafe {
            let (x2, x1) = (_mm_loadu_ps(left.as_ptr()), reversed(_mm_loadu_ps(right.as_ptr())));
            let (wp1, wp2) = (_mm_loadu_ps(rising.as_ptr()), reversed(_mm_loadu_ps(falling.as_ptr())));
            _mm_storeu_ps(left.as_mut_ptr(), _mm_sub_ps(_mm_mul_ps(x2, wp2), _mm_mul_ps(x1, wp1)));
            let end = _mm_add_ps(_mm_mul_ps(x2, wp1), _mm_mul_ps(x1, wp2));
            _mm_storeu_ps(right.as_mut_ptr(), reversed(end));
        }
    }
    for i in half / 4 * 4..half {
        let (x1, x2) = (right[half - 1 - i], left[i]);
        let (wp1, wp2) = (rising[i], falling[half - 1 - i]);
        left[i] = x2 * wp2 - x1 * wp1;
        right[half - 1 - i] = x2 * wp1 + x1 * wp2;
    }
}
