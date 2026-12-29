//! `VICTORY_SOUND_SSE`: the decoder's arithmetic for SSE2, which every x86-64
//! has. The scalar functions' operations in their order, on two doubles or
//! four floats at once: the same bits.

use std::arch::x86_64::*;

use super::{FRAME_SAMPLES, Rotations, to_i16_plain};

/// Two butterflies: `a + w·b`, `a - w·b`, as `butterfly_block` has them.
#[inline(always)]
fn two(a: (__m128d, __m128d), b: (__m128d, __m128d), w: (__m128d, __m128d)) -> ((__m128d, __m128d), (__m128d, __m128d)) {
    // SAFETY: SSE2 is every x86-64's.
    unsafe {
        let tr = _mm_sub_pd(_mm_mul_pd(b.0, w.0), _mm_mul_pd(b.1, w.1));
        let ti = _mm_add_pd(_mm_mul_pd(b.0, w.1), _mm_mul_pd(b.1, w.0));
        ((_mm_add_pd(a.0, tr), _mm_add_pd(a.1, ti)), (_mm_sub_pd(a.0, tr), _mm_sub_pd(a.1, ti)))
    }
}

/// `Rotations::butterflies`, the stages of 2 and 4 points in one pass. The points are a power of two, 4 or more.
fn butterflies(rotations: &Rotations, re: &mut [f64], im: &mut [f64]) {
    let m = re.len();
    assert!(m >= 4 && m.is_power_of_two() && im.len() == m);
    let (twr, twi) = (&rotations.twiddle_re[..m - 1], &rotations.twiddle_im[..m - 1]);
    // SAFETY: four points of each chunk, two of the stage of 4's twiddles (places 1 and 2 of m - 1 >= 3).
    unsafe {
        let first = (_mm_set1_pd(twr[0]), _mm_set1_pd(twi[0]));
        let second = (_mm_loadu_pd(twr[1..3].as_ptr()), _mm_loadu_pd(twi[1..3].as_ptr()));
        for (re, im) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
            let (r, i) = (re.as_mut_ptr(), im.as_mut_ptr());
            let (r01, r23) = (_mm_loadu_pd(r), _mm_loadu_pd(r.add(2)));
            let (i01, i23) = (_mm_loadu_pd(i), _mm_loadu_pd(i.add(2)));
            // Points 0 and 2 with 1 and 3.
            let (a, b) = two(
                (_mm_unpacklo_pd(r01, r23), _mm_unpacklo_pd(i01, i23)),
                (_mm_unpackhi_pd(r01, r23), _mm_unpackhi_pd(i01, i23)),
                first,
            );
            // 0 and 1 with 2 and 3.
            let (a, b) = two(
                (_mm_unpacklo_pd(a.0, b.0), _mm_unpacklo_pd(a.1, b.1)),
                (_mm_unpackhi_pd(a.0, b.0), _mm_unpackhi_pd(a.1, b.1)),
                second,
            );
            _mm_storeu_pd(r, a.0);
            _mm_storeu_pd(i, a.1);
            _mm_storeu_pd(r.add(2), b.0);
            _mm_storeu_pd(i.add(2), b.1);
        }
    }
    let mut len = 8;
    while len <= m {
        let half = len / 2;
        let (wr, wi) = (&twr[half - 1..][..half], &twi[half - 1..][..half]);
        for (re, im) in re.chunks_exact_mut(len).zip(im.chunks_exact_mut(len)) {
            let (r, i) = (re.as_mut_ptr(), im.as_mut_ptr());
            for k in (0..half).step_by(2) {
                // SAFETY: k + 2 <= half (4 or more, even); 2·half points of each, half twiddles.
                unsafe {
                    let w = (_mm_loadu_pd(wr.as_ptr().add(k)), _mm_loadu_pd(wi.as_ptr().add(k)));
                    let (ra, ia, rb, ib) = (r.add(k), i.add(k), r.add(half + k), i.add(half + k));
                    let (a, b) = two((_mm_loadu_pd(ra), _mm_loadu_pd(ia)), (_mm_loadu_pd(rb), _mm_loadu_pd(ib)), w);
                    _mm_storeu_pd(ra, a.0);
                    _mm_storeu_pd(ia, a.1);
                    _mm_storeu_pd(rb, b.0);
                    _mm_storeu_pd(ib, b.1);
                }
            }
        }
        len <<= 1;
    }
}

