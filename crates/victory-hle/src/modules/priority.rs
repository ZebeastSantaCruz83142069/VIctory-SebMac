//! `VICTORY_THREAD_PRIORITY` (off by default): a probe of thread priorities
//! on the frame's path under Wine on macOS.
//!
//! Wine's server turns a Windows priority into a Mach one
//! (`server/thread.c`, `get_mach_importance`: base 31 plus
//! `-31 + (p - 1) * 63 / 14`, with `p` the class base 8 plus the thread's
//! own): below normal 27, normal 31, above normal 36, highest 40, time
//! critical 63 (fixed, not timeshare). The title runs its command-list and
//! memory threads below normal (27): under its recording workers and under
//! our own threads, all at normal (31).
//!
//! - `title`: a thread the title sets below normal runs above normal
//!   (27 -> 36); `GetThreadPriority` still answers below normal for it.
//! - `title_ds`: that, and the DirectStorage workers run above normal too
//!   (31 -> 36), level with those threads, so the lift takes no core from
//!   streaming.
//! - mac: `ds`: the DirectStorage workers alone run above normal (31 -> 36);
//!   the title's threads stay where it set them. Above the title's recording
//!   threads (27) and our own (31, rayon's among them), which under
//!   `VICTORY_MIRROR_PUT_OFF=1` make slots instead of sleeping on BUILDING
//!   (series pb, 12 Dec: streaming p95 64.7 -> 124.4 ms with the worker's own
//!   time unchanged).
//!
//! Nothing here runs streaming below where it was: a slower stream shows as
//! models and buildings loading late, a loss of quality.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

/// What [`VICTORY_THREAD_PRIORITY`](self) changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mode {
    /// The title's below-normal threads run above normal.
    pub title: bool,
    /// The DirectStorage workers run above normal.
    pub streaming: bool,
}

pub(crate) const BELOW_NORMAL: i32 = -1;
pub(crate) const ABOVE_NORMAL: i32 = 1;

const fn mode_of(title: bool, streaming: bool) -> Mode {
    Mode { title, streaming }
}

/// The switch's value: `title`, `title_ds` or `ds`; anything else is off.
pub(crate) fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("title") => mode_of(true, false),
        Some("title_ds") => mode_of(true, true),
        Some("ds") => mode_of(false, true),
        _ => Mode::default(),
    }
}

/// The switch, read once.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("VICTORY_THREAD_PRIORITY").ok().as_deref());
        if mode != Mode::default() {
            tracing::info!(
                title = mode.title,
                streaming = mode.streaming,
                "VICTORY_THREAD_PRIORITY: title = the title's below-normal threads at above normal; \
                 streaming = dstorage workers at above normal"
            );
        }
        mode
    })
}

/// The priority a thread is given when the title asks for `asked`.
pub(crate) fn given(mode: Mode, asked: i32) -> i32 {
    if mode.title && asked == BELOW_NORMAL {
        ABOVE_NORMAL
    } else {
        asked
    }
}

/// `SetThreadPriority` for the title; bound only under `title`.
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    host::set_priority(mode(), thread, priority)
}

/// `GetThreadPriority` for the title: what it asked for; bound only under
/// `title`.
pub extern "system" fn GetThreadPriority(thread: *mut c_void) -> i32 {
    host::get_priority(thread)
}

/// A DirectStorage worker starting: raised under `title_ds`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn dstorage_worker() {
    if mode().streaming {
        host::raise_current();
    }
}

