// SPDX-License-Identifier: GPL-3.0-or-later
//! Run the PCM worker's portable policy and sample tests without a sound
//! device or Wine. The Windows tests also cover the actual COM lifecycle.
#![cfg(not(windows))]

#[allow(dead_code)]
#[path = "../src/modules/audio/report.rs"]
mod report;
#[path = "../src/modules/audio/steady/queued/reserve.rs"]
mod reserve;
#[path = "../src/modules/audio/steady/queued/samples.rs"]
mod samples;

use reserve::Reserve;
use std::time::{Duration, Instant};

/// A 48 kHz endpoint consumes 480 samples every 10 ms. A mixer takes
/// 0.25–1.05 ms per 256-frame packet with a longer stall every 48th packet.
/// Model a coalescing event, one packet in production and timers that can
/// round up. A missed frame here is a hole on the simulated endpoint.
fn load(quantum_us: u64, stall_us: u64, allow_early: bool) -> (u64, u64, u64) {
    simulate(quantum_us, stall_us, allow_early, 250)
}

fn simulate(quantum_us: u64, stall_us: u64, allow_early: bool, base_us: u64) -> (u64, u64, u64) {
    const SIZE: u32 = 256;
    const STEP: u64 = 5_333_333;
    const PERIOD: u64 = 10_000_000;
    const END: u64 = 6_000_000_000;
    let clock = Instant::now();
    let mut reserve = Reserve::new(4800, SIZE, clock);
    assert!(reserve.can_prime(100_000));
    let (mut now, mut deadline) = (0_u64, 0_u64);
    let (mut arrival, mut callback) = (u64::MAX, u64::MAX);
    let (mut requested, mut waiting) = (false, 0);
    let (mut made, mut missing, mut signals, mut wakes, mut pad) = (0, 0, 0, 0, 0);
    let mut calls = 0u64;
    let produce = |n: u64| {
        let stall = if n > 0 && n % 48 == 0 { stall_us } else { 0 };
        1000 * (base_us + (n * 967) % 801 + stall)
    };
    loop {
        let quantum = quantum_us * 1000;
        now = (now + deadline.saturating_sub(now).div_ceil(quantum) * quantum).min(arrival);
        // The device keeps reading between the last worker wake and the end.
        while callback <= now.min(END) {
            calls += 1;
            missing += u64::from(480_u32.saturating_sub(pad));
            pad = pad.saturating_sub(480);
            callback += PERIOD;
        }
        if now >= END {
            break;
        }
        wakes += 1;
        assert!(wakes < 10_000, "unbounded polling");
        if now == arrival {
            made += 1;
            waiting += 1;
            arrival = if requested {
                now + produce(made)
            } else {
                u64::MAX
            };
            requested = false;
        }
        if callback != u64::MAX {
            reserve.observe(pad, clock + Duration::from_nanos(now));
        }
        let limit = reserve.limit();
        let mut wrote = false;
        while waiting != 0 && pad + SIZE <= limit {
            waiting -= 1;
            pad += SIZE;
            wrote = true;
        }
        if callback == u64::MAX && pad >= limit - SIZE {
            callback = now + PERIOD;
        }
        let refill = allow_early && wrote && waiting == 0 && callback != u64::MAX;
        if reserve.request_due(now >= deadline, pad, refill) {
            if waiting == 0 {
                signals += 1;
                if arrival == u64::MAX {
                    arrival = now + produce(made);
                } else {
                    requested = true;
                }
            }
            deadline = if pad < limit - SIZE && waiting == 0 {
                now + STEP / 2
            } else if deadline + STEP <= now {
                now + STEP
            } else {
                deadline + STEP
            };
        }
    }
    // A worker that never primes would also report zero missing frames.
    assert!(
        calls >= 550,
        "only {calls} callbacks in six virtual seconds"
    );
    let produced = made * u64::from(SIZE);
    let pending = u64::from(pad) + u64::from(waiting * SIZE);
    assert_eq!(produced + missing, calls * 480 + pending);
    (missing, signals, wakes)
}

#[test]
fn coarse_wakeup_and_mixer_stalls_recover_without_busy_polling() {
    // No extra work for a responsive mixer at a 1 ms timer resolution.
    assert_eq!(load(1000, 0, true), load(1000, 0, false));
    let (without, _, _) = load(8000, 25_000, false);
    assert!(without > 0, "the control must reproduce an underrun");
    for timer in [1000, 4000, 5333, 8000, 10_000, 15_625] {
        let (missed, signals, wakes) = load(timer, 25_000, true);
        eprintln!("timer {timer} us, missed {missed}, signals {signals}, wakes {wakes}");
        assert_eq!(missed, 0);
        assert!(signals < 1700 && wakes < 3000);
    }
    assert!(
        load(8000, 120_000, true).0 > 0,
        "a stall longer than the reserve must remain visible"
    );
}

#[test]
fn production_must_meet_the_packet_deadline_over_time() {
    for quantum in [1_000, 8_000, 15_625] {
        // Mean service is 4.6 ms plus 25 ms per 48 packets, below 5.33 ms.
        assert_eq!(simulate(quantum, 25_000, true, 4_200).0, 0);
        // The same clustered pauses push a 4.9 ms producer over budget.
        assert_eq!(simulate(quantum, 0, true, 4_500).0, 0);
        assert!(simulate(quantum, 25_000, true, 4_500).0 > 0);
    }
}