/// Four floats, last first.
#[inline(always)]
fn reversed(v: __m128) -> __m128 {
    // SAFETY: SSE2.
    unsafe { _mm_shuffle_ps::<0b00_01_10_11>(v, v) }
}

/// `imdct_half` with its size's tables.
pub(super) fn imdct_half(input: &[f32], out: &mut [f32], scale: f32, rotations: &Rotations) {
    let n = input.len();
    let m = n / 2;
    assert!(m >= 4 && n <= FRAME_SAMPLES && n % 8 == 0 && out.len() == n);
    let (pre_re, pre_im) = (&rotations.pre_re[..m], &rotations.pre_im[..m]);
    let (post_re, post_im) = (&rotations.post_re[..m], &rotations.post_im[..m]);
    let mut points = [0f64; FRAME_SAMPLES];
    let (re, im) = points[..n].split_at_mut(m);
    for (k, to) in rotations.reversed[..m].as_chunks::<2>().0.iter().enumerate() {
        let k = 2 * k;
        let to = to.map(usize::from);
        assert!(to[0] < m && to[1] < m);
        // SAFETY: k + 2 <= m, so 2·k + 4 <= n; the places written were asked for above.
        unsafe {
            let front = _mm_loadu_ps(input.as_ptr().add(2 * k));
            let back = _mm_loadu_ps(input.as_ptr().add(n - 4 - 2 * k));
            let a = _mm_cvtps_pd(_mm_shuffle_ps::<0b10_00_10_00>(front, front));
            let b = _mm_cvtps_pd(_mm_shuffle_ps::<0b01_11_01_11>(back, back));
            let (c, s) = (_mm_loadu_pd(pre_re.as_ptr().add(k)), _mm_loadu_pd(pre_im.as_ptr().add(k)));
            let r = _mm_sub_pd(_mm_mul_pd(a, c), _mm_mul_pd(b, s));
            let i = _mm_add_pd(_mm_mul_pd(a, s), _mm_mul_pd(b, c));
            _mm_storel_pd(re.as_mut_ptr().add(to[0]), r);
            _mm_storeh_pd(re.as_mut_ptr().add(to[1]), r);
            _mm_storel_pd(im.as_mut_ptr().add(to[0]), i);
            _mm_storeh_pd(im.as_mut_ptr().add(to[1]), i);
        }
    }
    butterflies(rotations, re, im);
    // Point k's two samples: `out[2k]` and `out[n - 1 - 2k]`, each in its own row first.
    let (mut fronts, mut backs) = ([0f32; FRAME_SAMPLES / 2], [0f32; FRAME_SAMPLES / 2]);
    for k in (0..m).step_by(4) {
        // SAFETY: k + 4 <= m, which is a multiple of 4 and no more than half a frame.
        unsafe {
            let of = |k: usize| {
                let (r, i) = (_mm_loadu_pd(re.as_ptr().add(k)), _mm_loadu_pd(im.as_ptr().add(k)));
                let (c, s) = (_mm_loadu_pd(post_re.as_ptr().add(k)), _mm_loadu_pd(post_im.as_ptr().add(k)));
                let wr = _mm_sub_pd(_mm_mul_pd(r, c), _mm_mul_pd(i, s));
                let wi = _mm_add_pd(_mm_mul_pd(r, s), _mm_mul_pd(i, c));
                (_mm_cvtpd_ps(wr), _mm_cvtpd_ps(wi))
            };
            let ((r0, i0), (r1, i1)) = (of(k), of(k + 2));
            let scale = _mm_set1_ps(scale);
            let i = _mm_xor_ps(_mm_movelh_ps(i0, i1), _mm_set1_ps(-0.0));
            _mm_storeu_ps(fronts.as_mut_ptr().add(k), _mm_mul_ps(i, scale));
            _mm_storeu_ps(backs.as_mut_ptr().add(k), _mm_mul_ps(_mm_movelh_ps(r0, r1), scale));
        }
    }
    let rows = fronts[..m].as_chunks::<4>().0.iter().zip(backs[..m].as_chunks::<4>().0.iter().rev());
    for (out, (front, back)) in out.as_chunks_mut::<8>().0.iter_mut().zip(rows) {
        // SAFETY: four floats read of each, eight written.
        unsafe {
            let (front, back) = (_mm_loadu_ps(front.as_ptr()), reversed(_mm_loadu_ps(back.as_ptr())));
            _mm_storeu_ps(out.as_mut_ptr(), _mm_unpacklo_ps(front, back));
            _mm_storeu_ps(out.as_mut_ptr().add(4), _mm_unpackhi_ps(front, back));
        }
    }
}

