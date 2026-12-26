// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from WinMac by goodshepard and contributors, copyright 2026.
// sahib453/WinMac 110083958627cde57f77b89b0f853c8331e246ee
// crates/winmac-hle/src/modules/audio/steady/queued{.rs,/reserve.rs}
// SebMac changes include safe fallback, packet lifecycle, levels, EOS and synthetic tests.
//! Buffer policy for the shared-mode PCM output. Time is supplied by the
//! worker. No locks, allocations, sample drops or rate changes here.
use std::time::{Duration, Instant};

// 48 kHz, 256 frames per packet. These are maximum fill levels, not a
// guarantee of available audio. Prime one packet below the current limit.
const BASE: u32 = 12;
const BOOST: u32 = 16;
const MAX: u32 = 18;
const QUIET: Duration = Duration::from_secs(15);
const DECAY: Duration = Duration::from_secs(3);

pub(crate) struct Reserve {
    packet: u32,
    ceiling: u32,
    target: u32,
    low: bool,
    empty: bool,
    early: u8,
    decay_at: Instant,
}

impl Reserve {
    pub(crate) fn new(capacity: u32, packet: u32, now: Instant) -> Self {
        let ceiling = (capacity / packet).min(MAX);
        Self {
            packet,
            ceiling,
            target: BASE.min(ceiling),
            low: false,
            empty: false,
            early: 0,
            decay_at: now + QUIET,
        }
    }

    pub(crate) fn limit(&self) -> u32 {
        self.target * self.packet
    }

    // Priming leaves one writable packet. The remaining frames must cover
    // one shared-mode period. At 48 kHz and 10 ms, a 512-frame limit can
    // leave 32 frames after a read and space for only one 256-frame write.
    pub(crate) fn can_prime(&self, period_100ns: i64) -> bool {
        if period_100ns <= 0 || self.limit() < 2 * self.packet {
            return false;
        }
        let frames = ((period_100ns as u128) * 48_000 + 5_000_000) / 10_000_000;
        frames > 0 && frames <= (self.limit() - self.packet) as u128
    }

    // A coarse timer can turn even a half-packet timeout into more than
    // one packet of playback. If the device is already running and three
    // packets fit, allow a completed write to request the next one. Idle
    // wakeups and failed writes cannot spin. Bound the extra mixer work.
    pub(crate) fn request_due(&mut self, timed: bool, pad: u32, wrote_while_playing: bool) -> bool {
        if timed {
            self.early = 0;
            return true;
        }
        if !wrote_while_playing || self.early >= 3 || self.limit().saturating_sub(pad) < 3 * self.packet {
            return false;
        }
        self.early += 1;
        true
    }

    // Observe padding BEFORE the next write. Count a single depletion until
    // at least one device period has accumulated again. The caller continues
    // feeding the running client even when padding reaches zero.
    pub(crate) fn observe(&mut self, pad: u32, now: Instant) -> bool {
        let depleted = pad == 0 && !self.empty;
        if pad == 0 {
            self.empty = true;
        } else if pad >= 2 * self.packet {
            self.empty = false;
        }
        let base = BASE.min(self.ceiling);
        let low_mark = (base / 3) * self.packet;
        if pad <= low_mark {
            if depleted {
                self.target = self.ceiling;
            } else if !self.low {
                self.target = self
                    .ceiling
                    .min(if self.target >= BOOST { MAX } else { BOOST });
            }
            self.low = true;
            self.decay_at = now + QUIET;
        } else if pad >= self.limit().saturating_sub(3 * self.packet) {
            self.low = false;
            if now >= self.decay_at && self.target > base {
                self.target -= 1;
                self.decay_at = now + DECAY;
            }
        }
        depleted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boost_once_per_dip_and_decay_in_steps() {
        let t = Instant::now();
        let mut r = Reserve::new(4800, 256, t);
        assert_eq!(r.limit(), 3072);
        assert!(!r.observe(1024, t));
        assert!(!r.observe(512, t));
        assert_eq!(r.limit(), 4096);
        r.observe(3840, t);
        r.observe(768, t);
        assert_eq!(r.limit(), 4608);
        for (s, n) in [
            (14, 18),
            (15, 17),
            (16, 17),
            (18, 16),
            (21, 15),
            (24, 14),
            (27, 13),
            (30, 12),
            (35, 12),
        ] {
            r.observe(r.limit() - 256, t + Duration::from_secs(s));
            assert_eq!(r.limit(), n * 256);
        }
    }
    #[test]
    fn counts_episodes_and_extends_hold() {
        let t = Instant::now();
        let mut r = Reserve::new(4800, 256, t);
        assert!(r.observe(0, t));
        assert_eq!(r.limit(), 4608);
        assert!(!r.observe(256, t));
        assert!(!r.observe(0, t));
        assert!(!r.observe(512, t));
        assert!(r.observe(0, t + Duration::from_secs(14)));
        r.observe(4352, t + Duration::from_secs(16));
        assert_eq!(r.limit(), 4608);
    }
    #[test]
    fn one_period_and_a_packet_must_fit_before_start() {
        let t = Instant::now();
        let small = Reserve::new(512, 256, t);
        assert!(!small.can_prime(100_000)); // 480 frames
        assert!(small.can_prime(50_000)); // 240 frames
        assert!(!Reserve::new(767, 256, t).can_prime(100_000));
        assert!(Reserve::new(768, 256, t).can_prime(100_000));
        let normal = Reserve::new(4800, 256, t);
        assert!(normal.can_prime(100_000));
        assert!(!normal.can_prime(0));
        assert!(!normal.can_prime(-1));
        assert!(!normal.can_prime(i64::MAX));
    }

    #[test]
    fn early_requests_only_follow_writes_and_have_a_budget() {
        let mut r = Reserve::new(4800, 256, Instant::now());
        assert!(r.request_due(true, 0, false));
        for _ in 0..16 {
            assert!(!r.request_due(false, 0, false));
            assert!(!r.request_due(false, r.limit() - 767, true));
            assert!(!r.request_due(false, r.limit() + 256, true));
        }
        for room in [1280, 1024, 768] {
            assert!(r.request_due(false, r.limit() - room, true));
        }
        assert!(!r.request_due(false, 0, true));
        assert!(r.request_due(true, 0, false));
        assert!(r.request_due(false, 0, true));
    }

    #[test]
    fn honors_capacity_and_packet_alignment() {
        for c in [512, 768, 1543, 3072, 4000, 4608, 4800, 8192] {
            let t = Instant::now();
            let mut r = Reserve::new(c, 256, t);
            for pad in [0, 1024, 3072, 768, 256, 0] {
                r.observe(pad, t);
                assert!(r.limit() <= c && r.limit() <= 4608);
                assert_eq!(r.limit() % 256, 0);
            }
        }
    }
}
