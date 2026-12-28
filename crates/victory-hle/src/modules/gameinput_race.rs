//! Optional race controls. Everything operates on the logical pad and the
//! monotonic GameInput clock. There is no vehicle or game-memory lookup.
use super::PadState;

#[derive(Clone, Copy, Default)]
pub(super) struct Handling {
    previous: Option<u64>,
    wheel: f32,
    gas: f32,
}

fn response(x: f32, curve: u8) -> f32 {
    let a = x.abs().min(1.0);
    match curve {
        1 => (a * (0.5 + 0.5 * a)).copysign(x),
        2 => (a * a).copysign(x),
        3 => (a * (2.0 - a)).copysign(x),
        _ => x,
    }
}

// Limit increases only. Releasing a key or changing direction must never
// leave a stale pedal or continue turning the car in the old direction.
fn rise(last: f32, input: f32, elapsed: u64, ms: u64) -> f32 {
    if ms == 0 || input == 0.0 {
        return input;
    }
    let start = if last.signum() == input.signum() {
        last.abs()
    } else {
        0.0
    };
    input
        .abs()
        .min(start + elapsed as f32 / (ms * 1000) as f32)
        .copysign(input)
}

impl Handling {
    pub(super) fn shape(&mut self, pad: &mut PadState, now: u64, options: [u8; 6]) {
        let [wheel, throttle, brake, steering_rise, gas_rise, vertical] = options;
        let dt = self.previous.replace(now).and_then(|p| now.checked_sub(p));
        // A long gap must not advance a ramp, or preserve a held corner.
        let dt = match dt {
            Some(dt) if dt <= 100_000 => dt,
            _ => {
                self.wheel = 0.0;
                self.gas = 0.0;
                8000
            }
        };
        self.wheel = rise(
            self.wheel,
            response(pad.left_x, wheel),
            dt,
            [0, 80, 160, 280][steering_rise as usize],
        );
        self.gas = rise(
            self.gas,
            response(pad.right_trigger, throttle),
            dt,
            [0, 120, 260, 500][gas_rise as usize],
        );
        pad.left_x = self.wheel;
        pad.right_trigger = self.gas;
        pad.left_trigger = response(pad.left_trigger, brake);
        if vertical != 0 {
            pad.right_y *= [1.0, 0.6, 0.25, 0.0][vertical as usize];
        }
    }
}

/// Manual laps only. Elapsed time freezes on explicit pause, loss of focus
/// or opening the panel. The first split after a pause resumes the same lap.
#[derive(Default)]
pub(super) struct Timer {
    since: Option<u64>,
    carried: u64,
    paused: bool,
    last: u64,
    best: u64,
    delta: Option<i64>,
    completed: u16,
    split_at: Option<u64>,
}

impl Timer {
    fn elapsed(&self, now: u64) -> u64 {
        self.carried
            .saturating_add(self.since.map_or(0, |t| now.saturating_sub(t)))
    }

    pub(super) fn split(&mut self, now: u64) {
        if self.since.is_some() {
            let duration = self.elapsed(now);
            if duration < 1_000_000 {
                return;
            }
            let cs = duration / 10_000;
            self.delta = (self.best != 0).then_some(cs as i64 - self.best as i64);
            self.last = cs;
            self.best = if self.best == 0 {
                cs
            } else {
                cs.min(self.best)
            };
            self.completed = self.completed.saturating_add(1);
            self.split_at = Some(now);
            self.carried = 0;
        }
        self.paused = false;
        self.since = Some(now);
    }

    pub(super) fn suspend(&mut self, now: u64) {
        if self.since.is_some() {
            self.carried = self.elapsed(now);
            self.since = None;
            self.paused = true;
            self.split_at = None;
        }
    }

    pub(super) fn pause(&mut self, now: u64) {
        if self.paused {
            self.split(now)
        } else {
            self.suspend(now)
        }
    }