/// `window_overlap` for a block of a multiple of 8.
pub(super) fn window_overlap(block: &mut [f32], window: &[f32]) {
    let half = block.len() / 2;
    assert!(half % 4 == 0 && window.len() == 2 * half);
    let (left, right) = block.split_at_mut(half);
    let (rising, falling) = window.split_at(half);
    let left = left.as_chunks_mut::<4>().0.iter_mut().zip(right.as_chunks_mut::<4>().0.iter_mut().rev());
    let sines = rising.as_chunks::<4>().0.iter().zip(falling.as_chunks::<4>().0.iter().rev());
    for ((left, right), (wi, wj)) in left.zip(sines) {
        // SAFETY: four floats of each.
        unsafe {
            let (s0, s1) = (_mm_loadu_ps(left.as_ptr()), reversed(_mm_loadu_ps(right.as_ptr())));
            let (wi, wj) = (_mm_loadu_ps(wi.as_ptr()), reversed(_mm_loadu_ps(wj.as_ptr())));
            _mm_storeu_ps(left.as_mut_ptr(), _mm_sub_ps(_mm_mul_ps(s0, wj), _mm_mul_ps(s1, wi)));
            let end = _mm_add_ps(_mm_mul_ps(s0, wi), _mm_mul_ps(s1, wj));
            _mm_storeu_ps(right.as_mut_ptr(), reversed(end));
        }
    }
}

/// `to_i16_plain` of eight: rounded half away from zero, what is past 16 bits at their ends, no number 0.
/// After WinMac 03c87e1b (`pack_sse2`, crates/winmac-formats/src/xma.rs; GPL-3.0-or-later).
#[inline(always)]
fn samples(v: &[f32; 8]) -> __m128i {
    // SAFETY: SSE2; eight floats.
    unsafe {
        let four = |x: __m128| {
            let size = _mm_mul_ps(_mm_andnot_ps(_mm_set1_ps(-0.0), x), _mm_set1_ps(32768.0));
            // (`max` gives its second where the first is no number.)
            let size = _mm_min_ps(_mm_max_ps(size, _mm_setzero_ps()), _mm_set1_ps(32768.0));
            let whole = _mm_cvttps_epi32(size);
            let up = _mm_cmpge_ps(_mm_sub_ps(size, _mm_cvtepi32_ps(whole)), _mm_set1_ps(0.5));
            let whole = _mm_sub_epi32(whole, _mm_castps_si128(up));
            let sign = _mm_srai_epi32::<31>(_mm_castps_si128(x));
            _mm_sub_epi32(_mm_xor_si128(whole, sign), sign)
        };
        _mm_packs_epi32(four(_mm_loadu_ps(v.as_ptr())), four(_mm_loadu_ps(v.as_ptr().add(4))))
    }
}

/// One channel, or two of one length interleaved, appended to `out` as 16-bit samples.
pub(super) fn append(left: &[f32], right: Option<&[f32]>, out: &mut Vec<i16>) {
    let at = out.len();
    let (eights, rest) = left.as_chunks::<8>();
    let Some(right) = right else {
        out.resize(at + left.len(), 0);
        let (to, last) = out[at..].as_chunks_mut::<8>();
        for (to, v) in to.iter_mut().zip(eights) {
            // SAFETY: eight samples.
            unsafe { _mm_storeu_si128(to.as_mut_ptr().cast(), samples(v)) };
        }
        last.iter_mut().zip(rest).for_each(|(to, &v)| *to = to_i16_plain(v));
        return;
    };
    assert_eq!(left.len(), right.len());
    out.resize(at + 2 * left.len(), 0);
    let (right, right_rest) = right.as_chunks::<8>();
    let (to, last) = out[at..].as_chunks_mut::<16>();
    for (to, (l, r)) in to.iter_mut().zip(eights.iter().zip(right)) {
        let (l, r) = (samples(l), samples(r));
        // SAFETY: sixteen samples.
        unsafe {
            _mm_storeu_si128(to.as_mut_ptr().cast(), _mm_unpacklo_epi16(l, r));
            _mm_storeu_si128(to.as_mut_ptr().add(8).cast(), _mm_unpackhi_epi16(l, r));
        }
    }
    for (to, (&l, &r)) in last.as_chunks_mut::<2>().0.iter_mut().zip(rest.iter().zip(right_rest)) {
        *to = [to_i16_plain(l), to_i16_plain(r)];
    }
}
