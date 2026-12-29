//! mac: `VICTORY_METAL_SHADOW_PAIRS=1` (off by default): the title's blur of a shadow's density takes its samples for two texels
//! at once.
//!
//! The work is the bridge's (tools/macos/metal-bridge.sh, `SHADOW_PAIRS_SOURCE`); here the two programs are known, by the
//! title's hashes, and their sampler is looked at: our kernel samples linearly and to the edge, so a program that would not is
//! left as it is.
//!
//! After WinMac's `WINMAC_SHADOW_26` (GPL-3.0-or-later).

use std::sync::OnceLock;

use victory_shader::emit::StaticSampler;

use super::Shader;
use crate::metal::{Handle, Metal};

/// The programs: along x, along y.
const PROGRAMS: [&str; 2] = ["f42a5dca3107b08e", "4ceef06fab7b49dc"];

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_METAL_SHADOW_PAIRS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("VICTORY_METAL_SHADOW_PAIRS=1: the blur of a shadow's density takes its samples for two texels at once (the bridge's \"shadow pairs\" line)");
        }
        on
    })
}

/// 1 for the program along y, 0 for the one along x.
fn axis(hash: &str) -> Option<u64> {
    PROGRAMS.iter().position(|&program| program == hash).map(|at| at as u64)
}

/// Whether samples taken linearly, to the edge and at level 0 of a texture of one level are what `samplers` gives.
fn as_ours(samplers: &[StaticSampler]) -> bool {
    // (Minimum and magnification linear, the levels' bit whatever it is; clamped along both sides.)
    matches!(samplers, [s] if s.filter & !1 == 0x14 && s.address[..2] == [3, 3])
}

/// Compute program `shader` has the pipeline `handle`: the bridge is told, if it is one of the two.
pub(super) fn made(m: &Metal, shader: &Shader, handle: Handle) {
    let Some(axis) = axis(&shader.hash).filter(|_| on()) else { return };
    let samplers = shader.translated().map(|t| t.host.static_samplers.as_slice()).unwrap_or_default();
    if !as_ours(samplers) {
        tracing::warn!(shader = %shader.hash, ?samplers, "VICTORY_METAL_SHADOW_PAIRS: not applied to a program whose sampler is another");
        return;
    }
    match m.pair_shadow_blur(handle, axis) {
        Ok(()) => tracing::info!(shader = %shader.hash, axis = if axis == 1 { "y" } else { "x" }, "VICTORY_METAL_SHADOW_PAIRS: a blur is paired"),
        Err(e) => tracing::warn!(shader = %shader.hash, error = %e, "VICTORY_METAL_SHADOW_PAIRS: not applied"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_programs_and_the_sampler_they_must_have() {
        assert_eq!((axis("f42a5dca3107b08e"), axis("4ceef06fab7b49dc"), axis("4ceef06fab7b49dd")), (Some(0), Some(1), None));
        let sampler = |filter, address| StaticSampler { filter, address, mip_lod_bias: 0.0, max_anisotropy: 1, comparison: 0, border: 0, min_lod: 0.0, max_lod: 0.0 };
        assert!(as_ours(&[sampler(0x14, [3, 3, 1])]) && as_ours(&[sampler(0x15, [3; 3])]));
        for other in [sampler(0, [3; 3]), sampler(0x10, [3; 3]), sampler(0x55, [3; 3]), sampler(0x94, [3; 3]), sampler(0x15, [1, 3, 3]), sampler(0x15, [3, 4, 3])] {
            assert!(!as_ours(&[other]), "{other:?}");
        }
        assert!(!as_ours(&[]) && !as_ours(&[sampler(0x15, [3; 3]), sampler(0x15, [3; 3])]));
    }
}
