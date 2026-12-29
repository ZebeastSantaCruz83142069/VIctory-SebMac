//! Adaptive mid/side stereo on the encoder side (libopus `silk/stereo_LR_to_MS.c`,
//! `stereo_find_predictor.c` and `stereo_quant_pred.c`).
//!
//! SILK does not code left and right. It codes a mid channel plus a *predicted*
//! side channel: two prediction weights, one for a low-passed band and one for a
//! high-passed band, are sent per frame, and only what those weights fail to
//! predict is coded as the side channel. When the weights predict the side
//! signal well enough — an amplitude-panned source, or simply too little bitrate
//! to spare — the side channel is dropped entirely and `mid_only_flag` says so.
//!
//! The decoder half lives in [`crate::opus::silk::decode_indices`]; the two are exact
//! inverses, which is what [`stereo_tests`] checks.

use crate::opus::range_coder::RangeCoder;
use crate::opus::silk::define::*;
use crate::opus::silk::macros::*;
use crate::opus::silk::sigproc_fix::{silk_inner_prod_aligned_scale, silk_sum_sqr_shift};
use crate::opus::silk::structs::SilkStereoState;
use crate::opus::silk::tables::SILK_STEREO_PRED_QUANT_Q13;

/// Least-squares prediction gain of `y` from `x`, in Q13, plus the ratio of the
/// smoothed residual and basis norms in Q14 (libopus `silk_stereo_find_predictor`).
///
/// `mid_res_amp_q0` is the caller's smoothed `[mid_norm, residual_norm]` pair for
/// this band, updated in place.
fn silk_stereo_find_predictor(
    ratio_q14: &mut i32,
    x: &[i16],
    y: &[i16],
    mid_res_amp_q0: &mut [i32],
    length: usize,
    smooth_coef_q16: i32,
) -> i32 {
    let mut nrgx = 0;
    let mut scale1 = 0;
    let mut nrgy = 0;
    let mut scale2 = 0;
    silk_sum_sqr_shift(&mut nrgx, &mut scale1, x, length);
    silk_sum_sqr_shift(&mut nrgy, &mut scale2, y, length);

    // Bring both energies to a common, even scale: the inner product below is
    // taken at `scale`, and halving it for the norms needs it to divide by two.
    let mut scale = silk_max_int(scale1, scale2);
    scale += scale & 1;
    nrgy = silk_rshift32(nrgy, scale - scale2);
    nrgx = silk_max_int(silk_rshift32(nrgx, scale - scale1), 1);

    let corr = silk_inner_prod_aligned_scale(x, y, scale, length);
    let pred_q13 = silk_limit(silk_div32_varq(corr, nrgx, 13), -(1 << 14), 1 << 14);
    let pred2_q10 = silk_smulwb(pred_q13, pred_q13);

    // A large predictor means the stereo image is moving, so track it faster
    // than the nominal smoothing coefficient would.
    let smooth_coef_q16 = silk_max_int(smooth_coef_q16, pred2_q10.abs());
    debug_assert!(smooth_coef_q16 < 32768);

    let scale = silk_rshift(scale, 1);
    mid_res_amp_q0[0] = silk_smlawb(
        mid_res_amp_q0[0],
        silk_lshift(silk_sqrt_approx(nrgx), scale) - mid_res_amp_q0[0],
        smooth_coef_q16,
    );
    // Residual energy = nrgy - 2 * pred * corr + pred^2 * nrgx.
    nrgy = silk_sub_lshift32(nrgy, silk_smulwb(corr, pred_q13), 3 + 1);
    nrgy = silk_add_lshift32(nrgy, silk_smulwb(nrgx, pred2_q10), 6);
    mid_res_amp_q0[1] = silk_smlawb(
        mid_res_amp_q0[1],
        silk_lshift(silk_sqrt_approx(nrgy), scale) - mid_res_amp_q0[1],
        smooth_coef_q16,
    );

    *ratio_q14 = silk_limit(
        silk_div32_varq(mid_res_amp_q0[1], mid_res_amp_q0[0].max(1), 14),
        0,
        32767,
    );

    pred_q13
}

