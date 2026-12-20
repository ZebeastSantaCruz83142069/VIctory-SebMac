//! mac: a probe of the frame's path (`VICTORY_DEBUG_DELAY_US=<place>:<us>`,
//! off by default; experiment 2 of the 11 December review).
//!
//! With the switch, every call that passes the named place spins for the
//! given microseconds on the calling thread (a busy wait: the thread keeps
//! its core, as the work it stands for would). Where the place lies on the
//! frame's path, the frame grows by what the spins add up to on that path;
//! where it does not, the frame stays as it was. The places:
//!
//! - `execute`: the entry of `ExecuteCommandLists` on the Metal path
//!   (`metal::queue::execute`, on the title's submitting thread), before
//!   the heap sync;
//! - `close`: the entry of a command list's `Close` on the Metal path
//!   (`list::metal`, on the title's recording threads);
//! - `fault`: our handler of writes to guarded blocks (`watch`), once the
//!   exception is known to be a write, before any lock is taken.
//!
//! The calls and the time spun are said every 5 s (from `execute`, which
//! runs every frame: never from the fault handler, which must not
//! allocate), so a run says what it added per frame.

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Where the probe spins.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    Execute,
    Close,
    Fault,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Place::Execute => "execute",
            Place::Close => "close",
            Place::Fault => "fault",
        }
    }
}

/// `<place>:<us>` with a known place and 1 to 1,000,000 microseconds; else
/// none (the probe is off).
fn parse(value: Option<&str>) -> Option<(Place, u64)> {
    let (place, us) = value?.trim().split_once(':')?;
    let place = match place.trim() {
        "execute" => Place::Execute,
        "close" => Place::Close,
        "fault" => Place::Fault,
        _ => return None,
    };
    let us: u64 = us.trim().parse().ok()?;
    (1..=1_000_000).contains(&us).then_some((place, us))
}

/// The setting (read once; said once). Read it before the fault handler
/// can run: the first read logs.
pub(crate) fn setting() -> Option<(Place, u64)> {
    static ON: OnceLock<Option<(Place, u64)>> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("VICTORY_DEBUG_DELAY_US").ok();
        let on = parse(value.as_deref());
        match (on, value) {
            (Some((place, us)), _) => tracing::info!(
                place = place.name(),
                us,
                "VICTORY_DEBUG_DELAY_US: every call at this place spins this long (a probe of the frame's path)"
            ),
            (None, Some(value)) => {
                tracing::warn!(value, "VICTORY_DEBUG_DELAY_US: not <execute|close|fault>:<1-1000000>; the probe is off")
            }
            (None, None) => {}
        }
        on
    })
}

static CALLS: AtomicU64 = AtomicU64::new(0);
static SPUN_NS: AtomicU64 = AtomicU64::new(0);

/// Spins here if the probe names `place`. No allocation, no lock.
pub(crate) fn here(place: Place) {
    let Some((at, us)) = setting() else { return };
    if at != place {
        return;
    }
    let start = Instant::now();
    let wait = Duration::from_micros(us);
    while start.elapsed() < wait {
        std::hint::spin_loop();
    }
    CALLS.fetch_add(1, Ordering::Relaxed);
    SPUN_NS.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Every 5 s, with the probe on: the calls that spun and the time spun
/// since the last line.
pub(crate) fn report() {
    let Some((place, us)) = setting() else { return };
    static LAST: OnceLock<std::sync::Mutex<Instant>> = OnceLock::new();
    let last = LAST.get_or_init(|| std::sync::Mutex::new(Instant::now()));
    let Ok(mut last) = last.try_lock() else {
        return;
    };
    if last.elapsed() < Duration::from_secs(5) {
        return;
    }
    let secs = last.elapsed().as_secs_f64();
    *last = Instant::now();
    let calls = CALLS.swap(0, Ordering::Relaxed);
    let ms = SPUN_NS.swap(0, Ordering::Relaxed) as f64 / 1e6;
    tracing::info!(
        place = place.name(),
        us,
        calls,
        spun_ms = format!("{ms:.1}"),
        secs = format!("{secs:.2}"),
        "VICTORY_DEBUG_DELAY_US: spun since the last line"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_and_microseconds_turn_the_probe_on() {
        assert_eq!(parse(Some("execute:10000")), Some((Place::Execute, 10_000)));
        assert_eq!(parse(Some(" close : 250 ")), Some((Place::Close, 250)));
        assert_eq!(parse(Some("fault:1")), Some((Place::Fault, 1)));
    }

    #[test]
    fn anything_else_leaves_it_off() {
        for value in [
            None,
            Some(""),
            Some("execute"),
            Some("execute:0"),
            Some("execute:x"),
            Some("present:100"),
            Some("close:1000001"),
        ] {
            assert_eq!(parse(value), None, "{value:?}");
        }
    }
}