    // ABI 52. Three 20-bit centisecond times, 2-bit mode. The second
    // word holds completed laps, split time left and the signed difference
    // from the best lap *before* the split. No sentinel for a tied lap.
    pub(super) fn read(&self, now: u64) -> (u64, u64) {
        const MAX: u64 = (1 << 20) - 1;
        let mode = if self.paused {
            2
        } else {
            u64::from(self.since.is_some())
        };
        let times = (self.elapsed(now) / 10_000).min(MAX)
            | (self.last.min(MAX) << 20)
            | (self.best.min(MAX) << 40)
            | (mode << 60);
        let remaining = self
            .split_at
            .map_or(0, |t| 400u64.saturating_sub(now.saturating_sub(t) / 10_000));
        let split = self.delta.map_or(0, |d| {
            (1 << 45) | (((d + (1 << 20)).clamp(0, (1 << 21) - 1) as u64) << 24)
        });
        (
            times,
            u64::from(self.completed.min(4095)) | (remaining << 12) | split,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_are_signed_monotone_and_keep_full_lock_and_stops() {
        for i in 0..=3 {
            assert_eq!(response(-1.0, i), -1.0);
            assert_eq!(response(0.0, i), 0.0);
            assert_eq!(response(1.0, i), 1.0);
            let mut prev = -1.0;
            for x in -1000..=1000 {
                let a = x as f32 / 1000.0;
                let v = response(a, i);
                assert!(v >= prev && v <= 1.0);
                assert_eq!(v, -response(-a, i));
                prev = v;
            }
        }
        assert_eq!(
            [0, 1, 2, 3].map(|i| response(0.5, i)),
            [0.5, 0.375, 0.25, 0.75]
        );
    }

    #[test]
    fn time_based_ramps_free_the_car_on_release_reversal_or_gap() {
        let mut h = Handling::default();
        let mut sample = |t, x, gas| {
            let mut p = PadState {
                left_x: x,
                left_trigger: 1.0,
                right_trigger: gas,
                right_y: -0.8,
                ..Default::default()
            };
            h.shape(&mut p, t, [0, 0, 2, 1, 3, 2]);
            assert_eq!(p.left_trigger, 1.0);
            assert_eq!(p.right_y, -0.2);
            (p.left_x, p.right_trigger)
        };
        assert_eq!(sample(0, 1., 1.), (0.1, 0.016));
        assert_eq!(sample(32_000, 1., 1.).0, 0.5);
        assert_eq!(sample(72_000, 1., 1.).0, 1.);
        assert_eq!(sample(80_000, -1., 0.), (-0.1, 0.));
        assert_eq!(sample(88_000, 0., 0.), (0., 0.));
        assert_eq!(sample(200_000, 1., 1.), (0.1, 0.016));
        assert_eq!(sample(2, 1., 1.), (0.1, 0.016));
    }

    #[test]
    fn timer_records_the_previous_best_and_holds_on_pause() {
        let mut t = Timer::default();
        assert_eq!(t.read(0), (0, 0));
        t.pause(1);
        t.split(10);
        t.split(20);
        assert_eq!(t.read(990_010), ((1 << 60) | 99, 0));
        t.suspend(1_000_010);
        assert_eq!(t.read(4_000_010), ((2 << 60) | 100, 0));
        t.split(5_000_010);
        t.split(6_500_010);
        assert_eq!(
            t.read(6_500_010),
            ((1 << 60) | (250 << 20) | (250 << 40), 1 | (400 << 12))
        );
        t.split(8_000_010);
        let (clock, stats) = t.read(12_000_010);
        assert_eq!(clock, (1 << 60) | (150 << 40) | (150 << 20) | 400);
        assert_eq!(stats, 2 | (1 << 45) | (((1 << 20) - 100) << 24));
        t.split(12_500_010);
        assert_eq!((t.read(12_500_010).1 >> 24) & 0x1fffff, (1 << 20) + 300);
        t.pause(13_500_010);
        t.pause(15_500_010);
        assert_eq!(t.read(16_500_010).0 & 0xfffff, 200);
        assert_eq!(t.read(u64::MAX).0 & 0xfffff, 0xfffff);
    }
}