/// Quantize the two prediction weights and emit the index triples the bitstream
/// carries (libopus `silk_stereo_quant_pred`). `pred_q13` is replaced by the
/// quantized values, with the second subtracted from the first so the caller can
/// apply them directly.
/// Level `j` of the `STEREO_QUANT_SUB_STEPS` sub-steps between prediction-table
/// entries `i` and `i + 1`, in Q13.
///
/// The encoder searches these levels and the decoder reproduces the one the
/// encoder chose, so the two sides must agree exactly — any drift between them
/// corrupts the bitstream silently. Keep this the single definition instead of
/// transcribing the arithmetic on each side. (`stereo_tests::all_levels` is a
/// deliberately independent transcription, and is the oracle for this one.)
#[inline]
pub(crate) fn stereo_pred_level_q13(i: usize, j: i32) -> i32 {
    let low_q13 = SILK_STEREO_PRED_QUANT_Q13[i] as i32;
    // SILK_FIX_CONST(0.5 / STEREO_QUANT_SUB_STEPS, 16) = round(0.1 * 65536)
    let step_q13 = silk_smulwb(SILK_STEREO_PRED_QUANT_Q13[i + 1] as i32 - low_q13, 6554);
    silk_smlabb(low_q13, step_q13, 2 * j + 1)
}

pub fn silk_stereo_quant_pred(pred_q13: &mut [i32; 2], ix: &mut [[i8; 3]; 2]) {
    let mut quant_pred_q13 = 0;

    for n in 0..2 {
        // Walk the levels in order and stop at the first one that is worse than
        // its predecessor: the table is monotonic, so the error is unimodal and
        // the first upturn is the optimum.
        let mut err_min_q13 = i32::MAX;
        'levels: for i in 0..STEREO_QUANT_TAB_SIZE - 1 {
            for j in 0..STEREO_QUANT_SUB_STEPS {
                let lvl_q13 = stereo_pred_level_q13(i, j as i32);
                let err_q13 = (pred_q13[n] - lvl_q13).abs();
                if err_q13 < err_min_q13 {
                    err_min_q13 = err_q13;
                    quant_pred_q13 = lvl_q13;
                    ix[n][0] = i as i8;
                    ix[n][1] = j as i8;
                } else {
                    break 'levels;
                }
            }
        }
        ix[n][2] = ix[n][0] / 3;
        ix[n][0] -= ix[n][2] * 3;
        pred_q13[n] = quant_pred_q13;
    }

    // Subtract the second predictor from the first; this is the form the
    // interpolation loop and the decoder both want.
    pred_q13[0] -= pred_q13[1];
}

