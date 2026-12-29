//! `VICTORY_SOUND_SSE` in the native ARM64 build: `sse`'s functions for NEON,
//! which every ARM64 has. The scalar functions' operations in their order, on
//! two doubles or four floats at once: the same bits. So no multiplication is
//! fused with an addition (`vfmaq`, `vmlaq`): the scalar code does not either.

use std::arch::aarch64::*;

use super::{FRAME_SAMPLES, Rotations, to_i16_plain};

type Pair = (float64x2_t, float64x2_t);

/// Two butterflies: `a + w·b`, `a - w·b`, as `butterfly_block` has them.
#[inline(always)]
fn two(a: Pair, b: Pair, w: Pair) -> (Pair, Pair) {
    // SAFETY: NEON is every ARM64's.
    unsafe {
        let tr = vsubq_f64(vmulq_f64(b.0, w.0), vmulq_f64(b.1, w.1));
        let ti = vaddq_f64(vmulq_f64(b.0, w.1), vmulq_f64(b.1, w.0));
        ((vaddq_f64(a.0, tr), vaddq_f64(a.1, ti)), (vsubq_f64(a.0, tr), vsubq_f64(a.1, ti)))
    }
}

/// `Rotations::butterflies`, the stages of 2 and 4 points in one pass. The points are a power of two, 4 or more.
fn butterflies(rotations: &Rotations, re: &mut [f64], im: &mut [f64]) {
    let m = re.len();
    assert!(m >= 4 && m.is_power_of_two() && im.len() == m);
    let (twr, twi) = (&rotations.twiddle_re[..m - 1], &rotations.twiddle_im[..m - 1]);
    // SAFETY: four points of each chunk, two of the stage of 4's twiddles (places 1 and 2 of m - 1 >= 3).
    unsafe {
        let first = (vdupq_n_f64(twr[0]), vdupq_n_f64(twi[0]));
        let second = (vld1q_f64(twr[1..3].as_ptr()), vld1q_f64(twi[1..3].as_ptr()));
        for (re, im) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
            let (r, i) = (re.as_mut_ptr(), im.as_mut_ptr());
            let (r01, r23) = (vld1q_f64(r), vld1q_f64(r.add(2)));
            let (i01, i23) = (vld1q_f64(i), vld1q_f64(i.add(2)));
            // Points 0 and 2 with 1 and 3.
            let (a, b) = two((vzip1q_f64(r01, r23), vzip1q_f64(i01, i23)), (vzip2q_f64(r01, r23), vzip2q_f64(i01, i23)), first);
            // 0 and 1 with 2 and 3.
            let (a, b) = two((vzip1q_f64(a.0, b.0), vzip1q_f64(a.1, b.1)), (vzip2q_f64(a.0, b.0), vzip2q_f64(a.1, b.1)), second);
            vst1q_f64(r, a.0);
            vst1q_f64(i, a.1);
            vst1q_f64(r.add(2), b.0);
            vst1q_f64(i.add(2), b.1);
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
                    let w = (vld1q_f64(wr.as_ptr().add(k)), vld1q_f64(wi.as_ptr().add(k)));
                    let (ra, ia, rb, ib) = (r.add(k), i.add(k), r.add(half + k), i.add(half + k));
                    let (a, b) = two((vld1q_f64(ra), vld1q_f64(ia)), (vld1q_f64(rb), vld1q_f64(ib)), w);
                    vst1q_f64(ra, a.0);
                    vst1q_f64(ia, a.1);
                    vst1q_f64(rb, b.0);
                    vst1q_f64(ib, b.1);
                }
            }
        }
        len <<= 1;
    }
}

