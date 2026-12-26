// SPDX-License-Identifier: GPL-3.0-or-later
//! Packet assembly stays on the mixer thread. A short final buffer may
//! contain old bytes after its end, even if the object was just released.

#[derive(Debug, Clone, Copy)]
pub(super) struct Channel {
    gain: f32,
    valid: usize,
    pub(super) ended: bool,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            gain: 1.0,
            valid: usize::MAX,
            ended: false,
        }
    }
}

impl Channel {
    pub(super) fn volume(&mut self, gain: f32) -> bool {
        if !(0.0..=1.0).contains(&gain) {
            return false;
        }
        self.gain = gain;
        true
    }

    pub(super) fn finish(&mut self, frames: usize) {
        self.valid = frames;
        self.ended = true;
    }

    pub(super) fn begin(&mut self) {
        self.valid = if self.ended { 0 } else { usize::MAX };
    }

    pub(super) fn reset(&mut self) {
        self.ended = false;
        self.begin();
    }
}

/// Interleave without changing channel order, sample rate or finite peaks.
/// A non-finite value must not poison the shared device's resampling filter.
pub(super) fn interleave<const N: usize>(
    planes: &[[f32; N]],
    levels: &[Channel],
    packet: &mut [f32],
) {
    assert_eq!(planes.len(), levels.len());
    assert_eq!(planes.len() * N, packet.len());
    for (i, frame) in packet.chunks_exact_mut(planes.len()).enumerate() {
        for ((output, plane), level) in frame.iter_mut().zip(planes).zip(levels) {
            let x = plane[i];
            *output = if i < level.valid && x.is_finite() {
                x * level.gain
            } else {
                0.0
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_channel_leak_or_clipping_after_a_short_last_packet() {
        let mut levels = [Channel::default(); 3];
        let mut out = [f32::NAN; 12];
        let planes = [
            [1.5, -0.75, 0.1, 0.1],
            [0.25, -1., 1., 0.125],
            [f32::NAN, f32::INFINITY, -0.5, f32::NEG_INFINITY],
        ];
        levels[0].finish(2);
        assert!(levels[1].volume(0.5));
        for bad in [f32::NAN, f32::INFINITY, -0.01, 1.1] {
            assert!(!levels[1].volume(bad));
        }
        interleave(&planes, &levels, &mut out);
        assert_eq!(
            out,
            [
                1.5, 0.125, 0., -0.75, -0.5, 0., 0., 0.5, -0.5, 0., 0.0625, 0.
            ]
        );
        levels[0].begin();
        interleave(&planes, &levels, &mut out);
        assert!(out.iter().step_by(3).all(|x| *x == 0.));
        levels[0].reset();
        interleave(&planes, &levels, &mut out);
        assert_eq!(out[0], 1.5);
        assert_eq!(out[9], 0.1);
    }

    #[test]
    fn long_interleaved_ramps_have_no_repeats_or_missing_samples() {
        let mut out = [0.; 256 * 8];
        let mut expected = 0;
        for packet in 0..512 {
            let planes: [[f32; 256]; 8] = std::array::from_fn(|ch| {
                std::array::from_fn(|i| ((packet * 256 + i) * 8 + ch) as f32 / 1048576.0)
            });
            interleave(&planes, &[Channel::default(); 8], &mut out);
            for sample in out {
                assert_eq!(sample, expected as f32 / 1048576.0);
                expected += 1;
            }
        }
        assert_eq!(expected, 1048576);
    }
}