/// Left/right to adaptive mid/side (libopus `silk_stereo_LR_to_MS`).
///
/// `x1` and `x2` are the two channels' input buffers, each `frame_length + 2`
/// samples: slots 0 and 1 are the previous frame's two-sample tail and the rest
/// is this frame. On return `x1` holds the mid signal over the same range and
/// `x2[1 ..= frame_length]` holds the side signal with the prediction removed —
/// the ranges `silk_encode_frame` reads as `inputBuf[1..]`.
///
/// Also returns, through its out-parameters, the quantization indices for the
/// frame, whether the side channel is worth coding at all, and how to split the
/// frame's bit budget between the two channels.
pub fn silk_stereo_lr_to_ms(
    state: &mut SilkStereoState,
    x1: &mut [i16],
    x2: &mut [i16],
    ix: &mut [[i8; 3]; 2],
    mid_only_flag: &mut i8,
    mid_side_rates_bps: &mut [i32; 2],
    mut total_rate_bps: i32,
    prev_speech_act_q8: i32,
    to_mono: bool,
    fs_khz: i32,
    frame_length: usize,
) {
    debug_assert!(x1.len() >= frame_length + 2);
    debug_assert!(x2.len() >= frame_length + 2);

    let mid = x1;
    let mut side = vec![0i16; frame_length + 2];

    // Basic mid/side, before any prediction.
    for n in 0..frame_length + 2 {
        let sum = mid[n] as i32 + x2[n] as i32;
        let diff = mid[n] as i32 - x2[n] as i32;
        mid[n] = silk_rshift_round(sum, 1) as i16;
        side[n] = silk_sat16(silk_rshift_round(diff, 1)) as i16;
    }

    // The first two slots belong to the previous frame, whose tail we saved;
    // whatever the caller left there is not part of this signal.
    mid[..2].copy_from_slice(&state.s_mid);
    side[..2].copy_from_slice(&state.s_side);
    state
        .s_mid
        .copy_from_slice(&mid[frame_length..frame_length + 2]);
    state
        .s_side
        .copy_from_slice(&side[frame_length..frame_length + 2]);

    // Split both signals into a low band and a high band. The two get their own
    // prediction weight, because a stereo image is rarely the same width at the
    // bottom of the spectrum as at the top.
    let mut lp_mid = vec![0i16; frame_length];
    let mut hp_mid = vec![0i16; frame_length];
    let mut lp_side = vec![0i16; frame_length];
    let mut hp_side = vec![0i16; frame_length];
    for n in 0..frame_length {
        let sum = silk_rshift_round(
            silk_add_lshift32(mid[n] as i32 + mid[n + 2] as i32, mid[n + 1] as i32, 1),
            2,
        );
        lp_mid[n] = sum as i16;
        hp_mid[n] = (mid[n + 1] as i32 - sum) as i16;
    }
    for n in 0..frame_length {
        let sum = silk_rshift_round(
            silk_add_lshift32(side[n] as i32 + side[n + 2] as i32, side[n + 1] as i32, 1),
            2,
        );
        lp_side[n] = sum as i16;
        hp_side[n] = (side[n + 1] as i32 - sum) as i16;
    }

    let is_10ms_frame = frame_length == 10 * fs_khz as usize;
    let smooth_coef_q16 = if is_10ms_frame {
        // SILK_FIX_CONST(STEREO_RATIO_SMOOTH_COEF / 2, 16)
        328
    } else {
        // SILK_FIX_CONST(STEREO_RATIO_SMOOTH_COEF, 16)
        655
    };
    // Smooth slowly when the previous frame was mostly silence: the predictors
    // estimated from near-nothing are not worth tracking.
    let smooth_coef_q16 = silk_smulwb(
        silk_smulbb(prev_speech_act_q8, prev_speech_act_q8),
        smooth_coef_q16,
    );

    let mut lp_ratio_q14 = 0;
    let mut hp_ratio_q14 = 0;
    let mut pred_q13 = [0i32; 2];
    pred_q13[0] = silk_stereo_find_predictor(
        &mut lp_ratio_q14,
        &lp_mid,
        &lp_side,
        &mut state.mid_side_amp_q0[0..2],
        frame_length,
        smooth_coef_q16,
    );
    pred_q13[1] = silk_stereo_find_predictor(
        &mut hp_ratio_q14,
        &hp_mid,
        &hp_side,
        &mut state.mid_side_amp_q0[2..4],
        frame_length,
        smooth_coef_q16,
    );

    // How much signal the predictors leave behind, relative to the mid channel.
    let frac_q16 = silk_smlabb(hp_ratio_q14, lp_ratio_q14, 3).min(65536);

    // Roughly what the stereo parameters themselves cost.
    total_rate_bps -= if is_10ms_frame { 1200 } else { 600 };
    total_rate_bps = total_rate_bps.max(1);

    let min_mid_rate_bps = silk_smlabb(2000, fs_khz, 600);
    debug_assert!(min_mid_rate_bps < 32767);

    // Nominal split: 8 parts mid to (5 + 3 * frac) parts side.
    let frac_3_q16 = silk_mul(3, frac_q16);
    mid_side_rates_bps[0] = silk_div32_varq(total_rate_bps, 13 * 65536 + frac_3_q16, 16 + 3);
    let mut width_q14;
    if mid_side_rates_bps[0] < min_mid_rate_bps {
        // The mid channel cannot go below its floor, so the stereo image
        // narrows instead until the side channel fits in what is left.
        mid_side_rates_bps[0] = min_mid_rate_bps;
        mid_side_rates_bps[1] = total_rate_bps - mid_side_rates_bps[0];
        width_q14 = silk_div32_varq(
            silk_lshift(mid_side_rates_bps[1], 1) - min_mid_rate_bps,
            silk_smulwb(65536 + frac_3_q16, min_mid_rate_bps),
            14 + 2,
        );
        width_q14 = silk_limit(width_q14, 0, 1 << 14);
    } else {
        mid_side_rates_bps[1] = total_rate_bps - mid_side_rates_bps[0];
        width_q14 = 1 << 14;
    }

    state.smth_width_q14 = silk_smlawb(
        state.smth_width_q14 as i32,
        width_q14 - state.smth_width_q14 as i32,
        smooth_coef_q16,
    ) as i16;

    // At very low rates, or when the source is close to amplitude-panned mono,
    // stop sending a side channel and let the predictors carry the image.
    *mid_only_flag = 0;
    if to_mono {
        // Last frame before a stereo -> mono switch: collapse the width so the
        // decoder does not have to.
        width_q14 = 0;
        pred_q13 = [0, 0];
        silk_stereo_quant_pred(&mut pred_q13, ix);
    } else if state.width_prev_q14 == 0
        && (8 * total_rate_bps < 13 * min_mid_rate_bps
            || silk_smulwb(frac_q16, state.smth_width_q14 as i32) < 819)
    {
        // Panned mono, and the previous frame was already at zero width.
        pred_q13[0] = silk_rshift(silk_smulbb(state.smth_width_q14 as i32, pred_q13[0]), 14);
        pred_q13[1] = silk_rshift(silk_smulbb(state.smth_width_q14 as i32, pred_q13[1]), 14);
        silk_stereo_quant_pred(&mut pred_q13, ix);
        width_q14 = 0;
        pred_q13 = [0, 0];
        mid_side_rates_bps[0] = total_rate_bps;
        mid_side_rates_bps[1] = 0;
        *mid_only_flag = 1;
    } else if state.width_prev_q14 != 0
        && (8 * total_rate_bps < 11 * min_mid_rate_bps
            || silk_smulwb(frac_q16, state.smth_width_q14 as i32) < 328)
    {
        // Heading for zero width; taper into it rather than cutting.
        pred_q13[0] = silk_rshift(silk_smulbb(state.smth_width_q14 as i32, pred_q13[0]), 14);
        pred_q13[1] = silk_rshift(silk_smulbb(state.smth_width_q14 as i32, pred_q13[1]), 14);
        silk_stereo_quant_pred(&mut pred_q13, ix);
        width_q14 = 0;
        pred_q13 = [0, 0];
    } else if state.smth_width_q14 > 15565 {
        silk_stereo_quant_pred(&mut pred_q13, ix);
        width_q14 = 1 << 14;
    } else {
        pred_q13[0] = silk_rshift(silk_smulbb(state.smth_width_q14 as i32, pred_q13[0]), 14);
        pred_q13[1] = silk_rshift(silk_smulbb(state.smth_width_q14 as i32, pred_q13[1]), 14);
        silk_stereo_quant_pred(&mut pred_q13, ix);
        width_q14 = state.smth_width_q14 as i32;
    }

    // Keep coding the side channel until the taper above has actually been
    // transmitted, or the decoder hears the width vanish in one step.
    if *mid_only_flag == 1 {
        state.silent_side_len = (state.silent_side_len as i32 + frame_length as i32
            - STEREO_INTERP_LEN_MS * fs_khz) as i16;
        if (state.silent_side_len as i32) < LA_SHAPE_MS as i32 * fs_khz {
            *mid_only_flag = 0;
        } else {
            state.silent_side_len = 10000;
        }
    } else {
        state.silent_side_len = 0;
    }

    if *mid_only_flag == 0 && mid_side_rates_bps[1] < 1 {
        mid_side_rates_bps[1] = 1;
        mid_side_rates_bps[0] = silk_max_int(1, total_rate_bps - mid_side_rates_bps[1]);
    }

    // Subtract the prediction from the side channel, ramping the weights and the
    // width from last frame's values over the first STEREO_INTERP_LEN_MS.
    let mut pred0_q13 = -(state.pred_prev_q13[0] as i32);
    let mut pred1_q13 = -(state.pred_prev_q13[1] as i32);
    let mut w_q24 = silk_lshift(state.width_prev_q14 as i32, 10);
    let denom_q16 = silk_div32_16(1 << 16, STEREO_INTERP_LEN_MS * fs_khz);
    let delta0_q13 = -silk_rshift_round(
        silk_smulbb(pred_q13[0] - state.pred_prev_q13[0] as i32, denom_q16),
        16,
    );
    let delta1_q13 = -silk_rshift_round(
        silk_smulbb(pred_q13[1] - state.pred_prev_q13[1] as i32, denom_q16),
        16,
    );
    let deltaw_q24 = silk_lshift(
        silk_smulwb(width_q14 - state.width_prev_q14 as i32, denom_q16),
        10,
    );

    let interp_len = (STEREO_INTERP_LEN_MS * fs_khz) as usize;
    for n in 0..frame_length {
        if n < interp_len {
            pred0_q13 += delta0_q13;
            pred1_q13 += delta1_q13;
            w_q24 += deltaw_q24;
        } else if n == interp_len {
            pred0_q13 = -pred_q13[0];
            pred1_q13 = -pred_q13[1];
            w_q24 = silk_lshift(width_q14, 10);
        }
        // Q11
        let mut sum = silk_lshift(
            silk_add_lshift32(mid[n] as i32 + mid[n + 2] as i32, mid[n + 1] as i32, 1),
            9,
        );
        // Q8
        sum = silk_smlawb(silk_smulwb(w_q24, side[n + 1] as i32), sum, pred0_q13);
        sum = silk_smlawb(sum, silk_lshift(mid[n + 1] as i32, 11), pred1_q13);
        x2[n + 1] = silk_sat16(silk_rshift_round(sum, 8)) as i16;
    }

    state.pred_prev_q13[0] = pred_q13[0] as i16;
    state.pred_prev_q13[1] = pred_q13[1] as i16;
    state.width_prev_q14 = width_q14 as i16;
}

