// SPDX-License-Identifier: GPL-3.0-or-later
// Based on the timed event wait in ZverDVD v0.5.0 sleep_direct.rs and
// sahib453/WinMac 20535cce474f7a78b51b807167ae25ae937fa64a,
// copyright 2026 goodshepard and WinMac contributors.
//! VICTORY_AUDIO_PACING=1. Wine can yield before a short Sleep and delay
//! the mixer's next block. After a title mixer poll, allow two short waits
//! on an unsignalled event, retaining the requested timeout. The marker
//! expires within one 256-frame period at 48 kHz, even on a reused worker.
//! The host keeps all yields, longer sleeps and alertable waits.

use std::cell::Cell;
use std::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_nanos(5_333_333);

thread_local! {
    static POLL: Cell<Option<(Instant, u8)>> = const { Cell::new(None) };
}

fn mark(now: Instant) {
    POLL.set(Some((now, 2)));
}

/// True only when the supplied timeout has actually elapsed. A failed wait,
/// a stale marker or an unrelated sleep ends this poll's window.
fn timed(ms: u32, now: impl FnOnce() -> Instant, wait: impl FnOnce(u32) -> bool) -> bool {
    let Some((at, left)) = POLL.take() else {
        return false;
    };
    if !matches!(ms, 1 | 2)
        || !now().checked_duration_since(at).is_some_and(|d| d < PERIOD)
        || !wait(ms)
    {
        return false;
    }
    if left > 1 {
        POLL.set(Some((at, left - 1)));
    }
    true
}

#[cfg(windows)]
static ENABLED: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var("VICTORY_AUDIO_PACING").as_deref() == Ok("1"));

#[cfg(windows)]
pub(super) fn mixer_polled() {
    if *ENABLED {
        mark(Instant::now());
    }
}

#[cfg(windows)]
pub(super) fn module() -> Option<crate::HleModule> {
    use crate::hle_export;
    ENABLED.then(|| crate::HleModule {
        name: "audio_pacing",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports: vec![hle_export!(Sleep)],
    })
}

#[cfg(windows)]
fn wait_timeout(ms: u32) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    // Unnamed manual-reset event. No title or device handle is consumed or
    // signalled. The handle stays owned for the lifetime of the process.
    static NEVER: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    let event = NEVER.get_or_init(|| {
        // SAFETY: the event has no name or security attributes.
        let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        // SAFETY: only a newly created, uniquely owned handle is wrapped.
        (!h.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(h) })
    });
    event.as_ref().is_some_and(|h| {
        // SAFETY: the handle stays live and the timeout is finite.
        unsafe { WaitForSingleObject(h.as_raw_handle(), ms) == WAIT_TIMEOUT }
    })
}

#[cfg(windows)]
#[allow(non_snake_case)]
extern "system" fn Sleep(ms: u32) {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::System::Threading::Sleep as host_sleep;

    // SAFETY: reads only this thread's last error.
    let saved = unsafe { GetLastError() };
    let waited = timed(ms, Instant::now, wait_timeout);
    // SAFETY: undo any last-error side effects of our event. The runtime
    // imports Sleep directly from the host, independent of the title.
    unsafe {
        SetLastError(saved);
        if !waited {
            host_sleep(ms);
        }
    }
}

// Exercise the thread-local marker through a real XApu poll, freezing time
// at that poll so scheduler delays cannot make a software test flaky.
#[cfg(all(test, windows))]
pub(super) fn consume_test_poll() -> bool {
    let Some((at, _)) = POLL.get() else {
        return false;
    };
    timed(2, || at, |ms| ms == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_short_timeouts_only_on_the_polling_thread() {
        let t = Instant::now();
        mark(t);
        std::thread::spawn(move || assert!(!timed(2, || t, |_| unreachable!())))
            .join()
            .unwrap();
        assert!(timed(2, || t, |ms| ms == 2));
        assert!(timed(1, || t + Duration::from_millis(3), |ms| ms == 1));
        assert!(!timed(1, || t, |_| unreachable!()));
    }

    #[test]
    fn stale_workers_and_unrelated_sleeps_revert_to_the_host() {
        let t = Instant::now();
        for ms in [0, 3, 10, u32::MAX] {
            mark(t);
            assert!(!timed(ms, || unreachable!(), |_| unreachable!()));
            assert!(!timed(1, || t, |_| unreachable!()));
        }
        mark(t);
        assert!(timed(2, || t + Duration::from_millis(2), |_| true));
        assert!(!timed(1, || t + PERIOD, |_| unreachable!()));
        mark(t + PERIOD);
        assert!(!timed(2, || t, |_| unreachable!()));
    }

    #[test]
    fn an_unavailable_or_failed_wait_falls_back_once_and_disarms() {
        let t = Instant::now();
        mark(t);
        let mut attempts = 0;
        assert!(!timed(
            2,
            || t,
            |ms| {
                attempts += 1;
                assert_eq!(ms, 2);
                false
            }
        ));
        assert_eq!(attempts, 1);
        assert!(!timed(1, || t, |_| unreachable!()));
    }
}