/// Four floats, last first.
#[inline(always)]
fn reversed(v: float32x4_t) -> float32x4_t {
    // SAFETY: NEON.
    unsafe {
        let v = vrev64q_f32(v);
        vextq_f32::<2>(v, v)
    }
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
            let front = vld1q_f32(input.as_ptr().add(2 * k));
            let back = vld1q_f32(input.as_ptr().add(n - 4 - 2 * k));
            // Places 0 and 2 of the front, 3 and 1 of the back.
            let a = vcvt_f64_f32(vget_low_f32(vuzp1q_f32(front, front)));
            let b = vcvt_f64_f32(vrev64_f32(vget_low_f32(vuzp2q_f32(back, back))));
            let (c, s) = (vld1q_f64(pre_re.as_ptr().add(k)), vld1q_f64(pre_im.as_ptr().add(k)));
            let r = vsubq_f64(vmulq_f64(a, c), vmulq_f64(b, s));
            let i = vaddq_f64(vmulq_f64(a, s), vmulq_f64(b, c));
            vst1q_lane_f64::<0>(re.as_mut_ptr().add(to[0]), r);
            vst1q_lane_f64::<1>(re.as_mut_ptr().add(to[1]), r);
            vst1q_lane_f64::<0>(im.as_mut_ptr().add(to[0]), i);
            vst1q_lane_f64::<1>(im.as_mut_ptr().add(to[1]), i);
        }
    }
    butterflies(rotations, re, im);
    // Point k's two samples: `out[2k]` and `out[n - 1 - 2k]`, each in its own row first.
    let (mut fronts, mut backs) = ([0f32; FRAME_SAMPLES / 2], [0f32; FRAME_SAMPLES / 2]);
    for k in (0..m).step_by(4) {
        // SAFETY: k + 4 <= m, which is a multiple of 4 and no more than half a frame.
        unsafe {
            let of = |k: usize| {
                let (r, i) = (vld1q_f64(re.as_ptr().add(k)), vld1q_f64(im.as_ptr().add(k)));
                let (c, s) = (vld1q_f64(post_re.as_ptr().add(k)), vld1q_f64(post_im.as_ptr().add(k)));
                let wr = vsubq_f64(vmulq_f64(r, c), vmulq_f64(i, s));
                let wi = vaddq_f64(vmulq_f64(r, s), vmulq_f64(i, c));
                (vcvt_f32_f64(wr), vcvt_f32_f64(wi))
            };
            let ((r0, i0), (r1, i1)) = (of(k), of(k + 2));
            let scale = vdupq_n_f32(scale);
            vst1q_f32(fronts.as_mut_ptr().add(k), vmulq_f32(vnegq_f32(vcombine_f32(i0, i1)), scale));
            vst1q_f32(backs.as_mut_ptr().add(k), vmulq_f32(vcombine_f32(r0, r1), scale));
        }
    }
    let rows = fronts[..m].as_chunks::<4>().0.iter().zip(backs[..m].as_chunks::<4>().0.iter().rev());
    for (out, (front, back)) in out.as_chunks_mut::<8>().0.iter_mut().zip(rows) {
        // SAFETY: four floats read of each, eight written.
        unsafe {
            let (front, back) = (vld1q_f32(front.as_ptr()), reversed(vld1q_f32(back.as_ptr())));
            vst1q_f32(out.as_mut_ptr(), vzip1q_f32(front, back));
            vst1q_f32(out.as_mut_ptr().add(4), vzip2q_f32(front, back));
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
            let (s0, s1) = (vld1q_f32(left.as_ptr()), reversed(vld1q_f32(right.as_ptr())));
            let (wi, wj) = (vld1q_f32(wi.as_ptr()), reversed(vld1q_f32(wj.as_ptr())));
            vst1q_f32(left.as_mut_ptr(), vsubq_f32(vmulq_f32(s0, wj), vmulq_f32(s1, wi)));
            let end = vaddq_f32(vmulq_f32(s0, wi), vmulq_f32(s1, wj));
            vst1q_f32(right.as_mut_ptr(), reversed(end));
        }
    }
}

/// `to_i16_plain` of eight: rounded half away from zero, what is past 16 bits at their ends, no number 0: what
/// `fcvtas` and the narrowing that saturates do.
#[inline(always)]
fn samples(v: &[f32; 8]) -> int16x8_t {
    // SAFETY: NEON; eight floats.
    unsafe {
        let four = |x: float32x4_t| vqmovn_s32(vcvtaq_s32_f32(vmulq_f32(x, vdupq_n_f32(32768.0))));
        vcombine_s16(four(vld1q_f32(v.as_ptr())), four(vld1q_f32(v.as_ptr().add(4))))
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
            unsafe { vst1q_s16(to.as_mut_ptr(), samples(v)) };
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
            vst1q_s16(to.as_mut_ptr(), vzip1q_s16(l, r));
            vst1q_s16(to.as_mut_ptr().add(8), vzip2q_s16(l, r));
        }
    }
    for (to, (&l, &r)) in last.as_chunks_mut::<2>().0.iter_mut().zip(rest.iter().zip(right_rest)) {
        *to = [to_i16_plain(l), to_i16_plain(r)];
    }
}