/// Entropy code the mid/side quantization indices (libopus
/// `silk_stereo_encode_pred`).
pub fn silk_stereo_encode_pred(ps_range_enc: &mut RangeCoder, ix: &[[i8; 3]; 2]) {
    let n = 5 * ix[0][2] as i32 + ix[1][2] as i32;
    debug_assert!(n < 25);
    ps_range_enc.encode_icdf(n, &crate::opus::silk::tables::SILK_STEREO_PRED_JOINT_ICDF, 8);
    for ixn in ix.iter() {
        debug_assert!(ixn[0] < 3);
        debug_assert!((ixn[1] as usize) < STEREO_QUANT_SUB_STEPS);
        ps_range_enc.encode_icdf(ixn[0] as i32, &crate::opus::silk::tables::SILK_UNIFORM3_ICDF, 8);
        ps_range_enc.encode_icdf(ixn[1] as i32, &crate::opus::silk::tables::SILK_UNIFORM5_ICDF, 8);
    }
}

/// Entropy code the mid-only flag (libopus `silk_stereo_encode_mid_only`).
pub fn silk_stereo_encode_mid_only(ps_range_enc: &mut RangeCoder, mid_only_flag: i8) {
    ps_range_enc.encode_icdf(
        mid_only_flag as i32,
        &crate::opus::silk::tables::SILK_STEREO_ONLY_CODE_MID_ICDF,
        8,
    );
}