#[cfg(windows)]
mod host {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadId, GetThreadPriority as get, SetThreadPriority as set,
    };

    use super::{ABOVE_NORMAL, BELOW_NORMAL, Mode, given};

    /// The threads given above normal for a below-normal ask (few: a list).
    static LIFTED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

    fn lifted() -> std::sync::MutexGuard<'static, Vec<u32>> {
        LIFTED.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn set_priority(mode: Mode, thread: *mut c_void, asked: i32) -> i32 {
        let given = given(mode, asked);
        // SAFETY: the title's own handle and value, passed on.
        let ok = unsafe { set(thread, given) };
        // SAFETY: as above; 0 for a handle that is not a thread's.
        let id = unsafe { GetThreadId(thread) };
        if ok != 0 && id != 0 {
            let mut list = lifted();
            list.retain(|&t| t != id);
            if given != asked {
                list.push(id);
            }
        }
        static SEEN: AtomicU32 = AtomicU32::new(0);
        let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 32 || n.is_power_of_two() {
            tracing::info!(
                n,
                thread = id,
                asked,
                given,
                ok,
                "VICTORY_THREAD_PRIORITY: the title set a thread's priority"
            );
        }
        ok
    }

    pub(super) fn get_priority(thread: *mut c_void) -> i32 {
        // SAFETY: the title's own handle, passed on.
        let now = unsafe { get(thread) };
        // SAFETY: as above.
        let id = unsafe { GetThreadId(thread) };
        if now == ABOVE_NORMAL && id != 0 && lifted().contains(&id) {
            BELOW_NORMAL
        } else {
            now
        }
    }

    pub(super) fn raise_current() {
        // SAFETY: a plain call on our own thread.
        if unsafe { set(GetCurrentThread(), ABOVE_NORMAL) } == 0 {
            tracing::warn!("VICTORY_THREAD_PRIORITY: a dstorage worker was not raised");
        }
    }
}

#[cfg(not(windows))]
mod host {
    use std::ffi::c_void;

    use super::Mode;

    pub(super) fn set_priority(_: Mode, _: *mut c_void, _: i32) -> i32 {
        0
    }

    pub(super) fn get_priority(_: *mut c_void) -> i32 {
        0
    }

    #[allow(dead_code)]
    pub(super) fn raise_current() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_three_values_turn_it_on() {
        assert_eq!(parse(None), Mode::default());
        assert_eq!(parse(Some("")), Mode::default());
        assert_eq!(parse(Some("1")), Mode::default());
        assert_eq!(parse(Some("ours")), Mode::default());
        assert_eq!(parse(Some("title")), mode_of(true, false));
        assert_eq!(parse(Some(" title_ds ")), mode_of(true, true));
        assert_eq!(parse(Some("ds")), mode_of(false, true));
        assert_eq!(parse(Some("DS")), Mode::default());
    }

    /// Under `ds` the title's threads keep what it asks for: the workers
    /// alone are raised.
    #[test]
    fn ds_lifts_no_title_thread() {
        let ds = parse(Some("ds"));
        assert!(ds.streaming && !ds.title);
        for p in [-15, -2, BELOW_NORMAL, 0, ABOVE_NORMAL, 2, 15] {
            assert_eq!(given(ds, p), p);
        }
    }

    #[test]
    fn only_below_normal_is_lifted() {
        for mode in [parse(Some("title")), parse(Some("title_ds"))] {
            for p in [-15, -2, 0, 1, 2, 15] {
                assert_eq!(given(mode, p), p);
            }
            assert_eq!(given(mode, BELOW_NORMAL), ABOVE_NORMAL);
        }
        assert_eq!(given(Mode::default(), BELOW_NORMAL), BELOW_NORMAL);
    }

    /// A thread the title sets below normal runs above normal, the title
    /// reads back below normal, and a later normal ask is kept as asked.
    #[test]
    #[cfg(windows)]
    fn a_lifted_thread_reads_back_as_asked() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority as real};
        std::thread::spawn(|| {
            let title = parse(Some("title"));
            // SAFETY: the pseudo-handle of this thread.
            let me = unsafe { GetCurrentThread() };
            assert_ne!(host::set_priority(title, me, BELOW_NORMAL), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, ABOVE_NORMAL);
            assert_eq!(host::get_priority(me), BELOW_NORMAL);
            assert_ne!(host::set_priority(title, me, 0), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, 0);
            assert_eq!(host::get_priority(me), 0);
            // Off: passed on unchanged.
            assert_ne!(host::set_priority(Mode::default(), me, BELOW_NORMAL), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, BELOW_NORMAL);
            assert_eq!(host::get_priority(me), BELOW_NORMAL);
            // A raised worker runs above normal.
            host::raise_current();
            // SAFETY: as above.
            assert_eq!(unsafe { real(me) }, ABOVE_NORMAL);
        })
        .join()
        .unwrap();
    }
}
